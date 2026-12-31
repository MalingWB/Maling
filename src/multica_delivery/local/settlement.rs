//! Closing a submission that stopped after a remote write or lost its answer. It is
//! never replayed: the remote is read a few times, then the task is released with a
//! summary or recorded as ended. Nothing here sends the conclusion again.

use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    CreatedFact, CreatedFacts, DeliveryRecord, DeliveryStore, DeliveryTask, Stop, StoreError,
    Submission, SubmissionState, SubmissionStep, store,
};
use crate::multica_delivery::{Delivery, FieldValue};

const HTTP_CONFLICT: u16 = 409;

/// How many matching running-node reads must precede a possible release.
pub const SETTLE_ATTEMPTS: u8 = 3;
/// The task's release takes a summary of at most this many characters.
const MAX_SUMMARY_CHARS: usize = 4000;

/// How an unfinished submission ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Settlement {
    /// The conclusion had reached the remote after all; the row is closed as accepted.
    AcceptedLate,
    /// The task was released with a summary; the node was not concluded.
    Released,
    /// The remote ended the task; nothing more is sent for it.
    RemoteEnded,
    /// The remote could not be read, or did not confirm the release. Nothing was written.
    Unconfirmed,
}

/// The claimed node as the Issue's `flow.nodes[]` shows it: its latest round only.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NodeState {
    pub task_id: Option<String>,
    pub state: String,
    pub round: Option<u32>,
    pub conclusion: Option<String>,
    /// The node's `output.fields`, when it has any.
    pub fields: Option<Value>,
    /// IDs formally bound in `output.attachments`; absent when not reported.
    pub attachment_ids: Option<Vec<String>>,
    pub note: Option<String>,
}

/// What the settlement may ask the remote: reads, and one release.
pub trait RemoteState: Send {
    /// None when the task's status cannot be read; true while it is still in flight.
    fn task_live(&mut self) -> Option<bool>;
    /// None when the Issue cannot be read; `Some(None)` when it has no such node.
    fn node(&mut self) -> Option<Option<NodeState>>;
    /// A short pause between two reads of the same task.
    fn wait(&mut self);
    /// Releases the task with the summary as its `output`. True only for a clear 2xx.
    fn release(&mut self, output: &str) -> bool;
}

/// A conflict invalidates the submission even if it created nothing. Like a lost
/// reply, remote write or closed row, it blocks both replacement and replay.
pub(super) fn replaceable(
    state: SubmissionState,
    detail: Option<&Stop>,
    has_created: bool,
) -> bool {
    matches!(state, SubmissionState::None | SubmissionState::Failed)
        && !has_created
        && !detail.is_some_and(Stop::settled)
        && !matches!(
            detail,
            Some(Stop::SendRejected {
                http: Some(HTTP_CONFLICT),
                ..
            })
        )
}

