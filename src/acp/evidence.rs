//! Evidence for a user-confirmed log operation. None of the normal usage
//! recovery, queue dispatch or file change projection writers belong here.
use super::{
    branches::{ROOT_BRANCH_ID, validate_conversation_branch_id},
    events::{self, AcpAttemptPaths, AcpLiveTurnActivity, AcpUiEvent},
    ownership::AttemptLease,
    prompt_queue::{self, DispatchMode, PromptQueue, QueuedPromptState},
    timeline::{
        self,
        maintenance::{LogKind, MaintenanceError as Error, RepairEvidence, open_evidence},
    },
    turn_files::{self, TurnFileCaptureConfig, TurnFileMutation, TurnFileStore},
    usage::{AcpPromptUsageJournalEntry as Usage, USAGE_TRANSACTION_ATTEMPT_SEPARATOR},
};
use anyhow::{Context, Result, ensure};
use camino::Utf8Path;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::{BufRead, BufReader, Read},
    sync::atomic::{AtomicBool, Ordering},
};

// The scanner visits each final locator once. Store only outstanding joins,
// keyed by stable identifiers. Never consult content text or a tool's title.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RepairFacts {
    // A final locator may be visited out of order. Each mutation must fall
    // between its own prompt and the next root prompt, in event sequence.
    prompts: HashMap<String, (String, u64, u64)>,
    boundaries: BTreeMap<u64, String>,
    usage: HashMap<String, u64>,
    tools: HashMap<String, HashMap<String, (u64, u64)>>,
    queued: HashSet<String>,
    ambiguous: bool,
}

impl RepairFacts {
    pub(crate) fn branches(&self) -> Vec<String> {
        let mut ids: Vec<_> = self.tools.keys().cloned().collect();
        ids.sort_unstable();
        ids
    }

    pub(crate) fn unresolved(&self) -> bool {
        self.ambiguous
            || self.prompts.iter().any(|(event, (_, first, last))| {
                self.boundaries
                    .range(..=*last)
                    .next_back()
                    .is_none_or(|(start, seen)| start > first || seen != event)
            })
            || !self.usage.is_empty()
            || self.tools.values().any(|tools| !tools.is_empty())
    }

    pub(crate) fn observe(&mut self, branch_id: &str, item: &AcpUiEvent) {
        if branch_id == ROOT_BRANCH_ID
            && item.kind == "userTextDelta"
            && let Some(raw) = item
                .raw
                .as_ref()
                .filter(|v| v["source"] == "goldBandPrompt")
        {
            let logical = raw["promptId"].as_str();
            if !self.prompts.is_empty() {
                self.ambiguous |= self.boundaries.insert(item.seq, item.id.clone()).is_some();
                if let Some((turn, _, _)) = self.prompts.get(&item.id) {
                    self.ambiguous |= logical != Some(turn.as_str());
                }
            }
            if let Some(seq) = self.usage.remove(&item.id) {
                self.ambiguous |= item.seq > seq;
            }
            self.ambiguous |= self.queued.contains(&item.id)
                || logical.is_some_and(|id| self.queued.contains(id));
        }
        if matches!(item.kind.as_str(), "toolCall" | "toolCallUpdate")
            && let Some(tool) = &item.tool_call_id
            && let Some(required) = self.tools.get_mut(branch_id)
            && let Some((first, last)) = required.get(tool)
            && timeline::timeline_tool_is_terminal(item.status.as_deref())
            && item.started_seq.unwrap_or(item.seq).min(item.seq) <= *first
            && item.ended_seq.unwrap_or(item.seq).max(item.seq) >= *last
        {
            required.remove(tool);
        }
    }
}

fn check(cancelled: &AtomicBool) -> Result<()> {
    ensure!(!cancelled.load(Ordering::Acquire), Error::Cancelled);
    Ok(())
}

const BLOCK: usize = 64 * 1024;

