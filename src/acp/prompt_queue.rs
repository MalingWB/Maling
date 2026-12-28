use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex, Weak};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use camino::{Utf8Path, Utf8PathBuf};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::ownership::AttemptLease;
use super::timeline::maintenance::{self, LogKind, MaintenanceError};
use crate::provider::{
    ConversationPromptInput, UserPromptQuote, UserPromptRole, conversation_prompt_has_payload,
};
use crate::storage::{read_json, write_json};

pub const PROMPT_QUEUE_FILE_NAME: &str = "acp.prompt-queue.json";
pub const QUEUED_PROMPT_ID_PREFIX: &str = "turn-queued-";
pub const MAX_QUEUED_PROMPTS: usize = 10;
pub const AUTO_DISPATCH_USER_PRIORITY_GRACE_MS: u64 = 600;
const PROMPT_QUEUE_VERSION: u32 = 4;

static ACTIVE_DISPATCHES: LazyLock<Mutex<HashMap<String, Arc<ActiveDispatch>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static ACTIVE_EDIT_RESERVATIONS: LazyLock<Mutex<HashMap<String, EditReservation>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static AUTO_DISPATCH_SUSPENSIONS: LazyLock<Mutex<HashSet<String>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));
static AUTO_DISPATCH_REPLY_BATCHES: LazyLock<Mutex<HashMap<String, u32>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

struct ActiveDispatch {
    // Hold execution ownership across the claim -> admission handoff.
    _lease: AttemptLease,
    queue_path: String,
    item_id: String,
}

/// A retry can reuse both durable IDs. Pin only the identity of the
/// registration, never its writer lease, across asynchronous handoffs.
#[derive(Debug)]
pub struct ClaimedPrompt {
    item: QueuedPrompt,
    owner: Weak<ActiveDispatch>,
}

impl std::ops::Deref for ClaimedPrompt {
    type Target = QueuedPrompt;

    fn deref(&self) -> &Self::Target {
        &self.item
    }
}

impl PartialEq for ClaimedPrompt {
    fn eq(&self, other: &Self) -> bool {
        self.owner.ptr_eq(&other.owner) && self.item == other.item
    }
}

impl Eq for ClaimedPrompt {}