/// Under the writer, before a reservation, publication or submit touches the row.
/// `Conflict` while it is sending or accepted, `NotResubmittable` once it may not
/// be submitted again.
pub(in crate::multica_delivery::local) fn check_slot(
    tx: &rusqlite::Transaction<'_>,
    key: &[u8],
) -> Result<Option<Stop>, StoreError> {
    let (state, detail, created): (String, Option<Vec<u8>>, Vec<u8>) = tx
        .query_row(
            "SELECT s.state, s.detail, d.created FROM submissions s
             JOIN deliveries d ON d.task_key=s.task_key WHERE s.task_key=?1",
            params![key],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?
        .ok_or(StoreError::Conflict)?;
    let state = SubmissionState::parse(&state).ok_or(StoreError::Corrupt)?;
    let detail = detail.as_deref().map(store::decode::<Stop>).transpose()?;
    if state.is_locked() {
        return Err(StoreError::Conflict);
    }
    if replaceable(
        state,
        detail.as_ref(),
        !store::decode::<CreatedFacts>(&created)?.0.is_empty(),
    ) {
        Ok(detail)
    } else {
        Err(StoreError::NotResubmittable)
    }
}

impl NodeState {
    fn matches_claim(&self, task_id: &str, round: u32) -> bool {
        self.task_id.as_deref() == Some(task_id) && self.round == Some(round)
    }
}

/// Only a lost reply to an actual conclusion can be recovered from node output.
/// A later round or an unrelated completion cannot prove a fail or a block.
pub(super) fn landed(node: &NodeState, record: &DeliveryRecord, claimed_round: u32) -> bool {
    let Some(draft) = &record.draft else {
        return false;
    };
    // F5: the successful node snapshot can omit conclusion; a failed round
    // must explicitly say failed. Both still require this task, round and output.
    let note = match (draft, node.conclusion.as_deref()) {
        (Delivery::Pass { note, .. }, None | Some("passed")) => note,
        (Delivery::Fail { note, .. }, Some("failed")) => note,
        _ => return false,
    };
    record.submission.state == SubmissionState::Unknown
        && record.submission.step == Some(SubmissionStep::Conclusion)
        && record.submission.detail == Some(Stop::SendUnknown)
        && node.matches_claim(&record.task.remote_task_id, claimed_round)
        && node.state == "done"
        && blank(node.note.as_deref()) == blank(note.as_deref())
        && same_output(node, draft, record)
}

fn same_output(node: &NodeState, draft: &Delivery, record: &DeliveryRecord) -> bool {
    // Shared files are frozen once, under the first slot that names them.
    let uploaded = |name: &str| {
        let slot = record.attachments.iter().find(|a| a.name == name)?;
        record.created.0.iter().find_map(|fact| match fact {
            CreatedFact::Upload {
                field,
                attachment_id,
                ..
            } if *field == slot.field => Some(attachment_id),
            _ => None,
        })
    };
    // E1 binds the complete set, not just files with no field. Older servers
    // provide only the field values, never an independent list.
    if let Some(ids) = &node.attachment_ids {
        if ids.len() != record.attachments.len()
            || !record
                .attachments
                .iter()
                .all(|a| uploaded(&a.name).is_some_and(|id| ids.contains(id)))
        {
            return false;
        }
    } else if !record.files.is_empty() {
        return false;
    }
    let mut expected = serde_json::Map::new();
    for (key, value) in draft.fields().into_iter().flatten() {
        let value = match value {
            FieldValue::Number(number) => Value::Number(number.clone()),
            FieldValue::Text(text) => Value::String(text.clone()),
            FieldValue::File(name) => {
                let Some(id) = uploaded(name) else {
                    return false;
                };
                Value::String(id.clone())
            }
        };
        expected.insert(key.clone(), value);
    }
    match &node.fields {
        None => expected.is_empty(),
        Some(Value::Object(actual)) => *actual == expected,
        Some(_) => false,
    }
}

/// A blank note is no note, as in a parsed result.
fn blank(text: Option<&str>) -> Option<&str> {
    text.map(str::trim).filter(|text| !text.is_empty())
}

/// What the task's release carries: this record's conclusion, where its submission
/// stopped and why, what it created remotely, and its note and reason last, since
/// free text yields when the whole is cut to the limit. Chinese.
pub(super) fn release_summary(record: &DeliveryRecord) -> String {
    let mut body = String::from("码灵的本次提交未得到确认，已释放本任务，节点未由码灵记为结论。\n");
    let text = if let Some(draft) = &record.draft {
        let (conclusion, note, reason) = match draft {
            Delivery::Pass { note, .. } => ("通过", note.as_deref(), None),
            Delivery::Fail { note, reason, .. } => {
                ("本轮不通过", note.as_deref(), Some(reason.as_str()))
            }
            Delivery::Blocked { reason, .. } => ("受阻", None, Some(reason.as_str())),
        };
        body.push_str(&format!("结论：{conclusion}\n"));
        [("备注", note), ("原因", reason)]
            .into_iter()
            .filter_map(|(label, text)| text.map(|text| (label, text)))
            .collect()
    } else {
        Vec::new()
    };
    let step = record
        .submission
        .step
        .as_ref()
        .map_or_else(|| "未知".to_owned(), step_text);
    let code = record.submission.detail.as_ref().map_or("无", Stop::code);
    body.push_str(&format!("停在：{step}\n停因：{code}\n"));
    let uploads: Vec<_> = record
        .created
        .0
        .iter()
        .filter_map(|fact| match fact {
            CreatedFact::Upload {
                field,
                attachment_id,
                url,
            } => Some((field, attachment_id, url.as_deref())),
            CreatedFact::Defect { .. } => None,
        })
        .collect();
    if !uploads.is_empty() {
        body.push_str("已上传附件：\n");
        for (field, id, url) in uploads {
            let name = record
                .attachments
                .iter()
                .find(|attachment| attachment.field == *field)
                .map_or(field.as_str(), |attachment| attachment.name.as_str());
            let link = url.map(|url| format!("，{url}")).unwrap_or_default();
            body.push_str(&format!("- {name}（附件 {id}{link}）\n"));
        }
    }
    let defects: Vec<_> = record
        .created
        .0
        .iter()
        .filter_map(|fact| match fact {
            CreatedFact::Defect {
                title, defect_id, ..
            } => Some((title, defect_id)),
            CreatedFact::Upload { .. } => None,
        })
        .collect();
    if !defects.is_empty() {
        body.push_str("已创建缺陷：\n");
        for (title, id) in defects {
            body.push_str(&format!("- {title}（缺陷 {id}）\n"));
        }
    }
    for (label, value) in text {
        body.push_str(&format!("{label}：{value}\n"));
    }
    // The limit holds for the whole text, so the body yields to the closing line.
    let tail = "请在 Multica 核实后处理。\n";
    let mut summary: String = body
        .chars()
        .take(MAX_SUMMARY_CHARS - tail.chars().count())
        .collect();
    summary.push_str(tail);
    summary
}

fn step_text(step: &SubmissionStep) -> String {
    match step {
        SubmissionStep::Verify => "核验引用".to_owned(),
        SubmissionStep::Upload { field } => format!("上传附件 {field}"),
        SubmissionStep::CreateDefect { ordinal } => format!("创建第 {} 个缺陷", ordinal + 1),
        SubmissionStep::Conclusion => "提交结论".to_owned(),
    }
}

impl DeliveryRecord {
    fn needs_attention(&self) -> bool {
        matches!(
            self.submission.state,
            SubmissionState::Failed | SubmissionState::Unknown
        ) && !self.submission.settled()
            && !self.replaceable()
    }
}

impl DeliveryStore {
    /// Hide an unresolved, non-replayable stop locally. No remote operation or draft change.
    pub fn acknowledge(
        &self,
        task: &DeliveryTask,
        expected_revision: u64,
    ) -> Result<(), StoreError> {
        let record = self.current(task, expected_revision)?;
        if !record.needs_attention() {
            return Err(StoreError::Conflict);
        }
        let submission = &record.submission;
        if submission.manually_checked_at.is_some() {
            return Ok(());
        }
        let key = store::key(&task.owner, &task.remote_task_id)?;
        let detail = submission.detail.as_ref().map(store::encode).transpose()?;
        let now = chrono::Utc::now().timestamp_millis();
        store::check_root(&self.root)?;
        if self.connection()?.execute(
            "UPDATE submissions SET manually_checked_at=?2, updated_at=?2
             WHERE task_key=?1 AND state=?3 AND detail IS ?4 AND manually_checked_at IS NULL
               AND (SELECT revision FROM deliveries WHERE task_key=?1)=?5",
            params![
                key,
                now,
                submission.state.as_str(),
                detail,
                expected_revision
            ],
        )? != 1
        {
            return Err(StoreError::Conflict);
        }
        Ok(())
    }

    /// Close a submission that may have written remotely and is not resubmittable.
    /// Any other row is `None`: one still resubmittable, one already closed, or one
    /// held by a running submission. The remote is read without a lock; the one
    /// write is fenced by the revision and the state and detail that were read.
    pub fn settle_incomplete(
        &self,
        task: &DeliveryTask,
        expected_revision: u64,
        remote: &mut dyn RemoteState,
    ) -> Result<Option<(Submission, Settlement)>, StoreError> {
        let record = self.current(task, expected_revision)?;
        let submission = &record.submission;
        if !record.needs_attention() || submission.manually_checked_at.is_some() {
            return Ok(None);
        }
        let unconfirmed = || Ok(Some((record.submission.clone(), Settlement::Unconfirmed)));
        let accepted = || {
            self.close_row(&record, true, None)
                .map(|closed| Some((closed, Settlement::AcceptedLate)))
        };
        // The server may have completed the task just after committing the node.
        // Check the lost reply once, read-only, even if the task has already ended.
        let ended = |remote: &mut dyn RemoteState| {
            if submission.detail == Some(Stop::SendUnknown)
                && remote
                    .node()
                    .flatten()
                    .is_some_and(|node| landed(&node, &record, task.flow_round))
            {
                return accepted();
            }
            self.close_row(&record, false, Some(&Stop::RemoteEnded))
                .map(|closed| Some((closed, Settlement::RemoteEnded)))
        };
        // Validation rejections keep the draft even after an upload. A conflict
        // permits just one status check, never a node lookup or a release.
        if let Some(Stop::SendRejected {
            http: Some(http), ..
        }) = &submission.detail
        {
            if *http != HTTP_CONFLICT {
                return Ok(None);
            }
            return match remote.task_live() {
                Some(false) => ended(remote),
                Some(true) | None => unconfirmed(),
            };
        }
        match remote.task_live() {
            None => return unconfirmed(),
            Some(false) => return ended(remote),
            Some(true) => {}
        }
        for attempt in 0..SETTLE_ATTEMPTS {
            if attempt > 0 {
                remote.wait();
            }
            let Some(node) = remote.node().flatten() else {
                return unconfirmed();
            };
            if landed(&node, &record, task.flow_round) {
                return accepted();
            }
            if !node.matches_claim(&task.remote_task_id, task.flow_round)
                || node.state != "running"
                || node.conclusion.is_some()
            {
                return unconfirmed();
            }
        }
        // A running node alone does not grant permission to release the task.
        match remote.task_live() {
            None => return unconfirmed(),
            Some(false) => return ended(remote),
            Some(true) => {}
        }
        if !remote.release(&release_summary(&record)) {
            return unconfirmed();
        }
        self.close_row(&record, false, Some(&Stop::Released))
            .map(|closed| Some((closed, Settlement::Released)))
    }

    /// Record that the remote ended this task. The row keeps where it stopped and
    /// is no longer resubmittable; its frozen files stay, as nothing was bound to them.
    pub fn mark_remote_ended(
        &self,
        task: &DeliveryTask,
        expected_revision: u64,
    ) -> Result<Submission, StoreError> {
        let record = self.current(task, expected_revision)?;
        if record.submission.state.is_locked() {
            return Err(StoreError::Conflict);
        }
        self.close_row(&record, false, Some(&Stop::RemoteEnded))
    }

    /// The one write of a settlement. Acceptance closes the row like a submitted
    /// conclusion and gives up the local copies; a release or an end only records
    /// why the row is closed and leaves where it stopped.
    fn close_row(
        &self,
        record: &DeliveryRecord,
        accepted: bool,
        detail: Option<&Stop>,
    ) -> Result<Submission, StoreError> {
        let key = store::key(&record.task.owner, &record.task.remote_task_id)?;
        let now = chrono::Utc::now().timestamp_millis();
        let submission = &record.submission;
        let previous = submission.detail.as_ref().map(store::encode).transpose()?;
        let retired = {
            let mut db = self.connection()?;
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let retired = if accepted {
                Self::reclaim(&tx, &key)?
            } else {
                None
            };
            let changed = if accepted {
                tx.execute(
                    "UPDATE submissions SET state='accepted',step=NULL,detail=NULL,
                            manually_checked_at=NULL,updated_at=?2
                     WHERE task_key=?1 AND state=?3 AND detail IS ?4
                       AND (SELECT revision FROM deliveries WHERE task_key=?1)=?5",
                    params![
                        key,
                        now,
                        submission.state.as_str(),
                        previous,
                        record.revision
                    ],
                )?
            } else {
                tx.execute(
                    "UPDATE submissions SET detail=?2,updated_at=?3
                     WHERE task_key=?1 AND state=?4 AND detail IS ?5
                       AND (SELECT revision FROM deliveries WHERE task_key=?1)=?6",
                    params![
                        key,
                        detail.map(store::encode).transpose()?,
                        now,
                        submission.state.as_str(),
                        previous,
                        record.revision
                    ],
                )?
            };
            if changed != 1 {
                return Err(StoreError::Conflict);
            }
            tx.commit()?;
            retired
        };
        self.discard_snapshot(retired.as_deref());
        Ok(if accepted {
            Submission {
                state: SubmissionState::Accepted,
                step: None,
                detail: None,
                updated_at: now,
                manually_checked_at: None,
            }
        } else {
            Submission {
                state: submission.state,
                step: submission.step.clone(),
                detail: detail.cloned(),
                updated_at: now,
                manually_checked_at: submission.manually_checked_at,
            }
        })
    }
}