struct Reader<'a> {
    root: &'a Utf8Path,
    cancelled: &'a AtomicBool,
    digest: blake3::Hasher,
}
impl Reader<'_> {
    // Each member contributes exactly one absence tag or a tag and a fixed
    // length digest. Input order is fixed, independent of directory listings.
    fn bytes(
        &mut self,
        path: &Utf8Path,
        mut consume: impl FnMut(&[u8]) -> Result<()>,
    ) -> Result<bool> {
        check(self.cancelled)?;
        let Some(mut file) = open_evidence(self.root, path)? else {
            self.digest.update(&[0]);
            return Ok(false);
        };
        let mut buf = vec![0u8; BLOCK];
        let mut hash = blake3::Hasher::new();
        loop {
            check(self.cancelled)?;
            let n = file.read(&mut buf).context(Error::IoFailed)?;
            if n == 0 {
                break;
            }
            hash.update(&buf[..n]);
            consume(&buf[..n])?;
        }
        self.digest.update(&[1]).update(hash.finalize().as_bytes());
        Ok(true)
    }

    fn json<T: serde::de::DeserializeOwned>(&mut self, path: &Utf8Path) -> Result<Option<T>> {
        let mut bytes = Vec::new();
        if !self.bytes(path, |chunk| {
            bytes.extend_from_slice(chunk);
            Ok(())
        })? {
            return Ok(None);
        }
        serde_json::from_slice(&bytes)
            .map(Some)
            .context(Error::InvalidEvidence)
    }

    fn rows<T: serde::de::DeserializeOwned>(
        &mut self,
        path: &Utf8Path,
        mut consume: impl FnMut(T) -> Result<()>,
    ) -> Result<()> {
        let mut row = Vec::new();
        self.bytes(path, |chunk| {
            for part in chunk.split_inclusive(|&c| c == b'\n') {
                ensure!(!part.contains(&0), Error::InvalidEvidence);
                row.extend_from_slice(part);
                if row.ends_with(b"\n") {
                    consume(serde_json::from_slice(&row).context(Error::InvalidEvidence)?)?;
                    row.clear();
                }
            }
            Ok(())
        })?;
        // A valid final JSON value without LF is a fact too. A torn one
        // is not silently discarded to make continuation appear safe.
        if !row.is_empty() {
            consume(serde_json::from_slice(&row).context(Error::InvalidEvidence)?)?;
        }
        Ok(())
    }

    fn snapshot(&mut self, paths: &AcpAttemptPaths) -> Result<u64> {
        let primary = self.json::<serde_json::Value>(&paths.snapshot)?;
        let legacy = self.json::<serde_json::Value>(&paths.session)?;
        let Some(value) = primary.or(legacy) else {
            return Ok(0);
        };
        ensure!(value.is_object(), Error::InvalidEvidence);
        if let Some(raw) = value.get("liveTurnActivity") {
            let activity: AcpLiveTurnActivity =
                serde_json::from_value(raw.clone()).context(Error::InvalidEvidence)?;
            ensure!(
                activity == AcpLiveTurnActivity::Idle,
                Error::InvalidEvidence
            );
        }
        ensure!(
            value.get("acpRevision").is_none_or(|v| v.is_u64()),
            Error::InvalidEvidence
        );
        let header = events::lifecycle_header_from_value(&value);
        ensure!(
            header.live_turn_activity == AcpLiveTurnActivity::Idle,
            Error::InvalidEvidence
        );
        Ok(header.revision)
    }

    fn blob(
        dir: &Utf8Path,
        cancelled: &AtomicBool,
        store: &TurnFileStore,
        version: &turn_files::FileVersionRef,
    ) -> Result<()> {
        turn_files::validate_hash(&version.content_hash).context(Error::InvalidEvidence)?;
        let path = store.blob_path(&version.content_hash);
        let mut file = open_evidence(dir, &path)?.ok_or(Error::InvalidEvidence)?;
        store
            .validate_blob_scope(version)
            .context(Error::InvalidEvidence)?;
        let mut hash = blake3::Hasher::new();
        let mut reader = BufReader::with_capacity(BLOCK, &mut file);
        loop {
            check(cancelled)?;
            let chunk = reader.fill_buf().context(Error::IoFailed)?;
            if chunk.is_empty() {
                break;
            }
            hash.update(chunk);
            let n = chunk.len();
            reader.consume(n);
        }
        ensure!(
            hash.count() == version.byte_length
                && hash.finalize().to_hex().as_str() == version.content_hash,
            Error::InvalidEvidence
        );
        Ok(())
    }
}