impl ClaimedPrompt {
    pub fn settle(&self, attempt_dir: &Utf8Path) -> Result<bool> {
        let Some(owner) = self.owner.upgrade() else {
            return Ok(false);
        };
        settle_dispatch(attempt_dir, &self.prompt_id, Some(owner))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum QueuedPromptState {
    Queued,
    Dispatching,
    /// Reserved by the composer edit handoff; automatic dispatch cannot claim it.
    Editing,
}

/// In-process owner marker for one composer edit reservation.
///
/// The edit handoff is a few sequential IPC round trips, so a reservation older
/// than the TTL has lost its owner (webview reload, crashed handoff, failed
/// release) and reconciliation must return the durable item to `queued`
/// instead of hiding it until an app restart.
const EDIT_RESERVATION_TTL: Duration = Duration::from_secs(120);

struct EditReservation {
    _lease: AttemptLease,
    revision: u64,
    deadline: tokio::time::Instant,
    expiry: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for EditReservation {
    fn drop(&mut self) {
        if let Some(task) = &self.expiry {
            task.abort();
        }
    }
}

/// User's durable choice of how queued prompts leave the queue.
///
/// `Auto` keeps the post-turn automatic dispatch chain; `Manual` holds every
/// item until the user sends one explicitly. User submissions and manual
/// claims must never flip this back — only the explicit mode command does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DispatchMode {
    Auto,
    Manual,
}

impl Default for DispatchMode {
    fn default() -> Self {
        Self::Auto
    }
}

/// Why automatic dispatch is currently suspended. The flag without a reason
/// is legacy stop data and is inferred as `Stopped` on load.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SuspensionReason {
    Stopped,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueuedPrompt {
    pub id: String,
    pub prompt_id: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub quotes: Vec<UserPromptQuote>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<UserPromptRole>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachment_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workspace_files: Vec<crate::provider::PromptWorkspaceFileRef>,
    pub created_at: String,
    pub state: QueuedPromptState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptQueue {
    pub version: u32,
    pub revision: u64,
    #[serde(default)]
    pub auto_dispatch_suspended: bool,
    #[serde(default)]
    pub suspension_reason: Option<SuspensionReason>,
    #[serde(default)]
    pub dispatch_mode: DispatchMode,
    #[serde(default)]
    pub items: Vec<QueuedPrompt>,
}

impl Default for PromptQueue {
    fn default() -> Self {
        Self {
            version: PROMPT_QUEUE_VERSION,
            revision: 0,
            auto_dispatch_suspended: false,
            suspension_reason: None,
            dispatch_mode: DispatchMode::Auto,
            items: Vec::new(),
        }
    }
}

impl QueuedPrompt {
    fn renew_turn(&mut self) {
        self.prompt_id = format!("{QUEUED_PROMPT_ID_PREFIX}{}", Uuid::new_v4().simple());
    }

    // Only the canonical user prompt receipt proves acceptance. A turn that
    // started or reached a terminal state alone does not prove delivery.
    fn restore_if_unaccepted(&mut self, accepted: bool) -> bool {
        if !accepted {
            self.state = QueuedPromptState::Queued;
        }
        !accepted
    }

    /// Projects the complete durable authoring payload into a prompt input.
    ///
    /// All queue consumers must use this conversion so newly added structured
    /// prompt fields have one explicit compilation point instead of being
    /// silently dropped by a dispatch-specific reconstruction.
    pub fn to_conversation_prompt_input(&self) -> ConversationPromptInput {
        ConversationPromptInput {
            display_text: self.content.clone(),
            quotes: self.quotes.clone(),
            role: self.role.clone(),
            workspace_files: self.workspace_files.clone(),
            context_connections: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PromptQueueError {
    #[error("prompt queue is full")]
    Full,
    #[error("queued prompt was not found")]
    NotFound,
    #[error("queued prompt is already being dispatched")]
    Dispatching,
    #[error("queued prompt is reserved by the composer edit handoff")]
    Editing,
    #[error("queued prompt content is empty")]
    Empty,
    #[error("prompt queue revision is stale")]
    RevisionConflict,
    #[error("prompt queue order is invalid")]
    InvalidOrder,
    #[error("prompt queue storage is unavailable")]
    Storage,
}

#[derive(Debug, PartialEq, Eq)]
pub enum AutoClaimResult {
    Claimed(ClaimedPrompt),
    Empty,
    Preempted,
    Suspended,
    ManualMode,
}

/// Resolution of a dispatch whose prior logical turn is already terminal.
/// A prompt present in the timeline is accepted and must leave the queue;
/// otherwise it receives a fresh execution identity while retaining the
/// user's durable queue item and payload.
#[derive(Debug, PartialEq, Eq)]
pub enum TerminalDispatchRecovery {
    Reclaimed(ClaimedPrompt),
    AlreadyAccepted,
    Missing,
}

pub fn queue_path(attempt_dir: &Utf8Path) -> Utf8PathBuf {
    attempt_dir.join(PROMPT_QUEUE_FILE_NAME)
}

/// Project the last durable queue atomically. A viewer cannot expire another
/// process's edit or dispatch, migrate items, or infer acceptance.
pub fn read_prompt_queue_snapshot(attempt_dir: &Utf8Path) -> Result<PromptQueue> {
    load_queue_unlocked(attempt_dir)
}

/// Explicit reentry only. Expire local edit owners before attempting the
/// exclusive lease, including when the original runtime no longer exists.
/// The durable snapshot stays untouched until the caller owns that lease.
pub fn idle_queue_recovery_revision(attempt_dir: &Utf8Path) -> Result<Option<u64>> {
    let queue = read_prompt_queue_snapshot(attempt_dir)?;
    let mut needs_recovery = false;
    for item in &queue.items {
        match item.state {
            QueuedPromptState::Editing if edit_is_active(attempt_dir, &item.id) => return Ok(None),
            QueuedPromptState::Editing | QueuedPromptState::Dispatching => needs_recovery = true,
            QueuedPromptState::Queued => {}
        }
    }
    Ok(needs_recovery.then_some(queue.revision))
}

/// Explicit reentry only. The caller fences the workflow and verifies idle
/// under this same exclusive lease. Both kinds of active handoff retain a
/// writer, so the exclusive owner can only encounter abandoned reservations.
pub fn reconcile_idle_queue_under_lease(
    lease: &AttemptLease,
    observed_revision: u64,
) -> Result<bool> {
    if !lease.is_maintenance() {
        return Err(super::ownership::unverified());
    }
    let dir = lease.attempt_dir();
    let mut queue = load_queue_unlocked(dir)?;
    if queue.revision != observed_revision || has_dispatch_in_progress(dir)? {
        return Ok(false);
    }
    let dispatching = queue
        .items
        .iter()
        .any(|item| item.state == QueuedPromptState::Dispatching);
    if dispatching {
        let ids = queue
            .items
            .iter()
            .filter(|item| item.state == QueuedPromptState::Dispatching)
            .map(|item| item.prompt_id.as_str());
        let accepted = maintenance::verified_dispatch_receipts(lease, ids)?;
        queue.items.retain_mut(|item| {
            item.state != QueuedPromptState::Dispatching
                || item.restore_if_unaccepted(accepted.contains(&item.prompt_id))
        });
    }
    let mut changed = dispatching;
    for item in &mut queue.items {
        if item.state == QueuedPromptState::Editing {
            item.state = QueuedPromptState::Queued;
            changed = true;
        }
    }
    if !changed {
        return Ok(false);
    }
    suspend_interrupted_queue(&mut queue);
    persist_mutation_unlocked(dir, &mut queue)?;
    Ok(true)
}

pub fn has_dispatch_in_progress(attempt_dir: &Utf8Path) -> Result<bool> {
    let path = queue_path(attempt_dir);
    Ok(ACTIVE_DISPATCHES
        .lock()
        .map_err(|_| anyhow!("active prompt dispatch registry poisoned"))?
        .values()
        .any(|dispatch| dispatch.queue_path == path.as_str()))
}

/// Caller holds exclusive ownership, including against local queue mutations.
/// Never infer delivery from a damaged timeline or consume a pending item.
pub(crate) fn suspend_interrupted_turn_under_lease(lease: &AttemptLease) -> Result<()> {
    let dir = lease.attempt_dir();
    let mut queue = load_queue_unlocked(dir)?;
    if suspend_interrupted_queue(&mut queue) {
        persist_mutation_unlocked(dir, &mut queue)?;
    }
    Ok(())
}

fn suspend_interrupted_queue(queue: &mut PromptQueue) -> bool {
    if queue.items.is_empty()
        || queue.dispatch_mode == DispatchMode::Manual
        || queue.auto_dispatch_suspended
    {
        return false;
    }
    queue.auto_dispatch_suspended = true;
    queue.suspension_reason = Some(SuspensionReason::Failed);
    true
}

fn queue_writer(attempt_dir: &Utf8Path) -> Result<AttemptLease> {
    let lease = AttemptLease::try_write(attempt_dir)?;
    maintenance::check_write_under_lease(&lease, LogKind::Timeline)?;
    Ok(lease)
}

pub fn load_prompt_queue(attempt_dir: &Utf8Path) -> Result<PromptQueue> {
    with_queue_lock(attempt_dir, |_| load_and_reconcile_unlocked(attempt_dir))
}

pub fn enqueue_prompt(
    attempt_dir: &Utf8Path,
    input: impl Into<ConversationPromptInput>,
    attachment_paths: Vec<String>,
) -> Result<QueuedPrompt, PromptQueueError> {
    let input = input.into();
    if !conversation_prompt_has_payload(
        &input.display_text,
        attachment_paths.len(),
        input.role.as_ref(),
        input.workspace_files.len(),
    ) {
        return Err(PromptQueueError::Empty);
    }
    with_typed_queue_lock(attempt_dir, |lease| {
        let mut queue = load_queue_unlocked(attempt_dir).map_err(|_| PromptQueueError::Storage)?;
        let changed =
            reconcile_queue_unlocked(attempt_dir, &mut queue, QueueAction::Enqueue(lease))
                .map_err(|_| PromptQueueError::Storage)?;
        if queue.items.len() >= MAX_QUEUED_PROMPTS {
            if changed {
                persist_mutation_unlocked(attempt_dir, &mut queue)
                    .map_err(|_| PromptQueueError::Storage)?;
            }
            return Err(PromptQueueError::Full);
        }
        let id = format!("queued-{}", Uuid::new_v4().simple());
        let item = QueuedPrompt {
            prompt_id: format!("turn-{id}"),
            id,
            content: input.display_text,
            quotes: input.quotes,
            role: input.role,
            attachment_paths,
            workspace_files: input.workspace_files,
            created_at: chrono::Utc::now().to_rfc3339(),
            state: QueuedPromptState::Queued,
        };
        queue.items.push(item.clone());
        persist_mutation_unlocked(attempt_dir, &mut queue)
            .map_err(|_| PromptQueueError::Storage)?;
        Ok(item)
    })
}

pub fn reorder_queued_prompts(
    attempt_dir: &Utf8Path,
    expected_revision: u64,
    ordered_item_ids: Vec<String>,
) -> Result<PromptQueue, PromptQueueError> {
    with_typed_queue_lock(attempt_dir, |_| {
        let mut queue =
            load_and_reconcile_unlocked(attempt_dir).map_err(|_| PromptQueueError::Storage)?;
        if queue.revision != expected_revision {
            return Err(PromptQueueError::RevisionConflict);
        }

        let current_item_ids = queue
            .items
            .iter()
            .filter(|item| item.state == QueuedPromptState::Queued)
            .map(|item| item.id.clone())
            .collect::<Vec<_>>();
        let current_id_set = current_item_ids
            .iter()
            .map(String::as_str)
            .collect::<HashSet<_>>();
        let ordered_id_set = ordered_item_ids
            .iter()
            .map(String::as_str)
            .collect::<HashSet<_>>();
        if ordered_item_ids.len() != current_item_ids.len()
            || ordered_id_set.len() != ordered_item_ids.len()
            || ordered_id_set != current_id_set
        {
            return Err(PromptQueueError::InvalidOrder);
        }
        if ordered_item_ids == current_item_ids {
            return Ok(queue);
        }

        let mut queued_items = queue
            .items
            .iter()
            .filter(|item| item.state == QueuedPromptState::Queued)
            .cloned()
            .map(|item| (item.id.clone(), item))
            .collect::<HashMap<_, _>>();
        let mut reordered_items = ordered_item_ids
            .into_iter()
            .map(|item_id| {
                queued_items
                    .remove(&item_id)
                    .ok_or(PromptQueueError::InvalidOrder)
            })
            .collect::<Result<Vec<_>, _>>()?
            .into_iter();
        for item in &mut queue.items {
            if item.state == QueuedPromptState::Queued {
                *item = reordered_items
                    .next()
                    .ok_or(PromptQueueError::InvalidOrder)?;
            }
        }
        persist_mutation_unlocked(attempt_dir, &mut queue)
            .map_err(|_| PromptQueueError::Storage)?;
        Ok(queue)
    })
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum QueuedPromptDeleteIntent {
    User,
    ConfirmEdit(u64),
}

pub fn delete_queued_prompt(
    attempt_dir: &Utf8Path,
    item_id: &str,
    intent: QueuedPromptDeleteIntent,
) -> Result<PromptQueue, PromptQueueError> {
    with_typed_queue_lock(attempt_dir, |_| {
        let mut queue = match intent {
            QueuedPromptDeleteIntent::User => load_and_reconcile_unlocked(attempt_dir),
            QueuedPromptDeleteIntent::ConfirmEdit(_) => load_queue_unlocked(attempt_dir),
        }
        .map_err(|_| PromptQueueError::Storage)?;
        let index = queue
            .items
            .iter()
            .position(|item| item.id == item_id)
            .ok_or(PromptQueueError::NotFound)?;
        if let QueuedPromptDeleteIntent::ConfirmEdit(revision) = intent
            && (queue.items[index].state != QueuedPromptState::Editing
                || !owns_edit(attempt_dir, item_id, revision)?)
        {
            return Err(PromptQueueError::RevisionConflict);
        }
        if queue.items[index].state == QueuedPromptState::Dispatching {
            return Err(PromptQueueError::Dispatching);
        }
        queue.items.remove(index);
        persist_mutation_unlocked(attempt_dir, &mut queue)
            .map_err(|_| PromptQueueError::Storage)?;
        clear_edit_active(attempt_dir, item_id).map_err(|_| PromptQueueError::Storage)?;
        Ok(queue)
    })
}

pub fn take_queued_prompt(
    attempt_dir: &Utf8Path,
    item_id: &str,
) -> Result<(QueuedPrompt, PromptQueue), PromptQueueError> {
    with_typed_queue_lock(attempt_dir, |_| {
        let mut queue =
            load_and_reconcile_unlocked(attempt_dir).map_err(|_| PromptQueueError::Storage)?;
        let index = queue
            .items
            .iter()
            .position(|item| item.id == item_id)
            .ok_or(PromptQueueError::NotFound)?;
        match queue.items[index].state {
            QueuedPromptState::Queued => {}
            QueuedPromptState::Editing => return Err(PromptQueueError::Editing),
            QueuedPromptState::Dispatching => return Err(PromptQueueError::Dispatching),
        }
        let item = queue.items.remove(index);
        persist_mutation_unlocked(attempt_dir, &mut queue)
            .map_err(|_| PromptQueueError::Storage)?;
        Ok((item, queue))
    })
}

/// Reserves one queued item for the composer edit handoff without consuming
/// its payload. The durable `editing` state prevents an automatic dispatcher
/// from claiming the item between the read and the composer acceptance.
///
/// The caller deletes the item explicitly only after the composer has accepted
/// the payload, or releases the reservation when the handoff is rejected.
pub fn read_queued_prompt(
    attempt_dir: &Utf8Path,
    item_id: &str,
) -> Result<(QueuedPrompt, PromptQueue), PromptQueueError> {
    with_typed_queue_lock(attempt_dir, |lease| {
        let mut queue =
            load_and_reconcile_unlocked(attempt_dir).map_err(|_| PromptQueueError::Storage)?;
        let item = queue
            .items
            .iter_mut()
            .find(|item| item.id == item_id)
            .ok_or(PromptQueueError::NotFound)?;
        match item.state {
            QueuedPromptState::Queued => {}
            QueuedPromptState::Editing => return Err(PromptQueueError::Editing),
            QueuedPromptState::Dispatching => return Err(PromptQueueError::Dispatching),
        }
        item.state = QueuedPromptState::Editing;
        let read = item.clone();
        // Install the in-process owner before publishing the durable state.
        // Otherwise a concurrent lifecycle read could see an apparently
        // orphaned `editing` item and restore it to `queued` before the
        // handoff owns it.
        let revision = queue
            .revision
            .checked_add(1)
            .ok_or(PromptQueueError::Storage)?;
        mark_edit_active(lease, attempt_dir, &read.id, revision)
            .map_err(|_| PromptQueueError::Storage)?;
        if persist_mutation_unlocked(attempt_dir, &mut queue).is_err() {
            let _ = clear_edit_active(attempt_dir, &read.id);
            return Err(PromptQueueError::Storage);
        }
        Ok((read, queue))
    })
}

/// Releases an edit reservation without consuming the queued item.
/// Releasing an already-released or already-deleted item is idempotent.
pub fn release_queued_prompt_edit(
    attempt_dir: &Utf8Path,
    item_id: &str,
    edit_revision: u64,
) -> Result<PromptQueue, PromptQueueError> {
    with_typed_queue_lock(attempt_dir, |_| {
        let mut queue = load_queue_unlocked(attempt_dir).map_err(|_| PromptQueueError::Storage)?;
        let Some(item) = queue.items.iter_mut().find(|item| item.id == item_id) else {
            return Ok(queue);
        };
        if item.state != QueuedPromptState::Editing
            || !owns_edit(attempt_dir, item_id, edit_revision)?
        {
            return Ok(queue);
        }
        item.state = QueuedPromptState::Queued;
        persist_mutation_unlocked(attempt_dir, &mut queue)
            .map_err(|_| PromptQueueError::Storage)?;
        // A new editor may reserve this same ID as soon as the mutex opens.
        clear_edit_active(attempt_dir, item_id).map_err(|_| PromptQueueError::Storage)?;
        Ok(queue)
    })
}

/// Records a real user submission so a pending automatic claim can observe
/// the revision change and yield. Transient suspension is cleared; the user's
/// dispatch-mode choice is intentionally preserved.
pub fn mark_user_priority(attempt_dir: &Utf8Path) -> Result<u64> {
    resume_queue(attempt_dir, true)
}

/// Clears a transient suspension without creating queue storage. Ordinary
/// non-queue prompts in Direct conversations must keep the "no queue file is
/// created" contract, so this only writes when a suspension actually exists.
/// The dispatch mode is left untouched: resuming is not a mode choice.
pub fn resume_auto_dispatch(attempt_dir: &Utf8Path) -> Result<()> {
    resume_queue(attempt_dir, false).map(drop)
}

fn resume_queue(attempt_dir: &Utf8Path, user_submission: bool) -> Result<u64> {
    if !queue_path(attempt_dir).try_exists()? {
        clear_auto_dispatch_suspension(attempt_dir)?;
        return Ok(0);
    }
    with_queue_lock(attempt_dir, |lease| {
        let mut queue = load_queue_unlocked(attempt_dir)?;
        // A direct submission may replace the last admission even in manual mode.
        let retry = user_submission || queue.dispatch_mode == DispatchMode::Auto;
        let action = if retry {
            QueueAction::Retry(lease)
        } else {
            QueueAction::Reconcile
        };
        let changed = reconcile_queue_unlocked(attempt_dir, &mut queue, action)?;
        if changed
            || (user_submission && !queue.items.is_empty())
            || queue.auto_dispatch_suspended
            || queue.suspension_reason.is_some()
        {
            persist_and_resume_unlocked(attempt_dir, &mut queue)?;
        } else {
            clear_auto_dispatch_suspension(attempt_dir)?;
        }
        Ok(queue.revision)
    })
}

/// Pauses automatic dispatch after a user stop. The in-process gate is set
/// before the lock so a claim already waiting out the grace window yields
/// even before storage is written. A pause only qualifies automatic dispatch,
/// so manual mode records none and the gate is withdrawn again.
pub fn suspend_auto_dispatch(attempt_dir: &Utf8Path, reason: SuspensionReason) -> Result<u64> {
    request_auto_dispatch_suspension(attempt_dir)?;
    with_queue_lock(attempt_dir, |_| {
        let mut queue = load_and_reconcile_unlocked(attempt_dir)?;
        if queue.dispatch_mode == DispatchMode::Manual {
            clear_auto_dispatch_suspension(attempt_dir)?;
            return Ok(queue.revision);
        }
        apply_suspension_unlocked(attempt_dir, &mut queue, reason)?;
        persist_mutation_unlocked(attempt_dir, &mut queue)?;
        Ok(queue.revision)
    })
}

/// The pause lives in two places: the durable flag the UI projects and the
/// in-process gate a stop sets before queue storage may even exist. These two
/// helpers are the only writers of both, so the halves cannot diverge.
fn apply_suspension_unlocked(
    attempt_dir: &Utf8Path,
    queue: &mut PromptQueue,
    reason: SuspensionReason,
) -> Result<()> {
    queue.auto_dispatch_suspended = true;
    queue.suspension_reason = Some(reason);
    request_auto_dispatch_suspension(attempt_dir)
}

fn persist_and_resume_unlocked(attempt_dir: &Utf8Path, queue: &mut PromptQueue) -> Result<()> {
    queue.auto_dispatch_suspended = false;
    queue.suspension_reason = None;
    persist_mutation_unlocked(attempt_dir, queue)?;
    clear_auto_dispatch_suspension(attempt_dir)
}

/// Persists the failed-turn pause behind two fences: no newer turn may be
/// in flight, and the queue revision must still match the one the drain
/// observed when the failing turn finished. Without the revision fence, a
/// late failure event (e.g. an interrupted stop settling after its cancel
/// drain timeout) would write the suspension back over a concurrent manual
/// claim that had just cleared it, stalling the queue under a phantom pause.
/// Returns whether the suspension was written.
pub fn suspend_after_failed_turn(
    attempt_dir: &Utf8Path,
    expected_revision: u64,
    newer_turn_live: bool,
) -> Result<bool> {
    if newer_turn_live {
        return Ok(false);
    }
    // The gate is only set once both fences pass and under the same lock as
    // claims, so a rejected late failure leaves no invisible pause behind.
    with_queue_lock(attempt_dir, |_| {
        let mut queue = load_and_reconcile_unlocked(attempt_dir)?;
        if queue.revision != expected_revision
            || queue.dispatch_mode == DispatchMode::Manual
            || queue.auto_dispatch_suspended
            || !queue
                .items
                .iter()
                .any(|item| item.state == QueuedPromptState::Queued)
        {
            return Ok(false);
        }
        apply_suspension_unlocked(attempt_dir, &mut queue, SuspensionReason::Failed)?;
        persist_mutation_unlocked(attempt_dir, &mut queue)?;
        Ok(true)
    })
}

/// Sets the user's durable dispatch-mode choice and clears any transient
/// suspension: switching modes is itself an explicit user resumption of
/// control, so no stale stopped/failed pause may survive the toggle.
pub fn set_dispatch_mode(attempt_dir: &Utf8Path, mode: DispatchMode) -> Result<PromptQueue> {
    with_queue_lock(attempt_dir, |lease| {
        let mut queue = load_queue_unlocked(attempt_dir)?;
        let action = match mode {
            DispatchMode::Auto => QueueAction::Retry(lease),
            DispatchMode::Manual => QueueAction::Reconcile,
        };
        reconcile_queue_unlocked(attempt_dir, &mut queue, action)?;
        queue.dispatch_mode = mode;
        persist_and_resume_unlocked(attempt_dir, &mut queue)?;
        Ok(queue)
    })
}

// Every admission, including a scheduled continuation, shares the queue lock
// until its snapshot is durable. Before displacing a matching pending turn,
// resolve its receipt without resuming a paused queue or changing Manual mode.
pub(super) fn verify_admission_under_queue_lock(
    lease: &AttemptLease,
    path: &Utf8Path,
    incoming: &str,
) -> Result<()> {
    use super::events::{lifecycle_is_terminal, read_admission_header};
    let dir = path.parent().ok_or_else(super::ownership::unverified)?;
    let mut queue = load_queue_unlocked(dir)?;
    if queue
        .items
        .iter()
        .any(|item| item.state != QueuedPromptState::Dispatching)
        && let Some(header) = read_admission_header(path)?
        && let Some(id) = header.turn_id.as_deref()
        && id != incoming
        && let Some(item) = queue
            .items
            .iter()
            .find(|item| item.prompt_id == id && item.state != QueuedPromptState::Dispatching)
    {
        anyhow::ensure!(lifecycle_is_terminal(&header), "acp.prompt-session-busy");
        anyhow::ensure!(
            item.state != QueuedPromptState::Editing || !edit_is_active(dir, &item.id),
            MaintenanceError::RecheckRequired
        );
        if reconcile_queue_unlocked(dir, &mut queue, QueueAction::Retry(lease))? {
            persist_mutation_unlocked(dir, &mut queue)?;
        }
        return Ok(());
    }
    super::events::verify_prompt_timeline(lease)
}

// Fresh queue items need no Timeline lookup.
fn pending_terminal_turn(dir: &Utf8Path, queue: &PromptQueue) -> Result<Option<String>> {
    use super::events::{AcpAttemptPaths, lifecycle_is_terminal, read_admission_header};
    if !queue
        .items
        .iter()
        .any(|item| item.state == QueuedPromptState::Queued)
    {
        return Ok(None);
    }
    let paths = AcpAttemptPaths::from_attempt_dir(dir.to_owned());
    if let Some(header) =
        read_admission_header(&paths.snapshot).context(MaintenanceError::InvalidEvidence)?
        && queue.items.iter().any(|item| {
            item.state == QueuedPromptState::Queued
                && header.turn_id.as_deref() == Some(item.prompt_id.as_str())
        })
    {
        anyhow::ensure!(
            lifecycle_is_terminal(&header),
            MaintenanceError::RecheckRequired
        );
        return Ok(header.turn_id);
    }
    Ok(None)
}

/// Removes every queued item while keeping in-flight dispatches. Clearing is
/// the user declaring the pending batch void, so a stale suspension flag
/// must not linger to block future enqueues from auto-dispatching.
pub fn clear_queued_prompts(attempt_dir: &Utf8Path) -> Result<PromptQueue, PromptQueueError> {
    with_typed_queue_lock(attempt_dir, |_| {
        let mut queue =
            load_and_reconcile_unlocked(attempt_dir).map_err(|_| PromptQueueError::Storage)?;
        let has_queued = queue
            .items
            .iter()
            .any(|item| item.state == QueuedPromptState::Queued);
        if !has_queued && !queue.auto_dispatch_suspended && queue.suspension_reason.is_none() {
            clear_auto_dispatch_suspension(attempt_dir).map_err(|_| PromptQueueError::Storage)?;
            return Ok(queue);
        }
        queue
            .items
            .retain(|item| item.state != QueuedPromptState::Queued);
        persist_and_resume_unlocked(attempt_dir, &mut queue)
            .map_err(|_| PromptQueueError::Storage)?;
        Ok(queue)
    })
}

pub fn request_auto_dispatch_suspension(attempt_dir: &Utf8Path) -> Result<()> {
    AUTO_DISPATCH_SUSPENSIONS
        .lock()
        .map_err(|_| anyhow!("prompt queue suspension registry poisoned"))?
        .insert(queue_path(attempt_dir).to_string());
    Ok(())
}

pub fn clear_auto_dispatch_suspension(attempt_dir: &Utf8Path) -> Result<()> {
    AUTO_DISPATCH_SUSPENSIONS
        .lock()
        .map_err(|_| anyhow!("prompt queue suspension registry poisoned"))?
        .remove(&queue_path(attempt_dir).to_string());
    Ok(())
}

pub fn auto_dispatch_is_suspended(attempt_dir: &Utf8Path) -> bool {
    AUTO_DISPATCH_SUSPENSIONS
        .lock()
        .is_ok_and(|suspensions| suspensions.contains(&queue_path(attempt_dir).to_string()))
}

/// Advances the successful-reply count for one uninterrupted automatic queue drain.
///
/// The batch is process-local by design: an application restart terminates the active
/// provider turn, so no completion from the old batch can arrive afterward. Terminal
/// completions remove the entry immediately to keep long-running desktop sessions bounded.
pub fn record_auto_dispatch_reply_completion(
    attempt_dir: &Utf8Path,
    continues: bool,
) -> Result<u32> {
    let key = queue_path(attempt_dir).to_string();
    let mut batches = AUTO_DISPATCH_REPLY_BATCHES
        .lock()
        .map_err(|_| anyhow!("prompt queue reply batch registry poisoned"))?;
    let completed_reply_count = batches
        .get(&key)
        .copied()
        .unwrap_or_default()
        .saturating_add(1);
    if continues {
        batches.insert(key, completed_reply_count);
    } else {
        batches.remove(&key);
    }
    Ok(completed_reply_count)
}

pub fn clear_auto_dispatch_reply_batch(attempt_dir: &Utf8Path) -> Result<()> {
    AUTO_DISPATCH_REPLY_BATCHES
        .lock()
        .map_err(|_| anyhow!("prompt queue reply batch registry poisoned"))?
        .remove(&queue_path(attempt_dir).to_string());
    Ok(())
}

pub fn current_revision(attempt_dir: &Utf8Path) -> Result<u64> {
    Ok(load_prompt_queue(attempt_dir)?.revision)
}

pub fn claim_next_for_auto_dispatch(
    attempt_dir: &Utf8Path,
    expected_revision: u64,
) -> Result<AutoClaimResult> {
    claim_auto_dispatch(attempt_dir, Some(expected_revision))
}

/// The running Direct worker has no deferred dispatch or stale selection.
/// Choose the current head under the queue lock, preserving all other gates.
pub(crate) fn claim_next_for_running_worker(attempt_dir: &Utf8Path) -> Result<AutoClaimResult> {
    claim_auto_dispatch(attempt_dir, None)
}

fn claim_auto_dispatch(
    attempt_dir: &Utf8Path,
    expected_revision: Option<u64>,
) -> Result<AutoClaimResult> {
    with_queue_lock(attempt_dir, |lease| {
        let mut queue = load_queue_unlocked(attempt_dir)?;
        if expected_revision.is_some_and(|revision| queue.revision != revision) {
            return Ok(AutoClaimResult::Preempted);
        }
        if queue.auto_dispatch_suspended || auto_dispatch_is_suspended(attempt_dir) {
            return Ok(AutoClaimResult::Suspended);
        }
        // The mode gate lives here — not only in the command layer — so a
        // toggle during the user-priority grace window cannot be claimed past.
        if queue.dispatch_mode == DispatchMode::Manual {
            return Ok(AutoClaimResult::ManualMode);
        }
        let changed = reconcile_queue_unlocked(attempt_dir, &mut queue, QueueAction::Retry(lease))?;
        // An abandoned dispatch requires explicit resumption. A stop may
        // also have arrived while checking the previous admission.
        if queue.auto_dispatch_suspended || auto_dispatch_is_suspended(attempt_dir) {
            if changed {
                persist_mutation_unlocked(attempt_dir, &mut queue)?;
            }
            return Ok(AutoClaimResult::Suspended);
        }
        let Some(item) = queue
            .items
            .iter_mut()
            .find(|item| item.state == QueuedPromptState::Queued)
        else {
            if changed {
                persist_mutation_unlocked(attempt_dir, &mut queue)?;
            }
            return Ok(AutoClaimResult::Empty);
        };
        item.state = QueuedPromptState::Dispatching;
        let claimed = item.clone();
        persist_mutation_unlocked(attempt_dir, &mut queue)?;
        mark_dispatch_active(lease, attempt_dir, claimed).map(AutoClaimResult::Claimed)
    })
}

pub fn claim_queued_prompt(
    attempt_dir: &Utf8Path,
    item_id: &str,
) -> Result<ClaimedPrompt, PromptQueueError> {
    with_typed_queue_lock(attempt_dir, |lease| {
        let mut queue = load_queue_unlocked(attempt_dir).map_err(|_| PromptQueueError::Storage)?;
        if !queue.items.iter().any(|item| item.id == item_id) {
            return Err(PromptQueueError::NotFound);
        }
        reconcile_queue_unlocked(attempt_dir, &mut queue, QueueAction::Retry(lease))
            .map_err(|_| PromptQueueError::Storage)?;
        let Some(item) = queue.items.iter_mut().find(|item| item.id == item_id) else {
            // The requested item had already been accepted. Retire it without
            // opening the gates or implicitly selecting its successor.
            persist_mutation_unlocked(attempt_dir, &mut queue)
                .map_err(|_| PromptQueueError::Storage)?;
            return Err(PromptQueueError::NotFound);
        };
        match item.state {
            // An `editing` item is mid-handoff to the composer: immediate
            // dispatch must not steal the payload the composer is receiving.
            QueuedPromptState::Queued => {}
            QueuedPromptState::Editing => return Err(PromptQueueError::Editing),
            QueuedPromptState::Dispatching => return Err(PromptQueueError::Dispatching),
        }
        item.state = QueuedPromptState::Dispatching;
        let claimed = item.clone();
        persist_and_resume_unlocked(attempt_dir, &mut queue)
            .map_err(|_| PromptQueueError::Storage)?;
        mark_dispatch_active(lease, attempt_dir, claimed).map_err(|_| PromptQueueError::Storage)
    })
}

/// Recovers one claimed item after its previous turn was found terminal.
///
/// This is deliberately scoped to `item_id`: settling every dispatch here
/// could release another in-flight prompt before its canonical acceptance
/// event is committed. A terminal turn with no canonical user-prompt event
/// was never accepted, so it is assigned a new turn ID before being retried.
pub fn recover_terminal_dispatch(
    attempt_dir: &Utf8Path,
    claim: &ClaimedPrompt,
) -> Result<TerminalDispatchRecovery> {
    finish_dispatch(
        attempt_dir,
        &claim.prompt_id,
        claim.owner.upgrade(),
        TerminalDispatchRecovery::Missing,
        |owner| {
            let mut queue = load_queue_unlocked(attempt_dir)?;
            let Some(index) = queue.items.iter().position(|item| {
                item.id == claim.id
                    && item.prompt_id == claim.prompt_id
                    && item.state == QueuedPromptState::Dispatching
            }) else {
                return Ok(TerminalDispatchRecovery::Missing);
            };
            let accepted =
                maintenance::verified_dispatch_receipts(&owner._lease, [claim.prompt_id.as_str()])?;
            if accepted.contains(&claim.prompt_id) {
                queue.items.remove(index);
                persist_mutation_unlocked(attempt_dir, &mut queue)?;
                return Ok(TerminalDispatchRecovery::AlreadyAccepted);
            }
            queue.items[index].renew_turn();
            persist_mutation_unlocked(attempt_dir, &mut queue)?;
            let reclaimed = queue.items[index].clone();
            mark_dispatch_active(&owner._lease, attempt_dir, reclaimed)
                .map(TerminalDispatchRecovery::Reclaimed)
        },
    )
}

/// Settles every in-process dispatch against the durable timeline.
///
/// A prompt already written to the canonical timeline has left the queue even
/// if its provider turn later fails or is cancelled. Only dispatches that were
/// never accepted are restored for a future send.
pub fn settle_dispatching_prompts(attempt_dir: &Utf8Path) -> Result<PromptQueue> {
    with_queue_lock(attempt_dir, |_| {
        let mut queue = load_queue_unlocked(attempt_dir)?;
        let needs_version_reconciliation = queue.version < PROMPT_QUEUE_VERSION;
        let has_orphaned_edit = queue.items.iter().any(|item| {
            item.state == QueuedPromptState::Editing && !edit_is_active(attempt_dir, &item.id)
        });
        let settled_ids = queue
            .items
            .iter()
            .filter(|item| item.state == QueuedPromptState::Dispatching)
            .map(|item| item.id.clone())
            .collect::<Vec<_>>();
        if settled_ids.is_empty() && !needs_version_reconciliation && !has_orphaned_edit {
            return Ok(queue);
        }
        for item_id in &settled_ids {
            clear_dispatch_active(attempt_dir, item_id)?;
        }
        let accepted_prompt_ids = if needs_version_reconciliation || !settled_ids.is_empty() {
            let ids = queue
                .items
                .iter()
                .filter(|item| {
                    needs_version_reconciliation || item.state == QueuedPromptState::Dispatching
                })
                .map(|item| item.prompt_id.as_str());
            maintenance::dispatch_receipts_under_writer(attempt_dir, ids)?
        } else {
            HashSet::new()
        };
        let mut restored_edit_ids = Vec::new();
        queue.items.retain_mut(|item| {
            if item.state == QueuedPromptState::Editing {
                if edit_is_active(attempt_dir, &item.id) {
                    return true;
                }
                item.state = QueuedPromptState::Queued;
                restored_edit_ids.push(item.id.clone());
                return true;
            }
            if item.state != QueuedPromptState::Dispatching {
                if needs_version_reconciliation && accepted_prompt_ids.contains(&item.prompt_id) {
                    return false;
                }
                return true;
            }
            item.restore_if_unaccepted(accepted_prompt_ids.contains(&item.prompt_id))
        });
        queue.version = PROMPT_QUEUE_VERSION;
        persist_mutation_unlocked(attempt_dir, &mut queue)?;
        for item_id in &restored_edit_ids {
            clear_edit_active(attempt_dir, item_id)?;
        }
        Ok(queue)
    })
}

/// Settles only the dispatch that owns `prompt_id`.
///
/// Runtime completion is scoped to the provider turn that just finished. A
/// broad reconciliation here could release a different prompt that is still
/// between admission and its canonical acceptance event.
pub fn settle_dispatching_prompt(attempt_dir: &Utf8Path, prompt_id: &str) -> Result<bool> {
    settle_dispatch(
        attempt_dir,
        prompt_id,
        active_dispatch(attempt_dir, prompt_id)?,
    )
}

fn settle_dispatch(
    attempt_dir: &Utf8Path,
    prompt_id: &str,
    owner: Option<Arc<ActiveDispatch>>,
) -> Result<bool> {
    finish_dispatch(attempt_dir, prompt_id, owner, false, |owner| {
        let mut queue = load_queue_unlocked(attempt_dir)?;
        let Some(index) = queue.items.iter().position(|item| {
            item.id == owner.item_id
                && item.prompt_id == prompt_id
                && item.state == QueuedPromptState::Dispatching
        }) else {
            return Ok(false);
        };
        let accepted = maintenance::dispatch_receipts_under_writer(attempt_dir, [prompt_id])?;
        if accepted.contains(prompt_id) {
            queue.items.remove(index);
        } else {
            queue.items[index].state = QueuedPromptState::Queued;
        }
        persist_mutation_unlocked(attempt_dir, &mut queue)?;
        Ok(true)
    })
}

/// Removes one active queue dispatch at the durable acceptance boundary.
///
/// The in-memory lookup is the hot-path guard: ordinary prompts return without
/// reading either the queue or timeline files.
pub fn complete_accepted_prompt(attempt_dir: &Utf8Path, prompt_id: &str) -> Result<bool> {
    finish_dispatch(
        attempt_dir,
        prompt_id,
        active_dispatch(attempt_dir, prompt_id)?,
        false,
        |owner| {
            let mut queue = load_queue_unlocked(attempt_dir)?;
            let before = queue.items.len();
            queue.items.retain(|item| {
                item.id != owner.item_id
                    || item.prompt_id != prompt_id
                    || item.state != QueuedPromptState::Dispatching
            });
            let completed = queue.items.len() != before;
            if completed {
                persist_mutation_unlocked(attempt_dir, &mut queue)?;
            }
            Ok(completed)
        },
    )
}

fn active_dispatch(dir: &Utf8Path, prompt_id: &str) -> Result<Option<Arc<ActiveDispatch>>> {
    let key = dispatch_prompt_key(dir, prompt_id);
    Ok(ACTIVE_DISPATCHES
        .lock()
        .map_err(|_| anyhow!("active prompt dispatch registry poisoned"))?
        .get(&key)
        .cloned())
}

fn take_dispatch(key: &str, owner: &Arc<ActiveDispatch>) -> Result<bool> {
    let mut active = ACTIVE_DISPATCHES
        .lock()
        .map_err(|_| anyhow!("active prompt dispatch registry poisoned"))?;
    if !active
        .get(key)
        .is_some_and(|current| Arc::ptr_eq(current, owner))
    {
        return Ok(false);
    }
    active.remove(key);
    Ok(true)
}

// Consume exactly the caller's generation under the queue lock, even on
// I/O failure. Keep its lease through the last persistence operation.
fn finish_dispatch<T>(
    attempt_dir: &Utf8Path,
    prompt_id: &str,
    owner: Option<Arc<ActiveDispatch>>,
    missing: T,
    finish: impl FnOnce(&ActiveDispatch) -> Result<T>,
) -> Result<T> {
    let Some(dispatch) = owner else {
        return Ok(missing);
    };
    let _guard = dispatch._lease.lock_prompt_queue()?;
    if !active_dispatch(attempt_dir, prompt_id)?
        .is_some_and(|current| Arc::ptr_eq(&current, &dispatch))
    {
        return Ok(missing);
    }
    let result = maintenance::check_write_under_lease(&dispatch._lease, LogKind::Timeline)
        .and_then(|_| finish(&dispatch));
    take_dispatch(&dispatch_prompt_key(attempt_dir, prompt_id), &dispatch)?;
    result
}

fn load_and_reconcile_unlocked(attempt_dir: &Utf8Path) -> Result<PromptQueue> {
    let mut queue = load_queue_unlocked(attempt_dir)?;
    if reconcile_queue_unlocked(attempt_dir, &mut queue, QueueAction::Reconcile)? {
        persist_mutation_unlocked(attempt_dir, &mut queue)?;
    }
    Ok(queue)
}

/// Hold queue admission across a short read-only decision. Never reconcile dispatches,
/// scan the timeline or rewrite a queue as a side effect of delivery settlement.
pub(crate) fn with_prompt_queue_snapshot<T>(
    attempt_dir: &Utf8Path,
    operation: impl FnOnce(&PromptQueue) -> Result<T>,
) -> Result<T> {
    with_queue_lock(attempt_dir, |_| {
        let queue = load_queue_unlocked(attempt_dir)?;
        anyhow::ensure!(
            queue.version == PROMPT_QUEUE_VERSION,
            "acp.invalid_queue_version"
        );
        operation(&queue)
    })
}

enum QueueAction<'a> {
    Reconcile,
    Enqueue(&'a AttemptLease),
    Retry(&'a AttemptLease),
}

// Check repaired branches and any required receipts together. Replaying a
// missing checkpoint before this decision would read the same journal twice.
// Only a prospective dispatch may change a pending turn identity.
fn reconcile_queue_unlocked(
    attempt_dir: &Utf8Path,
    queue: &mut PromptQueue,
    action: QueueAction<'_>,
) -> Result<bool> {
    let needs_version_reconciliation = queue.version < PROMPT_QUEUE_VERSION;
    let mut has_orphaned_dispatch = false;
    let mut changed = needs_version_reconciliation;
    // Suspensions persisted before reasons existed can only originate from a
    // user stop; infer that instead of presenting an unexplained pause.
    if queue.auto_dispatch_suspended && queue.suspension_reason.is_none() {
        queue.suspension_reason = Some(SuspensionReason::Stopped);
        changed = true;
    }
    for item in &mut queue.items {
        if needs_version_reconciliation {
            item.quotes.retain(|quote| !quote.text.trim().is_empty());
        }
        match item.state {
            QueuedPromptState::Dispatching if !dispatch_is_active(attempt_dir, item) => {
                has_orphaned_dispatch = true;
            }
            QueuedPromptState::Editing if !edit_is_active(attempt_dir, &item.id) => {}
            _ => continue,
        }
        item.state = QueuedPromptState::Queued;
        changed = true;
    }
    let terminal = if matches!(action, QueueAction::Retry(_)) {
        pending_terminal_turn(attempt_dir, queue)?
    } else {
        None
    };
    // Reconcile stranded and legacy items together. An ordinary retry only
    // looks up the matching turn, never every unsent successor.
    let check_all = has_orphaned_dispatch || needs_version_reconciliation;
    if check_all || terminal.is_some() {
        let ids = queue
            .items
            .iter()
            .filter(|item| {
                item.state == QueuedPromptState::Queued
                    && (check_all || terminal.as_ref() == Some(&item.prompt_id))
            })
            .map(|item| item.prompt_id.as_str());
        let accepted = match action {
            QueueAction::Enqueue(lease) | QueueAction::Retry(lease) => {
                maintenance::verified_dispatch_receipts(lease, ids)?
            }
            QueueAction::Reconcile => {
                maintenance::dispatch_receipts_under_writer(attempt_dir, ids)?
            }
        };
        if terminal.is_some() {
            anyhow::ensure!(
                pending_terminal_turn(attempt_dir, queue)? == terminal,
                MaintenanceError::RecheckRequired
            );
        }
        queue.items.retain_mut(|item| {
            if item.state != QueuedPromptState::Queued {
                return true;
            }
            if accepted.contains(&item.prompt_id) {
                return false;
            }
            if terminal.as_ref() == Some(&item.prompt_id) {
                item.renew_turn();
            }
            true
        });
        changed = true;
    } else if let QueueAction::Enqueue(lease) | QueueAction::Retry(lease) = action {
        maintenance::verify_repaired_execution(lease)?;
    }
    if has_orphaned_dispatch {
        suspend_interrupted_queue(queue);
    }
    Ok(changed)
}

fn load_queue_unlocked(attempt_dir: &Utf8Path) -> Result<PromptQueue> {
    let path = queue_path(attempt_dir);
    if path.try_exists()? {
        read_json::<PromptQueue>(&path)
    } else {
        Ok(PromptQueue::default())
    }
}

fn mark_dispatch_active(
    lease: &AttemptLease,
    attempt_dir: &Utf8Path,
    item: QueuedPrompt,
) -> Result<ClaimedPrompt> {
    let dispatch = Arc::new(ActiveDispatch {
        _lease: lease.share_writer(),
        queue_path: queue_path(attempt_dir).to_string(),
        item_id: item.id.clone(),
    });
    let owner = Arc::downgrade(&dispatch);
    ACTIVE_DISPATCHES
        .lock()
        .map_err(|_| anyhow!("active prompt dispatch registry poisoned"))?
        .insert(dispatch_prompt_key(attempt_dir, &item.prompt_id), dispatch);
    Ok(ClaimedPrompt { item, owner })
}

fn clear_dispatch_active(attempt_dir: &Utf8Path, item_id: &str) -> Result<()> {
    let queue_path = queue_path(attempt_dir).to_string();
    ACTIVE_DISPATCHES
        .lock()
        .map_err(|_| anyhow!("active prompt dispatch registry poisoned"))?
        .retain(|_, dispatch| dispatch.queue_path != queue_path || dispatch.item_id != item_id);
    Ok(())
}

fn mark_edit_active(
    lease: &AttemptLease,
    attempt_dir: &Utf8Path,
    item_id: &str,
    revision: u64,
) -> Result<()> {
    let key = edit_item_key(attempt_dir, item_id);
    let deadline = tokio::time::Instant::now() + EDIT_RESERVATION_TTL;
    // Desktop IPC runs on the existing Tokio runtime. Release a lost handoff
    // even if no more IPC calls arrive. Never mutate the queue from a timer.
    let expiry = tokio::runtime::Handle::try_current().ok().map(|runtime| {
        let key = key.clone();
        runtime.spawn(async move {
            tokio::time::sleep_until(deadline).await;
            edit_active_by_key(&key);
        })
    });
    let previous = ACTIVE_EDIT_RESERVATIONS
        .lock()
        .map_err(|_| anyhow!("active prompt edit registry poisoned"))?
        .insert(
            key,
            EditReservation {
                _lease: lease.share_writer(),
                revision,
                deadline,
                expiry,
            },
        );
    drop(previous);
    Ok(())
}

fn clear_edit_active(attempt_dir: &Utf8Path, item_id: &str) -> Result<()> {
    let removed = ACTIVE_EDIT_RESERVATIONS
        .lock()
        .map_err(|_| anyhow!("active prompt edit registry poisoned"))?
        .remove(&edit_item_key(attempt_dir, item_id));
    drop(removed);
    Ok(())
}

fn edit_is_active(attempt_dir: &Utf8Path, item_id: &str) -> bool {
    edit_active_by_key(&edit_item_key(attempt_dir, item_id))
}

// Called under the queue lock. Unrelated queue mutations may advance the
// durable revision while this exact reservation still owns its handoff.
fn owns_edit(
    attempt_dir: &Utf8Path,
    item_id: &str,
    revision: u64,
) -> Result<bool, PromptQueueError> {
    let edits = ACTIVE_EDIT_RESERVATIONS
        .lock()
        .map_err(|_| PromptQueueError::Storage)?;
    Ok(edits
        .get(&edit_item_key(attempt_dir, item_id))
        .is_some_and(|edit| {
            edit.revision == revision && edit.deadline > tokio::time::Instant::now()
        }))
}

// Recheck the current reservation: an earlier timer must never release a
// newer handoff of the same item. Synchronous queue users also expire lazily.
fn edit_active_by_key(key: &str) -> bool {
    let Ok(mut reservations) = ACTIVE_EDIT_RESERVATIONS.lock() else {
        return true;
    };
    if reservations
        .get(key)
        .is_some_and(|edit| edit.deadline > tokio::time::Instant::now())
    {
        return true;
    }
    // Closing the last writer may schedule pending maintenance.
    let expired = reservations.remove(key);
    drop(reservations);
    drop(expired);
    false
}

fn edit_item_key(attempt_dir: &Utf8Path, item_id: &str) -> String {
    format!("{}::{item_id}", queue_path(attempt_dir))
}

fn dispatch_is_active(attempt_dir: &Utf8Path, item: &QueuedPrompt) -> bool {
    ACTIVE_DISPATCHES.lock().is_ok_and(|dispatches| {
        dispatches
            .get(&dispatch_prompt_key(attempt_dir, &item.prompt_id))
            .is_some_and(|dispatch| dispatch.item_id == item.id)
    })
}

fn dispatch_prompt_key(attempt_dir: &Utf8Path, prompt_id: &str) -> String {
    format!("{}::{prompt_id}", queue_path(attempt_dir))
}

fn persist_mutation_unlocked(attempt_dir: &Utf8Path, queue: &mut PromptQueue) -> Result<()> {
    queue.version = PROMPT_QUEUE_VERSION;
    queue.revision = queue.revision.saturating_add(1);
    write_json(&queue_path(attempt_dir), queue)
}

fn with_queue_lock<T>(
    attempt_dir: &Utf8Path,
    operation: impl FnOnce(&AttemptLease) -> Result<T>,
) -> Result<T> {
    let lease = queue_writer(attempt_dir)?;
    let _guard = lease.lock_prompt_queue()?;
    operation(&lease)
}

fn with_typed_queue_lock<T>(
    attempt_dir: &Utf8Path,
    operation: impl FnOnce(&AttemptLease) -> Result<T, PromptQueueError>,
) -> Result<T, PromptQueueError> {
    let lease = queue_writer(attempt_dir).map_err(|_| PromptQueueError::Storage)?;
    let _guard = lease
        .lock_prompt_queue()
        .map_err(|_| PromptQueueError::Storage)?;
    operation(&lease)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::events::{append_timeline_patch, user_prompt_event};
    use crate::provider::conversation_prompt_text;

    fn attempt_dir(temp: &tempfile::TempDir) -> Utf8PathBuf {
        Utf8PathBuf::from_path_buf(temp.path().join("attempt-001")).unwrap()
    }

    #[test]
    fn queue_limits_capacity() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        for index in 0..MAX_QUEUED_PROMPTS {
            enqueue_prompt(&dir, format!("item-{index}"), Vec::new()).unwrap();
        }
        assert_eq!(
            enqueue_prompt(&dir, "overflow".to_string(), Vec::new()),
            Err(PromptQueueError::Full)
        );
    }

    #[test]
    fn queue_accepts_attachment_only_payloads_and_rejects_a_fully_empty_payload() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        let queued = enqueue_prompt(
            &dir,
            ConversationPromptInput {
                context_connections: Vec::new(),
                display_text: String::new(),
                quotes: Vec::new(),
                role: None,
                workspace_files: Vec::new(),
            },
            vec!["C:/temp/context.txt".to_string()],
        )
        .unwrap();

        assert!(queued.content.is_empty());
        assert_eq!(queued.attachment_paths, vec!["C:/temp/context.txt"]);
        assert_eq!(
            enqueue_prompt(&dir, String::new(), Vec::new()),
            Err(PromptQueueError::Empty)
        );
    }

    #[test]
    fn queue_accepts_role_only_payloads_and_restores_the_role_snapshot() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        let role = UserPromptRole {
            profile_id: "pf-dev".to_string(),
            name: "开发".to_string(),
            content: "完整角色定义".to_string(),
        };
        let queued = enqueue_prompt(
            &dir,
            ConversationPromptInput {
                context_connections: Vec::new(),
                display_text: String::new(),
                quotes: Vec::new(),
                role: Some(role.clone()),
                workspace_files: Vec::new(),
            },
            Vec::new(),
        )
        .unwrap();

        assert!(queued.content.is_empty());
        assert_eq!(queued.role.as_ref(), Some(&role));

        let restored = take_queued_prompt(&dir, &queued.id).unwrap();
        assert_eq!(restored.0.role.as_ref(), Some(&role));
        assert!(restored.0.content.is_empty());
    }

    #[test]
    fn queue_preserves_structured_quotes_until_dispatch() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        let queued = enqueue_prompt(
            &dir,
            ConversationPromptInput {
                display_text: "继续解释".to_string(),
                quotes: vec![UserPromptQuote {
                    id: "quote-1".to_string(),
                    text: "Agent 原文".to_string(),
                    source: crate::provider::UserPromptQuoteSource::AgentMessage {
                        message_key: "message-1".to_string(),
                    },
                }],
                role: None,
                workspace_files: Vec::new(),
                context_connections: Vec::new(),
            },
            Vec::new(),
        )
        .unwrap();

        let claimed = claim_queued_prompt(&dir, &queued.id).unwrap();
        assert_eq!(claimed.content, "继续解释");
        assert!(
            conversation_prompt_text(
                &claimed.content,
                &claimed.quotes,
                crate::config::DesktopLanguage::En
            )
            .starts_with("> Agent 原文")
        );
        assert_eq!(
            claimed.quotes[0].source,
            crate::provider::UserPromptQuoteSource::AgentMessage {
                message_key: "message-1".to_string()
            }
        );
    }

    #[test]
    fn queue_preserves_workspace_file_references_until_dispatch() {
        let temp = tempfile::TempDir::new().unwrap();
        let dir = attempt_dir(&temp);
        let reference = crate::provider::PromptWorkspaceFileRef::Workspace {
            project_id: "project-001".to_string(),
            relative_path: "src/WorkspaceFileTree.tsx".to_string(),
        };
        let queued = enqueue_prompt(
            &dir,
            ConversationPromptInput {
                context_connections: Vec::new(),
                display_text: String::new(),
                quotes: Vec::new(),
                role: None,
                workspace_files: vec![reference.clone()],
            },
            Vec::new(),
        )
        .unwrap();

        let claimed = claim_queued_prompt(&dir, &queued.id).unwrap();
        let restored = load_prompt_queue(&dir).unwrap();

        assert!(claimed.content.is_empty());
        assert_eq!(claimed.workspace_files, vec![reference.clone()]);
        assert_eq!(
            restored.items[0].workspace_files,
            vec![reference],
            "the persisted dispatching item must retain lightweight references"
        );
    }

    #[test]
    fn queued_prompt_projects_its_complete_authoring_payload() {
        let temp = tempfile::TempDir::new().unwrap();
        let dir = attempt_dir(&temp);
        let role = UserPromptRole {
            profile_id: "pf-dev".to_string(),
            name: "开发".to_string(),
            content: "完整角色定义".to_string(),
        };
        let queued = enqueue_prompt(
            &dir,
            ConversationPromptInput {
                context_connections: Vec::new(),
                display_text: "继续修改".to_string(),
                quotes: vec![UserPromptQuote {
                    id: "quote-1".to_string(),
                    text: "Agent 原文".to_string(),
                    source: crate::provider::UserPromptQuoteSource::AgentMessage {
                        message_key: "message-1".to_string(),
                    },
                }],
                role: Some(role.clone()),
                workspace_files: vec![crate::provider::PromptWorkspaceFileRef::Workspace {
                    project_id: "project-001".to_string(),
                    relative_path: "src/WorkspaceFileTree.tsx".to_string(),
                }],
            },
            Vec::new(),
        )
        .unwrap();

        let input = queued.to_conversation_prompt_input();

        assert_eq!(input.display_text, queued.content);
        assert_eq!(input.quotes, queued.quotes);
        assert_eq!(input.role.as_ref(), Some(&role));
        assert_eq!(input.workspace_files, queued.workspace_files);
    }

    #[test]
    fn queue_persists_restores_and_dispatches_fixed_file_sources_without_rebasing() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        let locator = serde_json::json!({"projectId":"p", "taskId":"t", "taskUuid":"uuid", "runId":"r",
            "roundId":"round", "nodeId":"n", "attemptId":"a", "branchId":"root"});
        let sources: Vec<crate::provider::PromptWorkspaceFileRef> = serde_json::from_value(serde_json::json!([
            {"kind":"artifact", "locator":locator, "name":"review.json"},
            {"kind":"turn-file", "locator":locator, "changeSetId":"set", "changeId":"change"},
            {"kind":"git-file", "projectId":"p", "workspacePath":"D:/old-worktree", "relativePath":"src/a.ts"}
        ])).unwrap();
        let input = ConversationPromptInput {
            context_connections: Vec::new(),
            display_text: String::new(),
            quotes: vec![],
            role: None,
            workspace_files: sources.clone(),
        };
        let queued = enqueue_prompt(&dir, input.clone(), vec![]).unwrap();
        assert_eq!(
            load_prompt_queue(&dir).unwrap().items[0].workspace_files,
            sources
        );
        let restored = take_queued_prompt(&dir, &queued.id).unwrap().0;
        assert_eq!(
            restored.to_conversation_prompt_input().workspace_files,
            sources
        );
        let queued = enqueue_prompt(&dir, input, vec![]).unwrap();
        assert_eq!(
            claim_queued_prompt(&dir, &queued.id)
                .unwrap()
                .to_conversation_prompt_input()
                .workspace_files,
            sources
        );
    }

    #[test]
    fn reading_a_queued_prompt_for_editing_reserves_but_does_not_consume_it() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        let queued = enqueue_prompt(&dir, "edit me".to_string(), Vec::new()).unwrap();
        let revision = load_prompt_queue(&dir).unwrap().revision;

        let (read, queue) = read_queued_prompt(&dir, &queued.id).unwrap();

        assert_eq!(read.content, queued.content);
        assert_eq!(read.state, QueuedPromptState::Editing);
        assert_eq!(queue.items[0].id, queued.id);
        assert_eq!(queue.items[0].state, QueuedPromptState::Editing);
        assert_eq!(queue.revision, revision + 1);
        // A second editor and the automatic dispatcher cannot claim the reservation.
        assert_eq!(
            read_queued_prompt(&dir, &queued.id).unwrap_err(),
            PromptQueueError::Editing
        );

        let released = release_queued_prompt_edit(&dir, &queued.id, queue.revision).unwrap();
        assert_eq!(released.items[0].state, QueuedPromptState::Queued);
        let (read_again, _) = read_queued_prompt(&dir, &queued.id).unwrap();
        assert_eq!(read_again.content, queued.content);
        delete_queued_prompt(&dir, &queued.id, QueuedPromptDeleteIntent::User).unwrap();
        assert_eq!(
            read_queued_prompt(&dir, "queued-missing").unwrap_err(),
            PromptQueueError::NotFound
        );
    }

    #[test]
    fn editing_conflicts_report_the_editing_boundary_for_reads_and_claims() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        let queued = enqueue_prompt(&dir, "handoff in progress".to_string(), Vec::new()).unwrap();
        let (_, editing) = read_queued_prompt(&dir, &queued.id).unwrap();

        // A competing editor must not be told the item is being dispatched.
        assert_eq!(
            read_queued_prompt(&dir, &queued.id).unwrap_err(),
            PromptQueueError::Editing
        );
        // Immediate dispatch must not steal a payload the composer is receiving.
        assert_eq!(
            claim_queued_prompt(&dir, &queued.id).unwrap_err(),
            PromptQueueError::Editing
        );

        release_queued_prompt_edit(&dir, &queued.id, editing.revision).unwrap();
        let claimed = claim_queued_prompt(&dir, &queued.id).unwrap();
        assert_eq!(claimed.state, QueuedPromptState::Dispatching);
    }

    #[test]
    fn an_active_edit_reservation_survives_queue_loads() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        let queued = enqueue_prompt(&dir, "still handing over".to_string(), Vec::new()).unwrap();
        read_queued_prompt(&dir, &queued.id).unwrap();

        let queue = load_prompt_queue(&dir).unwrap();

        assert_eq!(queue.items[0].state, QueuedPromptState::Editing);
        assert!(edit_is_active(&dir, &queued.id));
        release_queued_prompt_edit(&dir, &queued.id, queue.revision).unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn active_edit_holds_ownership_until_release_or_expiry() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        let queued = enqueue_prompt(&dir, "handoff".to_owned(), vec![]).unwrap();
        let (_, active) = read_queued_prompt(&dir, &queued.id).unwrap();
        assert!(AttemptLease::try_maintenance(&dir).is_err());
        release_queued_prompt_edit(&dir, &queued.id, active.revision).unwrap();
        assert!(AttemptLease::try_maintenance(&dir).is_ok());
        let (_, later) = read_queued_prompt(&dir, &queued.id).unwrap();
        tokio::task::yield_now().await;
        tokio::time::advance(EDIT_RESERVATION_TTL).await;
        tokio::task::yield_now().await;
        assert_eq!(
            delete_queued_prompt(
                &dir,
                &queued.id,
                QueuedPromptDeleteIntent::ConfirmEdit(later.revision)
            ),
            Err(PromptQueueError::RevisionConflict)
        );
        release_queued_prompt_edit(&dir, &queued.id, later.revision).unwrap();
        assert_eq!(read_prompt_queue_snapshot(&dir).unwrap(), later);
        let lease = AttemptLease::try_maintenance(&dir).unwrap();
        assert!(!reconcile_idle_queue_under_lease(&lease, active.revision).unwrap());
        assert_eq!(read_prompt_queue_snapshot(&dir).unwrap(), later);
        // An edit needs no proof of delivery. Even unreadable timeline bytes
        // must not turn this into a history repair or an automatic send.
        std::fs::write(dir.join("acp.timeline.jsonl"), b"{").unwrap();
        assert!(reconcile_idle_queue_under_lease(&lease, later.revision).unwrap());
        let restored = read_prompt_queue_snapshot(&dir).unwrap();
        assert_eq!(restored.items, vec![queued]);
        assert!(restored.auto_dispatch_suspended);
    }

