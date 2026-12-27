//! Attempt-scoped write admission for the canonical Timeline and best-effort Raw log.
//! Take the attempt lease before a storage lock. A resident store is not a writer.
use super::*;
use crate::acp::branches::{ROOT_BRANCH_ID, validate_conversation_branch_id};
use crate::acp::events::AcpRawFrame;
use crate::acp::ownership::{AttemptLease, is_busy};
use anyhow::Context;
use std::sync::atomic::AtomicBool;

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fault {
    NoSpace,
    BackupWrite,
    BackupSync,
    CandidateSync,
    PendingWrite,
    BeforeLogReplace,
    AfterLogReplace,
    AfterIndexReplace,
    BeforeComplete,
    AfterReceipt,
    AfterDecisionDigest,
}

#[cfg(test)]
thread_local! {
    static INJECTED: std::cell::Cell<Option<(Fault,Option<i32>)>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(crate) fn inject_failure(fault: Fault) {
    INJECTED.set(Some((fault, None)));
}

#[cfg(test)]
pub(crate) fn inject_crash(fault: Fault, exit: i32) {
    INJECTED.set(Some((fault, Some(exit))));
}

macro_rules! fault {
    ($point:ident) => {
        #[cfg(test)]
        if let Some((Fault::$point, exit)) = INJECTED.get() {
            INJECTED.set(None);
            if let Some(status) = exit {
                std::process::exit(status);
            }
            return Err(match Fault::$point {
                Fault::NoSpace => MaintenanceError::InsufficientSpace,
                Fault::BackupWrite | Fault::BackupSync => MaintenanceError::BackupFailed,
                _ => MaintenanceError::PublishFailed,
            }
            .into());
        }
    };
}

mod files;
mod publication;
mod scan;
use files::{Content, Source};
#[cfg(test)]
pub(super) use publication::resume_with_evidence;
use publication::{MaintenanceRecord, Phase};
pub use publication::{repair, resume};

/// Opens a locally derived evidence file, rejecting links and non-regular files.
pub fn open_evidence(dir: &Utf8Path, path: &Utf8Path) -> Result<Option<File>> {
    if !files::directories(
        dir,
        path.parent().ok_or(MaintenanceError::InvalidScope)?,
        false,
    )? {
        return Ok(None);
    }
    Ok(files::optional(path)?.map(|(file, _)| file))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LogKind {
    Timeline,
    Raw,
}

/// Constructed by the trusted session resolver, never from an IPC file path.
pub struct LogTarget<'a> {
    pub lease: &'a AttemptLease,
    pub branch_id: &'a str,
    pub scope_digest: &'a str,
    pub kind: LogKind,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepairEvidence {
    pub revision: u64,
    pub digest: String,
    pub side_effect_seq: u64,
    pub history_only: bool,
    pub facts: crate::acp::evidence::RepairFacts,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Inspection {
    pub kind: LogKind,
    pub retained_records: u64,
    pub damage_offset: u64,
    pub damage_bytes: u64,
    pub last_trusted_at: Option<String>,
    pub latest_seq: u64,
    pub can_repair: bool,
    pub history_only: bool,
    pub token: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum RepairState {
    NoPending,
    Repaired,
    AlreadyCompleted,
    Unpublished,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RepairResult {
    pub state: RepairState,
    pub history_only: bool,
    pub generation: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{}", self.code())]
pub enum MaintenanceError {
    InvalidScope,
    InvalidEvidence,
    UnsupportedDamage,
    IndexConflict,
    RecheckRequired,
    MaintenancePending,
    HistoryOnly,
    BackupFailed,
    InsufficientSpace,
    PublishFailed,
    IoFailed,
    Cancelled,
}

impl MaintenanceError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidScope => "acp.log-invalid-scope",
            Self::InvalidEvidence => "acp.log-invalid-evidence",
            Self::UnsupportedDamage => "acp.log-unsupported-damage",
            Self::IndexConflict => "acp.log-index-conflict",
            Self::RecheckRequired => "acp.log-recheck-required",
            Self::MaintenancePending => "acp.log-maintenance-pending",
            Self::HistoryOnly => "acp.log-history-only",
            Self::BackupFailed => "acp.log-backup-failed",
            Self::InsufficientSpace => "acp.log-insufficient-space",
            Self::PublishFailed => "acp.log-publish-failed",
            Self::IoFailed => "acp.log-io-failed",
            Self::Cancelled => "acp.log-cancelled",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MaintenanceStatus {
    pub pending: bool,
    pub history_only: bool,
    pub repaired: bool,
}

impl LogKind {
    pub(super) fn record_path(self, attempt_dir: &Utf8Path) -> Utf8PathBuf {
        attempt_dir.join(match self {
            Self::Timeline => "acp.timeline.maintenance.json",
            Self::Raw => "acp.raw.maintenance.json",
        })
    }
}

// A single in-flight transaction per kind protects the entire attempt.
// Branch receipts remain addressable after another branch is repaired.
pub fn pending_target(attempt_dir: &Utf8Path, kind: LogKind) -> Result<Option<(String, String)>> {
    Ok(publication::record(attempt_dir, kind)?
        .filter(|r| r.phase == Phase::Pending)
        .map(|r| (r.branch_id, r.scope_digest)))
}

pub fn status(attempt_dir: &Utf8Path, branch_id: &str, kind: LogKind) -> Result<MaintenanceStatus> {
    validate_conversation_branch_id(branch_id).map_err(|_| MaintenanceError::InvalidScope)?;
    let state = match publication::record(attempt_dir, kind) {
        Ok(Some(state)) => state,
        Ok(None) => return Ok(MaintenanceStatus::default()),
        Err(error)
            if error.downcast_ref::<MaintenanceError>() == Some(&MaintenanceError::HistoryOnly) =>
        {
            return Ok(MaintenanceStatus {
                history_only: true,
                ..Default::default()
            });
        }
        Err(error) => return Err(error),
    };
    let repaired = if state.branch_id == branch_id && state.phase == Phase::Completed {
        true
    } else {
        publication::receipt(attempt_dir, kind, branch_id)?.is_some()
    };
    Ok(MaintenanceStatus {
        pending: state.phase == Phase::Pending,
        history_only: state.history_only,
        repaired,
    })
}

fn admitted(root: &Utf8Path, kind: LogKind) -> Result<Option<MaintenanceRecord>> {
    let state = publication::record(root, kind)?;
    if let Some(current) = &state {
        ensure!(
            current.phase != Phase::Pending,
            MaintenanceError::MaintenancePending
        );
        ensure!(!current.history_only, MaintenanceError::HistoryOnly);
    }
    Ok(state)
}

pub fn check_write(attempt_dir: &Utf8Path, kind: LogKind) -> Result<()> {
    admitted(attempt_dir, kind).map(drop)
}

fn admitted_under_lease(lease: &AttemptLease, kind: LogKind) -> Result<Option<MaintenanceRecord>> {
    ensure!(!lease.is_maintenance(), MaintenanceError::InvalidScope);
    admitted(lease.attempt_dir(), kind).inspect_err(|error| {
        if error.downcast_ref::<MaintenanceError>() == Some(&MaintenanceError::MaintenancePending) {
            lease.mark_pending(kind);
        }
    })
}

pub fn check_write_under_lease(lease: &AttemptLease, kind: LogKind) -> Result<()> {
    admitted_under_lease(lease, kind).map(drop)
}

fn timeline_branch(path: &Utf8Path) -> Result<&str> {
    if path.file_name() == Some("timeline.jsonl")
        && path
            .parent()
            .and_then(|p| p.parent())
            .and_then(Utf8Path::file_name)
            == Some("agents")
    {
        path.parent()
            .and_then(Utf8Path::file_name)
            .ok_or_else(|| MaintenanceError::InvalidScope.into())
    } else {
        Ok(ROOT_BRANCH_ID)
    }
}

#[derive(Default, Clone, Copy)]
pub(super) struct PublishedFloor {
    pub generation: u64,
    pub seq: u64,
}

pub(super) fn published_floor(path: &Utf8Path) -> Result<PublishedFloor> {
    let root = timeline_attempt_dir(path);
    let branch = timeline_branch(path)?;
    // The low-level journal also supports local item scopes that are not
    // conversation branches. Such scopes cannot own a maintenance receipt.
    // Always consult a real branch's receipt, even if its operation is gone.
    if validate_conversation_branch_id(branch).is_err()
        && publication::record(&root, LogKind::Timeline)?.is_none()
    {
        return Ok(PublishedFloor::default());
    }
    publication::published_floor(&root, branch)
}

pub(super) fn begin_store_write(path: &Utf8Path, generation: u64) -> Result<(AttemptLease, bool)> {
    let lease = AttemptLease::try_write(&timeline_attempt_dir(path))?;
    let Some(state) = admitted_under_lease(&lease, LogKind::Timeline)? else {
        return Ok((lease, false));
    };
    let branch = timeline_branch(path)?;
    let last = if state.phase == Phase::Completed && state.branch_id == branch {
        state.generation
    } else {
        publication::receipt(lease.attempt_dir(), LogKind::Timeline, branch)?
            .and_then(|r| r.generation)
    };
    Ok((lease, last.is_some_and(|new| generation < new)))
}

impl LogTarget<'_> {
    fn root(&self) -> &Utf8Path {
        self.lease.attempt_dir()
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            self.lease.is_maintenance() && files::valid_digest(self.scope_digest),
            MaintenanceError::InvalidScope
        );
        validate_conversation_branch_id(self.branch_id).context(MaintenanceError::InvalidScope)?;
        ensure!(
            self.kind == LogKind::Timeline || self.branch_id == ROOT_BRANCH_ID,
            MaintenanceError::InvalidScope
        );
        crate::acp::branches::ensure_timeline_storage_current(self.root())
            .context(MaintenanceError::InvalidScope)
    }
}

#[derive(Serialize)]
struct Dependency {
    branch: String,
    source: Source,
    checkpoint: Option<Source>,
}

// The client merges every stored branch, including branches with no file
// mutations. Use exactly that set here and only during explicit maintenance.
fn other_branches(root: &Utf8Path, selected: &str) -> Result<Vec<String>> {
    files::directories(root, &root.join("agents"), false)?;
    let branches = crate::acp::branches::existing_branch_timeline_paths(root)?;
    ensure!(
        branches.iter().any(|(id, _)| id == selected),
        MaintenanceError::InvalidScope
    );
    Ok(branches
        .into_iter()
        .map(|(id, _)| id)
        .filter(|id| id != selected)
        .collect())
}

fn dependency_digest(dependencies: &[Dependency]) -> Result<String> {
    Ok(files::digest(&serde_json::to_vec(dependencies)?))
}

fn verify_branches(root: &Utf8Path, kind: LogKind, selected: &str, expected: &str) -> Result<()> {
    if kind == LogKind::Raw {
        return Ok(());
    }
    let mut current = Vec::new();
    for branch in other_branches(root, selected)? {
        let path = scan::log_path(root, kind, &branch)?;
        let source = files::fingerprint(&path)?.ok_or(MaintenanceError::InvalidEvidence)?;
        let checkpoint = files::fingerprint(&timeline_index_path(&path))?;
        current.push(Dependency {
            branch,
            source,
            checkpoint,
        });
    }
    ensure!(
        dependency_digest(&current)? == expected,
        MaintenanceError::RecheckRequired
    );
    Ok(())
}

struct Checked {
    view: Inspection,
    higher_branch: Option<(String, u64)>,
    scan: scan::Scan,
    evidence: RepairEvidence,
    dependencies: Vec<Dependency>,
    previous_history_only: bool,
    generation: Option<u64>,
}

fn checked(
    target: &LogTarget<'_>,
    evidence: &impl Fn(&AtomicBool) -> Result<RepairEvidence>,
    cancelled: &AtomicBool,
) -> Result<Checked> {
    scan::check_cancel(cancelled)?;
    target.validate()?;
    let prior = publication::record(target.root(), target.kind)?;
    ensure!(
        !prior.as_ref().is_some_and(|r| r.phase == Phase::Pending),
        MaintenanceError::MaintenancePending
    );
    let previous_history_only = prior.as_ref().is_some_and(|r| r.history_only);
    let evidence = evidence(cancelled)?;
    let mut facts = evidence.facts.clone();
    let path = scan::log_path(target.root(), target.kind, target.branch_id)?;
    let scan = scan::scan(&path, target.kind, target.branch_id, &mut facts, cancelled)?;
    let mut dependencies = Vec::new();
    let mut history_only = previous_history_only;
    let mut generation = None;
    let mut higher_branch = None;
    if target.kind == LogKind::Timeline {
        // Execution resumes from the maximum of all restored branches. A
        // completed root operation can legitimately follow the last child
        // event. Each fact still has to match its own prompt, branch and tool.
        let mut execution_seq = scan.seq();
        let branches = other_branches(target.root(), target.branch_id)?;
        if let Some(op) = &prior {
            for id in publication::witnessed_branches(target.root(), op)? {
                ensure!(
                    id == target.branch_id || branches.binary_search(&id).is_ok(),
                    MaintenanceError::IndexConflict
                );
            }
        }
        ensure!(
            facts
                .branches()
                .iter()
                .all(|id| id == target.branch_id || branches.binary_search(id).is_ok()),
            MaintenanceError::InvalidEvidence
        );
        for branch in branches {
            let related_path = scan::log_path(target.root(), target.kind, &branch)?;
            let related = scan::scan(&related_path, target.kind, &branch, &mut facts, cancelled)?;
            ensure!(
                related.source.bytes == related.prefix,
                MaintenanceError::IndexConflict
            );
            if related.seq() > execution_seq {
                execution_seq = related.seq();
                higher_branch = Some((branch.clone(), execution_seq));
            }
            history_only |= related.unresolved;
            dependencies.push(Dependency {
                branch,
                source: related.source,
                checkpoint: related.checkpoint,
            });
        }
        history_only |= evidence.history_only
            || facts.unresolved()
            || scan.unresolved
            || evidence.side_effect_seq > execution_seq
            || execution_seq == u64::MAX;
        // The sidecar is the generation authority. Never silently reset a
        // missing one to V1 after a previous compaction.
        if let Some(index) = &scan.projection
            && scan.checkpoint.is_some()
        {
            generation = Some(
                index
                    .generation
                    .checked_add(1)
                    .ok_or(MaintenanceError::IndexConflict)?,
            );
        }
    }
    let damage_bytes = scan.source.bytes.len - scan.prefix.len;
    let can_repair = damage_bytes > 0 && (target.kind == LogKind::Raw || generation.is_some());
    scan::check_cancel(cancelled)?;
    let token = if can_repair {
        // A process-local key prevents callers from manufacturing confirmation
        // tokens. Restart invalidates an unconfirmed dialog, never a receipt.
        static KEY: std::sync::LazyLock<[u8; 32]> =
            std::sync::LazyLock::new(|| *blake3::hash(uuid::Uuid::new_v4().as_bytes()).as_bytes());
        let binding = serde_json::to_vec(&(
            (
                target.scope_digest,
                target.root(),
                target.kind,
                target.branch_id,
            ),
            (
                &scan.source,
                &scan.checkpoint,
                &scan.prefix,
                generation,
                scan.seq(),
            ),
            (
                evidence.revision,
                &evidence.digest,
                evidence.side_effect_seq,
                evidence.history_only,
            ),
            (
                &dependencies,
                history_only,
                prior.as_ref().map(|r| &r.token),
            ),
        ))?;
        Some(blake3::keyed_hash(&KEY, &binding).to_hex().to_string())
    } else {
        None
    };
    let view = Inspection {
        kind: target.kind,
        retained_records: scan.records,
        damage_offset: scan.prefix.len,
        damage_bytes,
        last_trusted_at: scan.timestamp.clone(),
        latest_seq: scan.seq(),
        can_repair,
        history_only,
        token,
    };
    Ok(Checked {
        view,
        higher_branch,
        scan,
        evidence,
        dependencies,
        previous_history_only,
        generation,
    })
}

pub fn inspect(
    target: &LogTarget<'_>,
    evidence: impl Fn(&AtomicBool) -> Result<RepairEvidence>,
    cancelled: &AtomicBool,
) -> Result<Inspection> {
    checked(target, &evidence, cancelled).map(|result| result.view)
}

pub(crate) fn begin_write(path: &Utf8Path, kind: LogKind) -> Result<AttemptLease> {
    let lease = AttemptLease::try_write(&timeline_attempt_dir(path))?;
    check_write_under_lease(&lease, kind)?;
    Ok(lease)
}

pub(in crate::acp) fn begin_timeline_write(path: &Utf8Path) -> Result<AttemptLease> {
    begin_write(path, LogKind::Timeline)
}

/// An in-use, read-only or partially published journal may still supply a
/// transient history view. It must never publish a locator or checkpoint.
pub(super) fn with_read_access<T>(
    path: &Utf8Path,
    read: impl FnOnce(JournalRead) -> Result<T>,
) -> Result<T> {
    let lease = if !timeline_attempt_dir(path).try_exists()? {
        None
    } else {
        // Read-only access never requests deferred recovery.
        match AttemptLease::try_write(&timeline_attempt_dir(path)).and_then(|lease| {
            check_write(lease.attempt_dir(), LogKind::Timeline)?;
            Ok(lease)
        }) {
            Ok(lease) => Some(lease),
            Err(err)
                if is_busy(&err)
                    || matches!(
                        err.downcast_ref::<MaintenanceError>(),
                        Some(MaintenanceError::HistoryOnly | MaintenanceError::MaintenancePending)
                    ) =>
            {
                None
            }
            Err(err) => return Err(err),
        }
    };
    if lease.is_some() {
        return read(JournalRead::RequireComplete);
    }
    let index = timeline_index_path(path);
    let signatures = || {
        (
            timeline_file_signature(path),
            timeline_file_signature(&index),
        )
    };
    let before = signatures();
    let result = read(JournalRead::Inspect)?;
    ensure!(before == signatures(), MaintenanceError::RecheckRequired);
    Ok(result)
}

/// Called under the single-file lock at execution admission. Do not publish a
/// recovered checkpoint from an ownership check.
fn verify_timeline_unlocked(path: &Utf8Path) -> Result<()> {
    if journal_len(path)? != 0 || published_floor(path)?.seq != 0 {
        read_current_index_unlocked(path, Default::default(), JournalRead::Inspect)?;
    }
    Ok(())
}

pub(crate) fn verify_execution(lease: &AttemptLease) -> Result<()> {
    let state = admitted_under_lease(lease, LogKind::Timeline)?;
    verify_execution_branches(lease, state, verify_timeline_unlocked)
}

pub(in crate::acp) fn verified_dispatch_receipts<'a>(
    lease: &AttemptLease,
    ids: impl IntoIterator<Item = &'a str>,
) -> Result<HashSet<String>> {
    let dir = lease.attempt_dir();
    let state = if lease.is_maintenance() {
        admitted(dir, LogKind::Timeline)?
    } else {
        admitted_under_lease(lease, LogKind::Timeline)?
    };
    verify_execution_branches(lease, state, |path| {
        dispatch_receipts_unlocked(dir, path, ids)
    })
}

/// The queue writer already holds the attempt lease. Use the same evidence
/// rules as exclusive reentry without obtaining another lease or publishing.
pub(in crate::acp) fn dispatch_receipts_under_writer<'a>(
    dir: &Utf8Path,
    ids: impl IntoIterator<Item = &'a str>,
) -> Result<HashSet<String>> {
    let root = crate::acp::branches::branch_timeline_path(dir, ROOT_BRANCH_ID);
    with_jsonl_file_lock(&root, || dispatch_receipts_unlocked(dir, &root, ids))
}

fn dispatch_receipts_unlocked<'a>(
    dir: &Utf8Path,
    path: &Utf8Path,
    ids: impl IntoIterator<Item = &'a str>,
) -> Result<HashSet<String>> {
    let requested: HashSet<_> = ids.into_iter().collect();
    let len = match open_evidence(dir, path)? {
        Some(file) => file.metadata()?.len(),
        None => 0,
    };
    let floor = published_floor(path)?;
    if let Some(index) = open_evidence(dir, &timeline_index_path(path))? {
        let checkpoint: TimelineMaterializedIndex = serde_json::from_reader(BufReader::new(index))
            .context(MaintenanceError::InvalidEvidence)?;
        // A missing journal is empty only if no checkpoint witnesses a lost suffix.
        ensure!(
            checkpoint.covered_offset <= len && checkpoint.observed_length <= len,
            MaintenanceError::InvalidEvidence
        );
        if len == 0 {
            ensure!(
                checkpoint.covered_revision == 0
                    && checkpoint.event_count == 0
                    && checkpoint.patch_count == 0
                    && checkpoint.runtime_projection.latest_seq == 0
                    && checkpoint.item_locators.is_empty()
                    && checkpoint.accepted_prompt_ids.is_empty(),
                MaintenanceError::InvalidEvidence
            );
        } else if checkpoint.format_version == TIMELINE_INDEX_FORMAT_VERSION
            && checkpoint.generation >= floor.generation
            && checkpoint.runtime_projection.latest_seq >= floor.seq
            && checkpoint.covered_offset == len
            && timeline_prefix_sample(path, len)?
                == (checkpoint.covered_prefix_fingerprint, Some(b'\n'))
            && locate_dispatch_receipts(path, &checkpoint, &requested)?
        {
            return Ok(requested.into_iter().map(str::to_owned).collect());
        }
    }

    // A projection cannot prove absence. Verify all requested IDs in one pass,
    // including superseded rows, without materializing a second history index.
    let mut accepted = HashSet::new();
    let (verified, highest) = journal::visit_verified_records(path, |_, event, _| {
        if let Some(id) = accepted_prompt_id(&event)
            && requested.contains(id)
        {
            accepted.insert(id.to_owned());
        }
    })?;
    ensure!(verified == len, MaintenanceError::InvalidEvidence);
    ensure!(highest >= floor.seq, MaintenanceError::HistoryOnly);
    Ok(accepted)
}

/// A locator is only a hint. Each positive match needs its own canonical row.
fn locate_dispatch_receipts(
    path: &Utf8Path,
    index: &TimelineMaterializedIndex,
    requested: &HashSet<&str>,
) -> Result<bool> {
    let mut reader = RecordReader::new(path, index.generation);
    let mut remaining = EXCHANGE_READ_BYTES;
    let mut found = HashSet::new();
    for (item, locator) in &index.item_locators {
        let Some(id) = locator.prompt_id.as_deref() else {
            continue;
        };
        if !locator.gold_band_prompt
            || locator.kind != "userTextDelta"
            || !requested.contains(id)
            || found.contains(id)
        {
            continue;
        }
        if !take_read_bytes(&mut remaining, locator.read_bytes()) {
            break;
        }
        let event = match reader.read_locator(item, locator) {
            Ok(event) => event,
            Err(error) if error.is::<locator::InvalidLocator>() => break,
            Err(error) => return Err(error),
        };
        if accepted_prompt_id(&event) != Some(id) {
            break;
        }
        found.insert(id);
        if found.len() == requested.len() {
            return Ok(true);
        }
    }
    Ok(false)
}

// A queue action or manual decision can advance a workflow without opening
// its Timeline. Recheck every repaired branch here, but keep untouched
// attempts on the lightweight path.
pub(crate) fn verify_repaired_execution(lease: &AttemptLease) -> Result<()> {
    if let Some(state) = admitted_under_lease(lease, LogKind::Timeline)? {
        verify_execution_branches(lease, Some(state), verify_timeline_unlocked)?;
    }
    Ok(())
}

fn verify_execution_branches<T>(
    lease: &AttemptLease,
    state: Option<MaintenanceRecord>,
    verify_root: impl FnOnce(&Utf8Path) -> Result<T>,
) -> Result<T> {
    let root = crate::acp::branches::branch_timeline_path(lease.attempt_dir(), ROOT_BRANCH_ID);
    let accepted = with_jsonl_file_lock(&root, || verify_root(&root))?;
    if let Some(op) = state {
        for branch in publication::witnessed_branches(lease.attempt_dir(), &op)? {
            if branch != ROOT_BRANCH_ID {
                let path = crate::acp::branches::branch_timeline_path(lease.attempt_dir(), &branch);
                ensure!(
                    files::directories(
                        lease.attempt_dir(),
                        path.parent().ok_or(MaintenanceError::InvalidScope)?,
                        false
                    )?,
                    MaintenanceError::HistoryOnly
                );
                with_jsonl_file_lock(&path, || verify_timeline_unlocked(&path))?;
            }
        }
    }
    Ok(accepted)
}

/// A whole-file rewrite must account for superseded rows and uncommitted bytes.
pub(crate) fn verify_replacement_unlocked(path: &Utf8Path) -> Result<()> {
    let verified = visit_verified_timeline_records_unlocked(path, |_, _, _| {})?;
    ensure!(
        verified == journal_len(path)?,
        MaintenanceError::UnsupportedDamage
    );
    Ok(())
}

/// Validate only the last physical frame before the generic JSONL appender can
/// repair a torn tail. A zero suffix fails in the first block, regardless of
/// size. A full Raw history scan belongs to explicit maintenance.
pub(crate) fn verify_raw_tail_unlocked(path: &Utf8Path) -> Result<u64> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(err) => return Err(err.into()),
    };
    let end = file.metadata()?.len();
    if end == 0 {
        return Ok(0);
    }
    let mut start = end;
    let mut block = [0; 4096];
    let mut terminated = false;
    while start != 0 {
        let size = start.min(block.len() as u64) as usize;
        start -= size as u64;
        file.seek(SeekFrom::Start(start))?;
        file.read_exact(&mut block[..size])?;
        if start + size as u64 == end {
            terminated = block[size - 1] == b'\n';
        }
        let last = size - usize::from(terminated && start + size as u64 == end);
        let newline = block[..last].iter().rposition(|b| *b == b'\n');
        let pos = newline.map_or(0, |i| i + 1);
        ensure!(
            !block[pos..last].contains(&0),
            MaintenanceError::UnsupportedDamage
        );
        if newline.is_some() {
            start += pos as u64;
            break;
        }
    }
    file.seek(SeekFrom::Start(start))?;
    let mut row = Vec::new();
    file.take(end - start).read_to_end(&mut row)?;
    if raw_frame(&row).is_ok() {
        return Ok(end + u64::from(!terminated));
    }
    if !terminated && journal::is_interrupted_row(&row) {
        return Ok(start);
    }
    Err(MaintenanceError::UnsupportedDamage.into())
}

pub(crate) fn raw_frame(row: &[u8]) -> Result<AcpRawFrame> {
    let frame: AcpRawFrame =
        serde_json::from_slice(row).context(MaintenanceError::UnsupportedDamage)?;
    ensure!(
        !frame.timestamp.trim().is_empty()
            && !frame.direction.trim().is_empty()
            && frame.frame.is_object(),
        MaintenanceError::UnsupportedDamage
    );
    Ok(frame)
}