pub fn collect(
    lease: &AttemptLease,
    kind: LogKind,
    cancelled: &AtomicBool,
) -> Result<RepairEvidence> {
    ensure!(lease.is_maintenance(), Error::InvalidScope);
    let dir = lease.attempt_dir();
    let mut reader = Reader {
        root: dir,
        cancelled,
        digest: blake3::Hasher::new(),
    };
    let paths = AcpAttemptPaths::from_attempt_dir(dir.to_owned());
    let mut evidence = RepairEvidence {
        revision: reader.snapshot(&paths)?,
        ..Default::default()
    };
    if kind == LogKind::Timeline {
        let facts = &mut evidence.facts;
        if let Some(queue) = reader.json::<PromptQueue>(&prompt_queue::queue_path(dir))? {
            ensure!(
                queue.version == PromptQueue::default().version
                    && queue.items.len() <= prompt_queue::MAX_QUEUED_PROMPTS,
                Error::InvalidEvidence
            );
            // An outstanding auto dispatch or uncertain delivery must not
            // resume implicitly when a history warning disappears.
            evidence.history_only |= !queue.items.is_empty()
                && queue.dispatch_mode == DispatchMode::Auto
                && !queue.auto_dispatch_suspended;
            for item in queue.items {
                evidence.history_only |= item.state != QueuedPromptState::Queued;
                ensure!(
                    !item.prompt_id.is_empty() && facts.queued.insert(item.prompt_id),
                    Error::InvalidEvidence
                );
            }
        }
        let mut usage = HashMap::new();
        let mut baseline = false;
        reader.rows(&paths.prompt_usage, |row: Usage| {
            let (id, seq, completed) = match row {
                Usage::AttemptBaseline { .. } => {
                    evidence.history_only |= baseline || !usage.is_empty();
                    baseline = true;
                    return Ok(());
                }
                Usage::PromptStarted {
                    turn_id, turn_seq, ..
                } => (turn_id, turn_seq, false),
                Usage::PromptCompleted {
                    turn_id, turn_seq, ..
                } => (turn_id, turn_seq, true),
            };
            ensure!(seq != 0 && !id.trim().is_empty(), Error::InvalidEvidence);
            evidence.side_effect_seq = evidence.side_effect_seq.max(seq);
            let prompt = if let Some((event, suffix)) =
                id.rsplit_once(USAGE_TRANSACTION_ATTEMPT_SEPARATOR)
            {
                let (attempt, operation) = suffix.split_once(':').ok_or(Error::InvalidEvidence)?;
                ensure!(
                    !event.is_empty()
                        && attempt.parse::<u32>().is_ok()
                        && operation.parse::<u64>().ok() == Some(seq),
                    Error::InvalidEvidence
                );
                event
            } else {
                &id
            };
            let low = facts.usage.entry(prompt.to_owned()).or_insert(seq);
            *low = (*low).min(seq);
            let prior = usage.insert(id, (seq, completed));
            evidence.history_only |= if completed {
                prior != Some((seq, false))
            } else {
                prior.is_some()
            };
            Ok(())
        })?;
        evidence.history_only |= usage.values().any(|&(_, done)| !done);
        drop(usage);

        let store = TurnFileStore::new(dir.to_owned(), TurnFileCaptureConfig::default());
        let mut verified = HashMap::new();
        let mut keys = HashSet::new();
        reader.rows(&store.mutation_journal_path(), |row: TurnFileMutation| {
            validate_conversation_branch_id(&row.branch_id).context(Error::InvalidEvidence)?;
            ensure!(
                row.event_seq > 0
                    && !row.turn_id.is_empty()
                    && !row.prompt_event_id.is_empty()
                    && !row.tool_call_id.is_empty()
                    && !row.logical_path.is_empty()
                    && row.idempotency_key
                        == turn_files::mutation_key(
                            &row.turn_id,
                            &row.tool_call_id,
                            row.event_seq,
                            row.content_index,
                            row.before_version.as_ref(),
                            row.after_version.as_ref()
                        )
                    && keys.insert(row.idempotency_key),
                Error::InvalidEvidence
            );
            for version in [&row.before_version, &row.after_version]
                .into_iter()
                .flatten()
            {
                if let Some(len) = verified.get(&version.content_hash) {
                    ensure!(*len == version.byte_length, Error::InvalidEvidence);
                } else {
                    Reader::blob(dir, cancelled, &store, version)?;
                    verified.insert(version.content_hash.clone(), version.byte_length);
                }
            }
            evidence.side_effect_seq = evidence.side_effect_seq.max(row.event_seq);
            evidence.history_only |= row.limitation_code.is_some()
                || (row.before_version.is_none() && row.after_version.is_none());
            let prompt = facts
                .prompts
                .entry(row.prompt_event_id)
                .or_insert_with(|| (row.turn_id.clone(), row.event_seq, row.event_seq));
            evidence.history_only |= prompt.0 != row.turn_id;
            prompt.1 = prompt.1.min(row.event_seq);
            prompt.2 = prompt.2.max(row.event_seq);
            let range = facts
                .tools
                .entry(row.branch_id)
                .or_default()
                .entry(row.tool_call_id)
                .or_insert((row.event_seq, row.event_seq));
            range.0 = range.0.min(row.event_seq);
            range.1 = range.1.max(row.event_seq);
            Ok(())
        })?;
    }
    evidence.digest = reader.digest.finalize().to_hex().to_string();
    Ok(evidence)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::usage::{append_prompt_started, prompt_usage_transaction_id};
    use serde_json::json;
    use std::fs;

    fn fixture() -> (tempfile::TempDir, AcpAttemptPaths) {
        let tmp = tempfile::tempdir().unwrap();
        let paths =
            AcpAttemptPaths::from_attempt_dir(Utf8Path::from_path(tmp.path()).unwrap().to_owned());
        (tmp, paths)
    }

    fn read(paths: &AcpAttemptPaths, kind: LogKind) -> Result<RepairEvidence> {
        collect(
            &AttemptLease::try_maintenance(&paths.attempt_dir)?,
            kind,
            &AtomicBool::new(false),
        )
    }

    #[test]
    fn usage_starts_bind_the_operation_sequence_and_cannot_be_fabricated_from_raw() {
        let (_tmp, paths) = fixture();
        let item = events::user_prompt_event(
            2,
            "s".into(),
            "test".into(),
            Some("logical".into()),
            false,
            vec![],
        );
        let transaction = prompt_usage_transaction_id(&item.id, 3, 8);
        append_prompt_started(&paths.prompt_usage, &transaction, 8, "10Z", None, None).unwrap();
        let original = fs::read(&paths.prompt_usage).unwrap();
        let mut evidence = read(&paths, LogKind::Timeline).unwrap();
        assert!(evidence.history_only && evidence.facts.unresolved());
        evidence.facts.observe(ROOT_BRANCH_ID, &item);
        assert!(!evidence.facts.unresolved());
        assert_eq!(evidence.side_effect_seq, 8);
        assert_eq!(fs::read(&paths.prompt_usage).unwrap(), original);
        fs::write(&paths.prompt_usage, b"{").unwrap();
        assert!(read(&paths, LogKind::Timeline).is_err());
        assert!(read(&paths, LogKind::Raw).is_ok());
        assert_eq!(fs::read(&paths.prompt_usage).unwrap(), b"{");
    }

    #[test]
    fn evidence_checks_exact_prompt_tool_and_blob_without_projecting_file_changes() {
        let (_tmp, paths) = fixture();
        let item = events::user_prompt_event(
            5,
            "s".into(),
            "content".into(),
            Some("turn".into()),
            false,
            vec![],
        );
        let store = TurnFileStore::new(paths.attempt_dir.clone(), TurnFileCaptureConfig::default());
        let count=store.capture_event_diffs("turn",&item.id,"root","tool",7,"10Z",
            &json!({"sessionUpdate":"tool_call_update","content":[{"type":"diff","path":"demo.txt","oldText":"a","newText":"b"}]})).unwrap();
        assert_eq!(count, 1);
        let mut evidence = read(&paths, LogKind::Timeline).unwrap();
        assert_eq!(evidence.side_effect_seq, 7);
        assert!(!evidence.history_only);
        let mut tool = item.clone();
        tool.kind = "toolCall".into();
        tool.tool_call_id = Some("tool".into());
        tool.seq = 7;
        tool.status = Some("completed".into());
        evidence.facts.observe("root", &item);
        evidence.facts.observe("other", &tool);
        assert!(evidence.facts.unresolved());
        evidence.facts.observe("root", &tool);
        assert!(!evidence.facts.unresolved());
        let blob = store.blob_path(blake3::hash(b"a").to_hex().as_str());
        fs::write(&blob, "x").unwrap();
        assert!(read(&paths, LogKind::Timeline).is_err());
        assert_eq!(fs::read(&blob).unwrap(), b"x");
        assert!(read(&paths, LogKind::Raw).is_ok());
    }

    #[test]
    fn linked_and_interrupted_evidence_is_never_used_as_proof() {
        let (_tmp, paths) = fixture();
        fs::write(&paths.snapshot, b"{}").unwrap();
        fs::hard_link(&paths.snapshot, &paths.session).unwrap();
        assert!(read(&paths, LogKind::Timeline).is_err());
        let lease = AttemptLease::try_maintenance(&paths.attempt_dir).unwrap();
        let err = collect(&lease, LogKind::Timeline, &AtomicBool::new(true)).unwrap_err();
        assert_eq!(err.downcast_ref::<Error>(), Some(&Error::Cancelled));
    }
}