    #[tokio::test(start_paused = true)]
    async fn an_expired_edit_reservation_is_reconciled_back_to_queued() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        let queued = enqueue_prompt(&dir, "orphaned handoff".to_string(), Vec::new()).unwrap();
        read_queued_prompt(&dir, &queued.id).unwrap();
        tokio::time::advance(EDIT_RESERVATION_TTL).await;

        let queue = load_prompt_queue(&dir).unwrap();

        assert_eq!(queue.items[0].state, QueuedPromptState::Queued);
        assert!(!edit_is_active(&dir, &queued.id));
        // The automatic dispatcher can send it again without an app restart.
        assert!(matches!(
            claim_next_for_auto_dispatch(&dir, queue.revision).unwrap(),
            AutoClaimResult::Claimed(item) if item.id == queued.id
        ));
    }

    #[test]
    fn orphaned_edit_reservation_is_restored_after_process_state_is_lost() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        let queued = enqueue_prompt(&dir, "recover edit".to_string(), Vec::new()).unwrap();
        let mut persisted = load_prompt_queue(&dir).unwrap();
        persisted.items[0].state = QueuedPromptState::Editing;
        crate::storage::write_json(&queue_path(&dir), &persisted).unwrap();

        let recovered = settle_dispatching_prompts(&dir).unwrap();

        assert_eq!(recovered.items[0].id, queued.id);
        assert_eq!(recovered.items[0].state, QueuedPromptState::Queued);
        assert!(matches!(
            claim_next_for_auto_dispatch(&dir, recovered.revision).unwrap(),
            AutoClaimResult::Claimed(item) if item.id == queued.id
        ));
    }

    #[test]
    fn reading_a_dispatching_prompt_for_editing_is_rejected() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        let queued = enqueue_prompt(&dir, "in flight".to_string(), Vec::new()).unwrap();
        claim_queued_prompt(&dir, &queued.id).unwrap();

        assert_eq!(
            read_queued_prompt(&dir, &queued.id).unwrap_err(),
            PromptQueueError::Dispatching
        );
        assert_eq!(
            load_prompt_queue(&dir).unwrap().items[0].state,
            QueuedPromptState::Dispatching
        );
    }

    #[test]
    fn reorder_queued_prompts_persists_the_requested_order_and_preserves_payloads() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        let first = enqueue_prompt(
            &dir,
            ConversationPromptInput {
                context_connections: Vec::new(),
                display_text: "first".to_string(),
                quotes: vec![UserPromptQuote {
                    id: "quote-1".to_string(),
                    text: "Agent 原文".to_string(),
                    source: crate::provider::UserPromptQuoteSource::AgentMessage {
                        message_key: "textDelta-message-1".to_string(),
                    },
                }],
                role: None,
                workspace_files: Vec::new(),
            },
            Vec::new(),
        )
        .unwrap();
        let second = enqueue_prompt(&dir, "second".to_string(), Vec::new()).unwrap();
        let third =
            enqueue_prompt(&dir, "third".to_string(), vec!["C:/third.png".to_string()]).unwrap();
        let revision = load_prompt_queue(&dir).unwrap().revision;

        let queue = reorder_queued_prompts(
            &dir,
            revision,
            vec![third.id.clone(), first.id.clone(), second.id.clone()],
        )
        .unwrap();

        assert_eq!(
            queue
                .items
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            vec![third.id.as_str(), first.id.as_str(), second.id.as_str()]
        );
        assert_eq!(queue.items[0].attachment_paths, vec!["C:/third.png"]);
        assert_eq!(queue.items[1].quotes, first.quotes);
        assert_eq!(queue.revision, revision + 1);
        assert_eq!(load_prompt_queue(&dir).unwrap(), queue);
    }

    #[test]
    fn reorder_queued_prompts_rejects_stale_or_invalid_orders_without_mutating_the_queue() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        let first = enqueue_prompt(&dir, "first".to_string(), Vec::new()).unwrap();
        let second = enqueue_prompt(&dir, "second".to_string(), Vec::new()).unwrap();
        let original = load_prompt_queue(&dir).unwrap();

        assert_eq!(
            reorder_queued_prompts(
                &dir,
                original.revision.saturating_sub(1),
                vec![second.id.clone(), first.id.clone()],
            ),
            Err(PromptQueueError::RevisionConflict)
        );
        assert_eq!(load_prompt_queue(&dir).unwrap(), original);

        assert_eq!(
            reorder_queued_prompts(
                &dir,
                original.revision,
                vec![first.id.clone(), first.id.clone()],
            ),
            Err(PromptQueueError::InvalidOrder)
        );
        assert_eq!(load_prompt_queue(&dir).unwrap(), original);

        let unchanged = reorder_queued_prompts(
            &dir,
            original.revision,
            vec![first.id.clone(), second.id.clone()],
        )
        .unwrap();
        assert_eq!(unchanged.revision, original.revision);
        assert_eq!(unchanged, original);
    }

    #[test]
    fn taking_a_queued_prompt_returns_its_complete_authoring_payload_and_removes_it() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        let queued = enqueue_prompt(
            &dir,
            ConversationPromptInput {
                context_connections: Vec::new(),
                display_text: "restore me".to_string(),
                quotes: vec![UserPromptQuote {
                    id: "quote-1".to_string(),
                    text: "quoted".to_string(),
                    source: crate::provider::UserPromptQuoteSource::AgentMessage {
                        message_key: "message-1".to_string(),
                    },
                }],
                role: None,
                workspace_files: Vec::new(),
            },
            vec!["C:/evidence.png".to_string()],
        )
        .unwrap();

        let (restored, queue) = take_queued_prompt(&dir, &queued.id).unwrap();

        assert_eq!(restored, queued);
        assert!(queue.items.is_empty());
        assert!(load_prompt_queue(&dir).unwrap().items.is_empty());
    }

    #[test]
    fn real_user_revision_preempts_automatic_claim() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        enqueue_prompt(&dir, "queued".to_string(), Vec::new()).unwrap();
        let revision = current_revision(&dir).unwrap();
        mark_user_priority(&dir).unwrap();
        assert_eq!(
            claim_next_for_auto_dispatch(&dir, revision).unwrap(),
            AutoClaimResult::Preempted
        );
        assert_eq!(load_prompt_queue(&dir).unwrap().items.len(), 1);
    }

    #[test]
    fn running_worker_claims_current_head_while_deferred_dispatch_stays_preempted() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        let first = enqueue_prompt(&dir, "first".to_owned(), vec![]).unwrap();
        let revision = current_revision(&dir).unwrap();
        enqueue_prompt(&dir, "second".to_owned(), vec![]).unwrap();
        assert_eq!(
            claim_next_for_auto_dispatch(&dir, revision).unwrap(),
            AutoClaimResult::Preempted
        );
        let AutoClaimResult::Claimed(item) = claim_next_for_running_worker(&dir).unwrap() else {
            panic!("expected the current head");
        };
        assert_eq!(item.id, first.id);
        complete_accepted_prompt(&dir, &item.prompt_id).unwrap();
        assert_eq!(load_prompt_queue(&dir).unwrap().items[0].content, "second");
    }

    #[test]
    fn automatic_reply_batch_counts_until_terminal_completion_then_resets() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);

        assert_eq!(
            record_auto_dispatch_reply_completion(&dir, true).unwrap(),
            1
        );
        assert_eq!(
            record_auto_dispatch_reply_completion(&dir, true).unwrap(),
            2
        );
        assert_eq!(
            record_auto_dispatch_reply_completion(&dir, false).unwrap(),
            3
        );
        assert_eq!(
            record_auto_dispatch_reply_completion(&dir, false).unwrap(),
            1
        );
    }

    #[test]
    fn clearing_automatic_reply_batch_starts_the_next_batch_from_one() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);

        assert_eq!(
            record_auto_dispatch_reply_completion(&dir, true).unwrap(),
            1
        );
        clear_auto_dispatch_reply_batch(&dir).unwrap();
        assert_eq!(
            record_auto_dispatch_reply_completion(&dir, false).unwrap(),
            1
        );
    }

    #[test]
    fn accepted_manual_use_removes_selected_item_without_reordering_remaining_items() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        let first = enqueue_prompt(&dir, "first".to_string(), Vec::new()).unwrap();
        let second = enqueue_prompt(&dir, "second".to_string(), Vec::new()).unwrap();
        let third = enqueue_prompt(&dir, "third".to_string(), Vec::new()).unwrap();
        let claimed = claim_queued_prompt(&dir, &second.id).unwrap();
        assert_eq!(claimed.id, second.id);
        assert!(complete_accepted_prompt(&dir, &claimed.prompt_id).unwrap());
        let queue = load_prompt_queue(&dir).unwrap();
        assert_eq!(
            queue
                .items
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            vec![first.id.as_str(), third.id.as_str()]
        );
    }

    #[test]
    fn ordinary_prompt_acceptance_does_not_touch_queue_storage() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);

        assert!(!complete_accepted_prompt(&dir, "ordinary-direct-prompt").unwrap());
        assert!(!queue_path(&dir).exists());
    }

    #[test]
    fn accepted_prompt_id_only_completes_its_active_dispatch() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        let item = enqueue_prompt(&dir, "queued".to_string(), Vec::new()).unwrap();
        claim_queued_prompt(&dir, &item.id).unwrap();

        assert!(!complete_accepted_prompt(&dir, "different-prompt").unwrap());
        assert_eq!(
            load_prompt_queue(&dir).unwrap().items[0].state,
            QueuedPromptState::Dispatching
        );
        assert!(complete_accepted_prompt(&dir, &item.prompt_id).unwrap());
        assert!(load_prompt_queue(&dir).unwrap().items.is_empty());
    }

    #[test]
    fn runtime_settlement_only_releases_the_matching_dispatch() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        let first = enqueue_prompt(&dir, "first".to_string(), Vec::new()).unwrap();
        let second = enqueue_prompt(&dir, "second".to_string(), Vec::new()).unwrap();
        let first = claim_queued_prompt(&dir, &first.id).unwrap();
        let second = claim_queued_prompt(&dir, &second.id).unwrap();

        assert!(settle_dispatching_prompt(&dir, &first.prompt_id).unwrap());
        let queue = load_prompt_queue(&dir).unwrap();
        assert_eq!(
            queue
                .items
                .iter()
                .find(|item| item.id == first.id)
                .unwrap()
                .state,
            QueuedPromptState::Queued
        );
        assert_eq!(
            queue
                .items
                .iter()
                .find(|item| item.id == second.id)
                .unwrap()
                .state,
            QueuedPromptState::Dispatching
        );
        assert!(settle_dispatching_prompt(&dir, &second.prompt_id).unwrap());
    }

    #[test]
    fn active_prompt_identity_is_scoped_to_its_attempt() {
        let temp = tempfile::tempdir().unwrap();
        let first_dir = Utf8PathBuf::from_path_buf(temp.path().join("attempt-001")).unwrap();
        let second_dir = Utf8PathBuf::from_path_buf(temp.path().join("attempt-002")).unwrap();
        let first = enqueue_prompt(&first_dir, "first".to_string(), Vec::new()).unwrap();
        let second = enqueue_prompt(&second_dir, "second".to_string(), Vec::new()).unwrap();
        let mut second_queue = load_prompt_queue(&second_dir).unwrap();
        second_queue.items[0].prompt_id = first.prompt_id.clone();
        write_json(&queue_path(&second_dir), &second_queue).unwrap();
        claim_queued_prompt(&first_dir, &first.id).unwrap();
        claim_queued_prompt(&second_dir, &second.id).unwrap();

        assert!(complete_accepted_prompt(&first_dir, &first.prompt_id).unwrap());
        assert!(load_prompt_queue(&first_dir).unwrap().items.is_empty());
        assert_eq!(load_prompt_queue(&second_dir).unwrap().items.len(), 1);
        assert!(complete_accepted_prompt(&second_dir, &first.prompt_id).unwrap());
    }

    #[test]
    fn live_projection_does_not_restore_an_in_process_dispatch() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        let item = enqueue_prompt(&dir, "queued".to_string(), Vec::new()).unwrap();
        let claimed = claim_queued_prompt(&dir, &item.id).unwrap();

        let queue = load_prompt_queue(&dir).unwrap();
        assert_eq!(queue.items[0].state, QueuedPromptState::Dispatching);
        assert!(claimed.settle(&dir).unwrap());
        assert_eq!(
            load_prompt_queue(&dir).unwrap().items[0].state,
            QueuedPromptState::Queued
        );
    }

    #[test]
    fn orphaned_dispatch_is_restored_after_process_state_is_lost() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        let item = enqueue_prompt(&dir, "survives restart".to_string(), Vec::new()).unwrap();
        claim_queued_prompt(&dir, &item.id).unwrap();
        clear_dispatch_active(&dir, &item.id).unwrap();

        let queue = load_prompt_queue(&dir).unwrap();
        assert_eq!(queue.items.len(), 1);
        assert_eq!(queue.items[0].content, "survives restart");
        assert_eq!(queue.items[0].state, QueuedPromptState::Queued);
        assert_eq!(
            claim_next_for_auto_dispatch(&dir, queue.revision).unwrap(),
            AutoClaimResult::Suspended
        );
    }

    #[test]
    fn orphaned_dispatch_distinguishes_empty_history_from_a_missing_journal() {
        for accepted in [true, false] {
            let temp = tempfile::tempdir().unwrap();
            let dir = attempt_dir(&temp);
            let item = enqueue_prompt(&dir, "first".to_string(), vec![]).unwrap();
            claim_queued_prompt(&dir, &item.id).unwrap();
            clear_dispatch_active(&dir, &item.id).unwrap();
            let log = dir.join("acp.timeline.jsonl");
            if accepted {
                let event = user_prompt_event(
                    1,
                    "session-001".into(),
                    item.content.clone(),
                    Some(item.prompt_id.clone()),
                    false,
                    vec![],
                );
                append_timeline_patch(&log, event.id.clone(), event.seq, &event).unwrap();
            }
            let page = crate::acp::timeline::read_indexed_timeline_page(&log, None, None, None, 10)
                .unwrap();
            assert_eq!(page.events.len(), usize::from(accepted));
            let index = log.with_extension("index.json");
            let original = std::fs::read(&index).unwrap();
            if accepted {
                std::fs::remove_file(&log).unwrap();
            }
            assert!(!log.exists());
            let before = read_prompt_queue_snapshot(&dir).unwrap();
            let lease = AttemptLease::try_maintenance(&dir).unwrap();
            let result = reconcile_idle_queue_under_lease(&lease, before.revision);
            let after = read_prompt_queue_snapshot(&dir).unwrap();
            if accepted {
                assert_eq!(
                    result.unwrap_err().downcast_ref(),
                    Some(&maintenance::MaintenanceError::InvalidEvidence)
                );
                assert_eq!(after, before);
            } else {
                assert!(result.unwrap());
                assert_eq!(after.items, [item]);
                assert!(after.auto_dispatch_suspended);
            }
            assert!(!log.exists());
            assert_eq!(std::fs::read(&index).unwrap(), original);
        }
    }

    #[test]
    fn cancelled_turn_does_not_restore_a_durably_accepted_dispatch() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        let item = enqueue_prompt(&dir, "accepted".to_string(), Vec::new()).unwrap();
        claim_queued_prompt(&dir, &item.id).unwrap();
        let event = user_prompt_event(
            1,
            "session-001".to_string(),
            item.content.clone(),
            Some(item.prompt_id.clone()),
            false,
            Vec::new(),
        );
        append_timeline_patch(
            &dir.join("acp.timeline.jsonl"),
            event.id.clone(),
            event.seq,
            &event,
        )
        .unwrap();

        let queue = settle_dispatching_prompts(&dir).unwrap();

        assert!(queue.items.is_empty());
        assert!(load_prompt_queue(&dir).unwrap().items.is_empty());
        assert_eq!(
            delete_queued_prompt(&dir, &item.id, QueuedPromptDeleteIntent::User),
            Err(PromptQueueError::NotFound)
        );
    }

    #[test]
    fn failure_before_durable_acceptance_restores_the_dispatch() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        let item = enqueue_prompt(&dir, "not accepted".to_string(), Vec::new()).unwrap();
        claim_queued_prompt(&dir, &item.id).unwrap();

        let queue = settle_dispatching_prompts(&dir).unwrap();

        assert_eq!(queue.items.len(), 1);
        assert_eq!(queue.items[0].id, item.id);
        assert_eq!(queue.items[0].state, QueuedPromptState::Queued);
    }

    #[test]
    fn a_late_cleanup_or_terminal_retry_cannot_replace_a_new_dispatch() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        let item = enqueue_prompt(&dir, "retry".to_string(), Vec::new()).unwrap();
        let first = claim_queued_prompt(&dir, &item.id).unwrap();
        // Another completion can have taken a snapshot just before locking.
        let snapshot = first.owner.upgrade().unwrap();
        assert!(first.settle(&dir).unwrap());
        let second = claim_queued_prompt(&dir, &item.id).unwrap();
        assert!(first.owner.upgrade().is_some());
        assert!(!first.settle(&dir).unwrap());
        assert_eq!(
            recover_terminal_dispatch(&dir, &first).unwrap(),
            TerminalDispatchRecovery::Missing
        );
        drop(snapshot);
        assert_eq!(
            read_prompt_queue_snapshot(&dir).unwrap().items,
            [(*second).clone()]
        );
        assert!(second.settle(&dir).unwrap());
        drop(AttemptLease::try_maintenance(&dir).unwrap());
    }

    #[test]
    fn terminal_unaccepted_dispatch_receives_a_fresh_turn_identity() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        let item =
            enqueue_prompt(&dir, "retry after interruption".to_string(), Vec::new()).unwrap();
        let claimed = claim_queued_prompt(&dir, &item.id).unwrap();

        let TerminalDispatchRecovery::Reclaimed(reclaimed) =
            recover_terminal_dispatch(&dir, &claimed).unwrap()
        else {
            panic!("unaccepted terminal dispatch must be reclaimed");
        };
        assert_eq!(reclaimed.id, claimed.id);
        assert_ne!(reclaimed.prompt_id, claimed.prompt_id);
        assert!(reclaimed.prompt_id.starts_with(QUEUED_PROMPT_ID_PREFIX));
        assert_eq!(reclaimed.state, QueuedPromptState::Dispatching);
        assert!(complete_accepted_prompt(&dir, &reclaimed.prompt_id).unwrap());
        assert!(load_prompt_queue(&dir).unwrap().items.is_empty());
    }

    #[test]
    fn terminal_accepted_dispatch_is_removed_without_a_retry_turn() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        let item = enqueue_prompt(&dir, "already accepted".to_string(), Vec::new()).unwrap();
        let claimed = claim_queued_prompt(&dir, &item.id).unwrap();
        let event = user_prompt_event(
            1,
            "session-001".to_string(),
            claimed.content.clone(),
            Some(claimed.prompt_id.clone()),
            false,
            Vec::new(),
        );
        append_timeline_patch(
            &dir.join("acp.timeline.jsonl"),
            event.id.clone(),
            event.seq,
            &event,
        )
        .unwrap();

        assert_eq!(
            recover_terminal_dispatch(&dir, &claimed).unwrap(),
            TerminalDispatchRecovery::AlreadyAccepted
        );
        assert!(load_prompt_queue(&dir).unwrap().items.is_empty());
    }

    #[test]
    fn legacy_queued_item_is_removed_when_its_prompt_was_already_accepted() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        let item = enqueue_prompt(&dir, "legacy duplicate".to_string(), Vec::new()).unwrap();
        let mut legacy_queue = load_prompt_queue(&dir).unwrap();
        legacy_queue.version = 1;
        write_json(&queue_path(&dir), &legacy_queue).unwrap();
        let event = user_prompt_event(
            1,
            "session-001".to_string(),
            item.content,
            Some(item.prompt_id),
            false,
            Vec::new(),
        );
        append_timeline_patch(
            &dir.join("acp.timeline.jsonl"),
            event.id.clone(),
            event.seq,
            &event,
        )
        .unwrap();

        assert!(load_prompt_queue(&dir).unwrap().items.is_empty());
    }

    #[test]
    fn stop_suspends_auto_dispatch_until_a_real_user_submission_resumes_it() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        enqueue_prompt(&dir, "wait after stop".to_string(), Vec::new()).unwrap();
        suspend_auto_dispatch(&dir, SuspensionReason::Stopped).unwrap();
        let suspended_revision = current_revision(&dir).unwrap();
        assert_eq!(
            load_prompt_queue(&dir).unwrap().suspension_reason,
            Some(SuspensionReason::Stopped)
        );

        assert_eq!(
            claim_next_for_auto_dispatch(&dir, suspended_revision).unwrap(),
            AutoClaimResult::Suspended
        );
        assert_eq!(load_prompt_queue(&dir).unwrap().items.len(), 1);

        let resumed_revision = mark_user_priority(&dir).unwrap();
        let resumed = load_prompt_queue(&dir).unwrap();
        assert!(!resumed.auto_dispatch_suspended);
        assert_eq!(resumed.suspension_reason, None);
        assert!(matches!(
            claim_next_for_auto_dispatch(&dir, resumed_revision).unwrap(),
            AutoClaimResult::Claimed(_)
        ));
    }

    #[test]
    fn manual_use_resumes_a_queue_suspended_by_stop() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        let item = enqueue_prompt(&dir, "manual".to_string(), Vec::new()).unwrap();
        suspend_auto_dispatch(&dir, SuspensionReason::Stopped).unwrap();

        claim_queued_prompt(&dir, &item.id).unwrap();
        let queue = load_prompt_queue(&dir).unwrap();
        assert!(!queue.auto_dispatch_suspended);
        assert_eq!(queue.suspension_reason, None);
    }

    #[test]
    fn manual_mode_blocks_auto_claims_even_with_a_fresh_revision() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        enqueue_prompt(&dir, "held".to_string(), Vec::new()).unwrap();
        set_dispatch_mode(&dir, DispatchMode::Manual).unwrap();
        let manual_revision = current_revision(&dir).unwrap();

        assert_eq!(
            claim_next_for_auto_dispatch(&dir, manual_revision).unwrap(),
            AutoClaimResult::ManualMode
        );
        assert_eq!(load_prompt_queue(&dir).unwrap().items.len(), 1);

        set_dispatch_mode(&dir, DispatchMode::Auto).unwrap();
        let auto_revision = current_revision(&dir).unwrap();
        assert!(matches!(
            claim_next_for_auto_dispatch(&dir, auto_revision).unwrap(),
            AutoClaimResult::Claimed(_)
        ));
    }

    #[test]
    fn user_submissions_and_manual_claims_preserve_manual_mode() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        let first = enqueue_prompt(&dir, "first".to_string(), Vec::new()).unwrap();
        enqueue_prompt(&dir, "second".to_string(), Vec::new()).unwrap();
        set_dispatch_mode(&dir, DispatchMode::Manual).unwrap();
        suspend_auto_dispatch(&dir, SuspensionReason::Failed).unwrap();

        mark_user_priority(&dir).unwrap();
        let queue = load_prompt_queue(&dir).unwrap();
        assert_eq!(queue.dispatch_mode, DispatchMode::Manual);
        assert!(!queue.auto_dispatch_suspended);
        assert_eq!(queue.suspension_reason, None);

        claim_queued_prompt(&dir, &first.id).unwrap();
        assert_eq!(
            load_prompt_queue(&dir).unwrap().dispatch_mode,
            DispatchMode::Manual
        );
    }

    #[test]
    fn clearing_queued_prompts_keeps_dispatching_items_and_lifts_suspension() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        let queued = enqueue_prompt(&dir, "queued".to_string(), Vec::new()).unwrap();
        let dispatching = enqueue_prompt(&dir, "in flight".to_string(), Vec::new()).unwrap();
        claim_queued_prompt(&dir, &dispatching.id).unwrap();
        suspend_auto_dispatch(&dir, SuspensionReason::Failed).unwrap();

        let queue = clear_queued_prompts(&dir).unwrap();

        assert_eq!(queue.items.len(), 1);
        assert_eq!(queue.items[0].id, dispatching.id);
        assert_eq!(queue.items[0].state, QueuedPromptState::Dispatching);
        assert!(!queue.auto_dispatch_suspended);
        assert_eq!(queue.suspension_reason, None);
        assert_eq!(
            delete_queued_prompt(&dir, &queued.id, QueuedPromptDeleteIntent::User),
            Err(PromptQueueError::NotFound)
        );
    }

    #[test]
    fn clearing_an_empty_unsuspended_queue_is_a_no_op_without_storage() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);

        let queue = clear_queued_prompts(&dir).unwrap();

        assert!(queue.items.is_empty());
        assert!(!queue_path(&dir).exists());
    }

    #[test]
    fn resuming_auto_dispatch_does_not_create_queue_storage() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);

        resume_auto_dispatch(&dir).unwrap();
        assert!(!queue_path(&dir).exists());

        enqueue_prompt(&dir, "queued".to_string(), Vec::new()).unwrap();
        resume_auto_dispatch(&dir).unwrap();
        assert!(queue_path(&dir).exists());
    }

    #[test]
    fn resuming_auto_dispatch_clears_a_durable_suspension() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        enqueue_prompt(&dir, "queued".to_string(), Vec::new()).unwrap();
        suspend_auto_dispatch(&dir, SuspensionReason::Stopped).unwrap();
        assert!(load_prompt_queue(&dir).unwrap().auto_dispatch_suspended);

        resume_auto_dispatch(&dir).unwrap();

        let queue = load_prompt_queue(&dir).unwrap();
        assert!(!queue.auto_dispatch_suspended);
        assert_eq!(queue.suspension_reason, None);
    }

    #[test]
    fn resume_keeps_both_gates_closed_until_receipts_are_verifiable() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        let item = enqueue_prompt(&dir, "retry".to_owned(), vec![]).unwrap();
        write_json(
            &dir.join("acp.snapshot.json"),
            &serde_json::json!({
                "turnId": item.prompt_id,
                "latestTurnStatus": "failed",
                "liveTurnActivity": "idle"
            }),
        )
        .unwrap();
        suspend_auto_dispatch(&dir, SuspensionReason::Failed).unwrap();
        let paused = read_prompt_queue_snapshot(&dir).unwrap();
        let index = dir.join("acp.timeline.index.json");
        std::fs::write(&index, b"{").unwrap();
        let error = resume_auto_dispatch(&dir).unwrap_err();
        assert_eq!(
            error.downcast_ref::<MaintenanceError>(),
            Some(&MaintenanceError::InvalidEvidence)
        );
        assert_eq!(read_prompt_queue_snapshot(&dir).unwrap(), paused);
        assert!(auto_dispatch_is_suspended(&dir));

        std::fs::remove_file(index).unwrap();
        resume_auto_dispatch(&dir).unwrap();
        let resumed = read_prompt_queue_snapshot(&dir).unwrap();
        assert_eq!(resumed.revision, paused.revision + 1);
        assert!(!resumed.auto_dispatch_suspended);
        assert!(!auto_dispatch_is_suspended(&dir));
        assert_eq!(resumed.items[0].id, item.id);
        assert_ne!(resumed.items[0].prompt_id, item.prompt_id);
        assert!(
            resumed.items[0]
                .prompt_id
                .starts_with(QUEUED_PROMPT_ID_PREFIX)
        );
        resume_auto_dispatch(&dir).unwrap();
        assert_eq!(read_prompt_queue_snapshot(&dir).unwrap(), resumed);
    }

    fn terminal_queue_with_receipt(dir: &Utf8Path, accepted: bool) -> (QueuedPrompt, QueuedPrompt) {
        let item = enqueue_prompt(dir, "first".to_owned(), vec![]).unwrap();
        let next = enqueue_prompt(dir, "next".to_owned(), vec![]).unwrap();
        set_dispatch_mode(dir, DispatchMode::Manual).unwrap();
        // The first admission after reentry can be seeded from session metadata.
        write_json(
            &dir.join("acp.session.json"),
            &serde_json::json!({
                "turnId": item.prompt_id,
                "latestTurnStatus": "failed",
                "liveTurnActivity": "idle"
            }),
        )
        .unwrap();
        let event = user_prompt_event(
            1,
            "session-001".into(),
            item.content.clone(),
            Some(if accepted {
                item.prompt_id.clone()
            } else {
                "unrelated".into()
            }),
            false,
            vec![],
        );
        let log = dir.join("acp.timeline.jsonl");
        append_timeline_patch(&log, event.id.clone(), event.seq, &event).unwrap();
        let ids = crate::acp::timeline::read_indexed_accepted_prompt_ids(&log).unwrap();
        assert_eq!(ids.contains(&item.prompt_id), accepted);
        (item, next)
    }

    fn admit_follow_up(dir: &Utf8Path, id: &str, accepted: Option<&QueuedPrompt>) -> Result<()> {
        use crate::acp::events::{
            self, AcpLatestTurnStatus, AcpPromptSubmission, AcpTurnExecutionClaim,
        };
        let path = dir.join("acp.snapshot.json");
        let submission = AcpPromptSubmission {
            turn_id: id.to_owned(),
            operation_id: format!("op-{id}"),
            adapter_id: "fixture".into(),
            adapter_display_name: "Fixture".into(),
            cwd: dir.to_string(),
            input: accepted
                .map(QueuedPrompt::to_conversation_prompt_input)
                .unwrap_or_else(|| "follow up".to_owned().into()),
            attachment_paths: vec![],
            admitted_at: events::current_timestamp(),
        };
        let AcpTurnExecutionClaim::Claimed(owner) =
            events::admit_session_turn_for_execution(&path, &submission)?
        else {
            panic!("missing execution for {id}");
        };
        if let Some(item) = accepted {
            let event = user_prompt_event(
                1,
                "session".into(),
                item.content.clone(),
                Some(id.to_owned()),
                false,
                vec![],
            );
            append_timeline_patch(
                &dir.join("acp.timeline.jsonl"),
                event.id.clone(),
                event.seq,
                &event,
            )?;
            complete_accepted_prompt(dir, id)?;
        }
        events::persist_session_turn_terminal_owned(
            &path,
            id,
            Some(&owner.operation_id),
            owner.revision,
            if accepted.is_some() {
                AcpLatestTurnStatus::Failed
            } else {
                AcpLatestTurnStatus::Completed
            },
            "end_turn",
            &events::current_timestamp(),
        )?
        .unwrap();
        Ok(())
    }

    #[test]
    fn frozen_scheduled_admission_cannot_hide_a_terminal_queue_receipt() {
        for (accepted, composer) in [(true, false), (false, false), (true, true)] {
            let temp = tempfile::tempdir().unwrap();
            let dir = attempt_dir(&temp);
            let (first, next) = terminal_queue_with_receipt(&dir, accepted);
            let log = dir.join("acp.timeline.jsonl");
            let journal = std::fs::read(&log).unwrap();
            if composer {
                mark_user_priority(&dir).unwrap();
            }
            admit_follow_up(&dir, "intervening", None).unwrap();
            assert_eq!(
                load_prompt_queue(&dir).unwrap().dispatch_mode,
                DispatchMode::Manual
            );
            let resumed = set_dispatch_mode(&dir, DispatchMode::Auto).unwrap();
            let AutoClaimResult::Claimed(claim) =
                claim_next_for_auto_dispatch(&dir, resumed.revision).unwrap()
            else {
                panic!("missing pending message");
            };
            claim.settle(&dir).unwrap();
            assert_eq!(std::fs::read(&log).unwrap(), journal);
            if accepted {
                assert_eq!(claim.id, next.id, "accepted item was reclaimed");
                assert_eq!(read_prompt_queue_snapshot(&dir).unwrap().items, [next]);
            } else {
                assert_eq!(claim.id, first.id);
                assert_ne!(claim.prompt_id, first.prompt_id);
            }
        }
    }

    #[test]
    fn frozen_scheduled_admission_verifies_unclaimed_turn_before_replacing_snapshot() {
        for claimed in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let dir = attempt_dir(&temp);
            let first = enqueue_prompt(&dir, "A".to_owned(), vec![]).unwrap();
            let next = enqueue_prompt(&dir, "C".to_owned(), vec![]).unwrap();
            set_dispatch_mode(&dir, DispatchMode::Manual).unwrap();
            let _claim = claimed.then(|| claim_queued_prompt(&dir, &first.id).unwrap());
            mark_user_priority(&dir).unwrap();
            admit_follow_up(&dir, &first.prompt_id, Some(&first)).unwrap();
            assert!(!settle_dispatching_prompt(&dir, &first.prompt_id).unwrap());
            assert_eq!(
                read_prompt_queue_snapshot(&dir).unwrap().items.len(),
                if claimed { 1 } else { 2 }
            );
            if !claimed {
                let snapshot = dir.join("acp.snapshot.json");
                let log = dir.join("acp.timeline.jsonl");
                let previous = std::fs::read(&snapshot).unwrap();
                let queue = std::fs::read(queue_path(&dir)).unwrap();
                let evidence = std::fs::read(&log).unwrap();
                std::fs::write(&log, []).unwrap();
                assert!(admit_follow_up(&dir, "B", None).is_err());
                assert_eq!(std::fs::read(&snapshot).unwrap(), previous);
                assert_eq!(std::fs::read(queue_path(&dir)).unwrap(), queue);
                std::fs::write(&log, &evidence).unwrap();
            }
            admit_follow_up(&dir, "B", None).unwrap();
            let queue = set_dispatch_mode(&dir, DispatchMode::Auto).unwrap();
            let AutoClaimResult::Claimed(claim) =
                claim_next_for_auto_dispatch(&dir, queue.revision).unwrap()
            else {
                panic!("pending C should be claimable")
            };
            assert_eq!(claim.id, next.id);
            assert!(claim.settle(&dir).unwrap());
            assert_eq!(read_prompt_queue_snapshot(&dir).unwrap().items, [next]);
            assert!(!has_dispatch_in_progress(&dir).unwrap());
        }
    }

    #[test]
    fn frozen_scheduled_admission_and_manual_claim_share_the_terminal_receipt() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        let (first, next) = terminal_queue_with_receipt(&dir, true);
        let (_, reserved) = read_queued_prompt(&dir, &first.id).unwrap();
        let blocked = admit_follow_up(&dir, "B", None).unwrap_err();
        assert!(matches!(
            blocked.downcast_ref::<MaintenanceError>(),
            Some(MaintenanceError::RecheckRequired)
        ));
        assert!(!dir.join("acp.snapshot.json").exists());
        assert_eq!(
            read_prompt_queue_snapshot(&dir).unwrap().items,
            reserved.items
        );
        release_queued_prompt_edit(&dir, &first.id, reserved.revision).unwrap();

        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|threads| {
            let admission = threads.spawn(|| {
                barrier.wait();
                admit_follow_up(&dir, "B", None)
            });
            barrier.wait();
            assert!(matches!(
                claim_queued_prompt(&dir, &first.id),
                Err(PromptQueueError::NotFound)
            ));
            admission.join().unwrap().unwrap();
        });
        let queue = read_prompt_queue_snapshot(&dir).unwrap();
        assert_eq!(queue.items, [next]);
        assert_eq!(queue.dispatch_mode, DispatchMode::Manual);
        assert!(!has_dispatch_in_progress(&dir).unwrap());
    }

    #[test]
    fn switching_to_auto_skips_a_terminal_item_with_a_durable_receipt() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        let (_, next) = terminal_queue_with_receipt(&dir, true);

        let resumed = set_dispatch_mode(&dir, DispatchMode::Auto).unwrap();
        assert_eq!(resumed.items, [next.clone()]);
        let AutoClaimResult::Claimed(claim) =
            claim_next_for_auto_dispatch(&dir, resumed.revision).unwrap()
        else {
            panic!("the next queued item should still be dispatched");
        };
        assert_eq!(claim.id, next.id);
        claim.settle(&dir).unwrap();
    }

    #[test]
    fn queue_recovery_uses_journal_receipts_even_when_index_omits_them() {
        for ids in [
            None,
            Some(serde_json::json!([])),
            Some(serde_json::json!(["other"])),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let dir = attempt_dir(&temp);
            let (_, next) = terminal_queue_with_receipt(&dir, true);
            let path = dir.join("acp.timeline.index.json");
            let mut index: serde_json::Value = read_json(&path).unwrap();
            index
                .as_object_mut()
                .unwrap()
                .remove("acceptedPromptIds")
                .unwrap();
            if let Some(ids) = ids {
                index["acceptedPromptIds"] = ids;
            } else {
                // No positive locator either. Only the journal can prove delivery.
                index["itemLocators"] = serde_json::json!({});
            }
            write_json(&path, &index).unwrap();
            let resumed = set_dispatch_mode(&dir, DispatchMode::Auto).unwrap();
            assert_eq!(resumed.items, [next.clone()]);
            let AutoClaimResult::Claimed(claim) =
                claim_next_for_auto_dispatch(&dir, resumed.revision).unwrap()
            else {
                panic!("missing successor");
            };
            assert_eq!(claim.id, next.id);
            claim.settle(&dir).unwrap();
        }
    }

    #[test]
    fn queue_recovery_ignores_a_fabricated_index_receipt() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        let (first, next) = terminal_queue_with_receipt(&dir, false);
        let path = dir.join("acp.timeline.index.json");
        let mut index: serde_json::Value = read_json(&path).unwrap();
        index["acceptedPromptIds"] = serde_json::json!([first.prompt_id]);
        // Even agreement between the two projections cannot replace the actual event.
        for locator in index["itemLocators"].as_object_mut().unwrap().values_mut() {
            locator["promptId"] = serde_json::json!(first.prompt_id);
        }
        write_json(&path, &index).unwrap();
        let resumed = set_dispatch_mode(&dir, DispatchMode::Auto).unwrap();
        assert_eq!(resumed.items.len(), 2);
        assert_eq!(resumed.items[0].id, first.id);
        assert_ne!(resumed.items[0].prompt_id, first.prompt_id);
        assert_eq!(resumed.items[1], next);
    }

    #[test]
    fn queue_recovery_cannot_infer_non_delivery_from_an_interrupted_record() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        let _ = terminal_queue_with_receipt(&dir, false);
        let before = std::fs::read(queue_path(&dir)).unwrap();
        let log = dir.join("acp.timeline.jsonl");
        let mut bytes = std::fs::read(&log).unwrap();
        bytes.extend_from_slice(br#"{"type":"timelinePatch","item":"#);
        std::fs::write(&log, &bytes).unwrap();
        assert!(set_dispatch_mode(&dir, DispatchMode::Auto).is_err());
        assert_eq!(std::fs::read(queue_path(&dir)).unwrap(), before);
        assert_eq!(std::fs::read(&log).unwrap(), bytes);
    }

    #[test]
    fn queue_recovery_keeps_the_longer_checkpoint_across_history_reads() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        let _ = terminal_queue_with_receipt(&dir, true);
        let log = dir.join("acp.timeline.jsonl");
        let index = log.with_extension("index.json");
        let checkpoint = std::fs::read(&index).unwrap();
        let before = std::fs::read(queue_path(&dir)).unwrap();
        std::fs::write(&log, b"").unwrap();
        let page =
            crate::acp::timeline::read_indexed_timeline_page(&log, None, None, None, 10).unwrap();
        assert!(page.events.is_empty());
        assert!(set_dispatch_mode(&dir, DispatchMode::Auto).is_err());
        assert_eq!(std::fs::read(queue_path(&dir)).unwrap(), before);
        assert_eq!(std::fs::read(index).unwrap(), checkpoint);
    }

    #[test]
    fn failed_turn_suspension_requires_a_stable_queue_and_no_newer_turn() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        enqueue_prompt(&dir, "queued".to_string(), Vec::new()).unwrap();
        let revision = current_revision(&dir).unwrap();

        assert!(suspend_after_failed_turn(&dir, revision, false).unwrap());
        let queue = load_prompt_queue(&dir).unwrap();
        assert!(queue.auto_dispatch_suspended);
        assert_eq!(queue.suspension_reason, Some(SuspensionReason::Failed));

        // A newer turn in flight fences the write entirely.
        enqueue_prompt(&dir, "another".to_string(), Vec::new()).unwrap();
        let next_revision = current_revision(&dir).unwrap();
        assert!(!suspend_after_failed_turn(&dir, next_revision, true).unwrap());
    }

    #[test]
    fn late_failed_turn_cannot_rewrite_over_a_concurrent_claim() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        let item = enqueue_prompt(&dir, "sent now".to_string(), Vec::new()).unwrap();
        let drained_revision = current_revision(&dir).unwrap();

        // Send-now claims the item, bumping the revision the drain observed.
        claim_queued_prompt(&dir, &item.id).unwrap();

        assert!(!suspend_after_failed_turn(&dir, drained_revision, false).unwrap());
        let queue = load_prompt_queue(&dir).unwrap();
        assert!(!queue.auto_dispatch_suspended);
        assert_eq!(queue.suspension_reason, None);
    }

    #[test]
    fn failed_turn_suspension_skips_manual_mode_and_empty_or_suspended_queues() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        let manual = enqueue_prompt(&dir, "manual".to_string(), Vec::new()).unwrap();
        set_dispatch_mode(&dir, DispatchMode::Manual).unwrap();
        let manual_revision = current_revision(&dir).unwrap();
        assert!(!suspend_after_failed_turn(&dir, manual_revision, false).unwrap());
        assert!(!load_prompt_queue(&dir).unwrap().auto_dispatch_suspended);
        let _ = manual;

        set_dispatch_mode(&dir, DispatchMode::Auto).unwrap();
        clear_queued_prompts(&dir).unwrap();
        let empty_revision = current_revision(&dir).unwrap();
        assert!(!suspend_after_failed_turn(&dir, empty_revision, false).unwrap());
    }

    #[test]
    fn legacy_suspension_without_a_reason_is_inferred_as_stopped() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        enqueue_prompt(&dir, "legacy".to_string(), Vec::new()).unwrap();
        let mut legacy = load_prompt_queue(&dir).unwrap();
        legacy.auto_dispatch_suspended = true;
        write_json(&queue_path(&dir), &legacy).unwrap();

        let queue = load_prompt_queue(&dir).unwrap();

        assert_eq!(queue.suspension_reason, Some(SuspensionReason::Stopped));
    }

    #[test]
    fn switching_to_auto_after_a_stop_reopens_automatic_claims() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        enqueue_prompt(&dir, "after stop".to_string(), Vec::new()).unwrap();
        suspend_auto_dispatch(&dir, SuspensionReason::Stopped).unwrap();

        set_dispatch_mode(&dir, DispatchMode::Auto).unwrap();

        assert!(matches!(
            claim_next_for_auto_dispatch(&dir, current_revision(&dir).unwrap()).unwrap(),
            AutoClaimResult::Claimed(_)
        ));
    }

    #[test]
    fn clearing_after_a_stop_lets_later_enqueues_auto_dispatch() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        enqueue_prompt(&dir, "discarded".to_string(), Vec::new()).unwrap();
        suspend_auto_dispatch(&dir, SuspensionReason::Stopped).unwrap();

        clear_queued_prompts(&dir).unwrap();
        enqueue_prompt(&dir, "fresh".to_string(), Vec::new()).unwrap();

        assert!(matches!(
            claim_next_for_auto_dispatch(&dir, current_revision(&dir).unwrap()).unwrap(),
            AutoClaimResult::Claimed(_)
        ));
    }

    #[test]
    fn rejected_failed_turn_suspension_leaves_automatic_claims_open() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        let sent_now = enqueue_prompt(&dir, "sent now".to_string(), Vec::new()).unwrap();
        enqueue_prompt(&dir, "next".to_string(), Vec::new()).unwrap();
        let drained_revision = current_revision(&dir).unwrap();
        claim_queued_prompt(&dir, &sent_now.id).unwrap();

        assert!(!suspend_after_failed_turn(&dir, drained_revision, false).unwrap());

        assert!(matches!(
            claim_next_for_auto_dispatch(&dir, current_revision(&dir).unwrap()).unwrap(),
            AutoClaimResult::Claimed(item) if item.content == "next"
        ));
    }

    #[test]
    fn stopping_in_manual_mode_records_no_auto_dispatch_pause() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        enqueue_prompt(&dir, "held".to_string(), Vec::new()).unwrap();
        set_dispatch_mode(&dir, DispatchMode::Manual).unwrap();

        suspend_auto_dispatch(&dir, SuspensionReason::Stopped).unwrap();

        let queue = load_prompt_queue(&dir).unwrap();
        assert_eq!(queue.dispatch_mode, DispatchMode::Manual);
        assert!(!queue.auto_dispatch_suspended);
        assert_eq!(queue.suspension_reason, None);
        set_dispatch_mode(&dir, DispatchMode::Auto).unwrap();
        assert!(matches!(
            claim_next_for_auto_dispatch(&dir, current_revision(&dir).unwrap()).unwrap(),
            AutoClaimResult::Claimed(_)
        ));
    }

    #[test]
    fn resuming_auto_dispatch_lifts_the_pause_without_changing_the_mode() {
        let temp = tempfile::tempdir().unwrap();
        let dir = attempt_dir(&temp);
        enqueue_prompt(&dir, "paused".to_string(), Vec::new()).unwrap();
        suspend_auto_dispatch(&dir, SuspensionReason::Failed).unwrap();

        resume_auto_dispatch(&dir).unwrap();

        let queue = load_prompt_queue(&dir).unwrap();
        assert_eq!(queue.dispatch_mode, DispatchMode::Auto);
        assert!(!queue.auto_dispatch_suspended);
        assert!(matches!(
            claim_next_for_auto_dispatch(&dir, queue.revision).unwrap(),
            AutoClaimResult::Claimed(_)
        ));
    }
}
