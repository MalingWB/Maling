//! A single durable prepare record precedes the first replacement. Recovery
//! distinguishes the two expected contents from an unrelated third version.
use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Phase {
    Pending,
    Unpublished,
    Completed,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct MaintenanceRecord {
    pub phase: Phase,
    pub branch_id: String,
    pub scope_digest: String,
    pub token: String,
    pub history_only: bool,
    pub generation: Option<u64>,
    kind: LogKind,
    attempt_digest: String,
    source: Source,
    checkpoint: Option<Source>,
    prefix: Content,
    index: Option<Content>,
    previous_generation: Option<u64>,
    previous_history_only: bool,
    pub(super) latest_seq: u64,
    // Only the branch supplying the attempt maximum needs an extra witness
    // when it differs from the journal being repaired.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) higher_branch: Option<(String, u64)>,
    evidence_digest: String,
    dependencies_digest: String,
    revision: u64,
    side_effect_seq: u64,
}

fn attempt_digest(root: &Utf8Path) -> Result<String> {
    Ok(files::digest(root.canonicalize_utf8()?.as_str().as_bytes()))
}

// A single fixed directory per log kind is also the witness that publication
// started. A lost attempt-wide record must not silently re-enable writes,
// including after a repair of a non-root branch. Streaming writes only
// consult the primary record and the receipt for their own branch.
fn receipts(root: &Utf8Path, kind: LogKind) -> Utf8PathBuf {
    kind.record_path(root).with_extension("receipts")
}

fn receipt_path(root: &Utf8Path, kind: LogKind, branch: &str) -> Result<Utf8PathBuf> {
    validate_conversation_branch_id(branch).context(MaintenanceError::InvalidScope)?;
    Ok(receipts(root, kind).join(format!("{branch}.json")))
}

fn read_record(
    root: &Utf8Path,
    kind: LogKind,
    path: &Utf8Path,
) -> Result<Option<MaintenanceRecord>> {
    let Some((file, _)) = files::optional(path)? else {
        return Ok(None);
    };
    // No list or frame bodies belong here. A malformed, oversized record
    // must fail closed even when the only caller is a normal streaming write.
    ensure!(
        file.metadata()?.len() <= files::BLOCK as u64,
        MaintenanceError::InvalidEvidence
    );
    let (op, digest): (MaintenanceRecord, String) =
        serde_json::from_reader(BufReader::new(file)).context(MaintenanceError::InvalidEvidence)?;
    ensure!(
        files::digest(&serde_json::to_vec(&op)?) == digest
            && op.kind == kind
            && op.attempt_digest == attempt_digest(root)?
            && files::valid_digest(&op.scope_digest)
            && files::valid_digest(&op.token)
            && files::valid_digest(&op.source.bytes.digest)
            && files::valid_digest(&op.prefix.digest)
            && op.source.bytes.len > op.prefix.len
            && op.prefix.len > 0
            && op
                .checkpoint
                .as_ref()
                .is_none_or(|s| files::valid_digest(&s.bytes.digest))
            && matches!(
                (kind, op.previous_generation, op.generation, &op.index),
                (LogKind::Raw, None, None, None) | (LogKind::Timeline, Some(_), Some(_), Some(_))
            )
            && op
                .previous_generation
                .is_none_or(|prior| prior > 0 && prior.checked_add(1) == op.generation),
        MaintenanceError::InvalidEvidence
    );
    validate_conversation_branch_id(&op.branch_id).context(MaintenanceError::InvalidEvidence)?;
    if let Some((branch, seq)) = &op.higher_branch {
        validate_conversation_branch_id(branch).context(MaintenanceError::InvalidEvidence)?;
        ensure!(
            kind == LogKind::Timeline && branch != &op.branch_id && *seq > op.latest_seq,
            MaintenanceError::InvalidEvidence
        );
    }
    Ok(Some(op))
}

// Branch receipts outlive later repairs of other branches. An older
// attempt-wide record can still match its own receipt, so the terminal
// decision also has to match the last published digest for the whole kind.
const LAST_DECISION: &str = "latest.blake3";

// A previous repair can disappear from the live branch directory without
// disappearing from its receipt directory. Only explicit maintenance and
// admission to a repaired attempt need the set of witnessed timelines.
pub(super) fn witnessed_branches(
    root: &Utf8Path,
    op: &MaintenanceRecord,
) -> Result<std::collections::BTreeSet<String>> {
    let mut ids = std::collections::BTreeSet::from([op.branch_id.clone()]);
    if let Some((branch, _)) = &op.higher_branch {
        ids.insert(branch.clone());
    }
    let archive = receipts(root, LogKind::Timeline);
    ensure!(
        files::directories(root, &archive, false)?,
        MaintenanceError::InvalidEvidence
    );
    for entry in std::fs::read_dir(archive)? {
        let name = entry?.file_name();
        let Some(branch) = name.to_str().and_then(|name| name.strip_suffix(".json")) else {
            continue;
        };
        validate_conversation_branch_id(branch).context(MaintenanceError::InvalidEvidence)?;
        ids.insert(branch.to_owned());
    }
    Ok(ids)
}

fn matches_last_decision(root: &Utf8Path, op: &MaintenanceRecord) -> Result<bool> {
    let archive = receipts(root, op.kind);
    if !files::directories(root, &archive, false)? {
        return Ok(false);
    }
    let Some((mut file, _)) = files::optional(&archive.join(LAST_DECISION))? else {
        return Ok(false);
    };
    let mut bytes = [0u8; blake3::OUT_LEN];
    if file.metadata()?.len() != bytes.len() as u64 {
        return Ok(false);
    }
    file.read_exact(&mut bytes)?;
    Ok(blake3::hash(&serde_json::to_vec(op)?).as_bytes() == &bytes)
}

pub(super) fn record(root: &Utf8Path, kind: LogKind) -> Result<Option<MaintenanceRecord>> {
    let current = read_record(root, kind, &kind.record_path(root))?;
    // While pending, the terminal digest may still belong to the prior
    // operation, or already reflect this one. Only recovery can proceed.
    let inconsistent = match &current {
        None => files::directories(root, &receipts(root, kind), false)?,
        Some(op) if op.phase == Phase::Pending => false,
        Some(op) => {
            !matches_last_decision(root, op)?
                || (op.phase == Phase::Completed
                    && receipt(root, kind, &op.branch_id)?.as_ref() != Some(op))
        }
    };
    if inconsistent {
        return Err(match kind {
            LogKind::Timeline => MaintenanceError::HistoryOnly,
            LogKind::Raw => MaintenanceError::InvalidEvidence,
        }
        .into());
    }
    Ok(current)
}

// Read-only reconstruction may proceed when admission was denied. Take the
// highest completed generation still witnessed for this specific branch,
// without treating a pending or abandoned generation as published.
pub(super) fn published_floor(root: &Utf8Path, branch: &str) -> Result<PublishedFloor> {
    let kind = LogKind::Timeline;
    let latest = read_record(root, kind, &kind.record_path(root))?;
    let mut floor = PublishedFloor::default();
    for op in latest.into_iter().chain(receipt(root, kind, branch)?) {
        if op.branch_id == branch {
            // A prepared prefix already witnesses physical events. Only the
            // completed publication can advance the generation, however.
            if op.phase == Phase::Completed {
                floor.generation = floor.generation.max(op.generation.unwrap_or_default());
            }
            floor.seq = floor.seq.max(op.latest_seq);
        } else if let Some((id, seq)) = op.higher_branch
            && id == branch
        {
            floor.seq = floor.seq.max(seq);
        }
    }
    Ok(floor)
}

pub(super) fn receipt(
    root: &Utf8Path,
    kind: LogKind,
    branch: &str,
) -> Result<Option<MaintenanceRecord>> {
    let path = receipt_path(root, kind, branch)?;
    if !files::directories(root, &receipts(root, kind), false)? {
        return Ok(None);
    }
    let completed = read_record(root, kind, &path)?;
    ensure!(
        completed
            .as_ref()
            .is_none_or(|r| r.phase == Phase::Completed && r.branch_id == branch),
        MaintenanceError::InvalidEvidence
    );
    Ok(completed)
}

impl MaintenanceRecord {
    fn write(&self, path: &Utf8Path) -> Result<()> {
        let digest = files::digest(&serde_json::to_vec(self)?);
        crate::storage::write_json(path, &(self, digest))
            .context(MaintenanceError::PublishFailed)?;
        files::sync_parent(path).context(MaintenanceError::PublishFailed)
    }

    fn save(&self, root: &Utf8Path) -> Result<()> {
        self.write(&self.kind.record_path(root))
    }

    // A crash between these writes leaves the durable Pending barrier.
    // Re-entering verifies the actual files before repeating this decision.
    fn save_decision(&self, root: &Utf8Path) -> Result<()> {
        ensure!(
            self.phase != Phase::Pending,
            MaintenanceError::InvalidEvidence
        );
        let archive = receipts(root, self.kind);
        // An interrupted preparation may not have reached directory creation.
        files::directories(root, &archive, true)?;
        files::sync_parent(&archive)?;
        let path = archive.join(LAST_DECISION);
        let digest = blake3::hash(&serde_json::to_vec(self)?);
        atomic_write_file(path.as_std_path(), |file| file.write_all(digest.as_bytes()))
            .context(MaintenanceError::PublishFailed)?;
        files::sync_parent(&path)?;
        fault!(AfterDecisionDigest);
        self.save(root)
    }

    fn result(&self, state: RepairState) -> RepairResult {
        RepairResult {
            state,
            history_only: self.history_only,
            generation: if self.phase == Phase::Completed {
                self.generation
            } else {
                self.previous_generation
            },
        }
    }

    fn backup_dir(&self, root: &Utf8Path) -> Utf8PathBuf {
        let kind = match self.kind {
            LogKind::Timeline => "timeline",
            LogKind::Raw => "raw",
        };
        root.join(".acp-maintenance")
            .join(kind)
            .join(&self.branch_id)
            .join(&self.source.bytes.digest)
    }

    fn original_index(&self, dir: &Utf8Path) -> Option<Utf8PathBuf> {
        self.checkpoint
            .as_ref()
            .map(|source| dir.join(format!("{}.original.json", source.bytes.digest)))
    }

    fn prepared_index(&self, dir: &Utf8Path) -> Utf8PathBuf {
        dir.join(format!("{}.candidate.json", self.token))
    }

    fn verify_backup(&self, root: &Utf8Path) -> Result<()> {
        let dir = self.backup_dir(root);
        ensure!(
            files::directories(root, &dir, false)?,
            MaintenanceError::BackupFailed
        );
        files::verify(&dir.join("original.jsonl"), &self.source.bytes)?;
        if let Some(index) = &self.checkpoint {
            files::verify(
                &self
                    .original_index(&dir)
                    .ok_or(MaintenanceError::InvalidEvidence)?,
                &index.bytes,
            )?;
        }
        Ok(())
    }
}

fn protect(path: &Utf8Path, dir: &Utf8Path, operation: &MaintenanceRecord) -> Result<()> {
    files::backup(path, &dir.join("original.jsonl"), &operation.source)?;
    if let Some(index) = &operation.checkpoint {
        files::backup(
            &timeline_index_path(path),
            &operation
                .original_index(dir)
                .ok_or(MaintenanceError::InvalidEvidence)?,
            index,
        )?;
    }
    Ok(())
}

fn verify_inputs(
    root: &Utf8Path,
    kind: LogKind,
    branch: &str,
    source: &Source,
    checkpoint: &Option<Source>,
) -> Result<()> {
    let path = scan::log_path(root, kind, branch)?;
    ensure!(
        files::fingerprint(&path)?.as_ref() == Some(source)
            && (kind == LogKind::Raw
                || files::fingerprint(&timeline_index_path(&path))?.as_ref()
                    == checkpoint.as_ref()),
        MaintenanceError::RecheckRequired
    );
    Ok(())
}

/// Build using the ordinary strict journal projection against the temporary
/// file, never a checkpoint whose locators reference the damaged source.
fn prepare_index(
    path: &Utf8Path,
    destination: &Utf8Path,
    generation: u64,
    checked: &Checked,
) -> Result<Content> {
    let mut index = rebuild_index_unlocked(
        path,
        TimelineMaterializedIndex {
            generation,
            ..Default::default()
        },
        JournalRead::Inspect,
        None,
    )?;
    index.covered_prefix_fingerprint = timeline_prefix_fingerprint(path, index.covered_offset)?;
    let expected = checked
        .scan
        .projection
        .as_ref()
        .ok_or(MaintenanceError::InvalidEvidence)?;
    scan::verify_checkpoint(path, &index, expected)?;
    ensure!(
        index.runtime_projection.latest_seq == checked.view.latest_seq
            && (checked.view.history_only || !scan::unresolved(&index)),
        MaintenanceError::IndexConflict
    );
    let mut reader = RecordReader::new(path, generation);
    for (id, locator) in &index.item_locators {
        reader
            .read_locator(id, locator)
            .context(MaintenanceError::IndexConflict)?;
    }
    // Candidate indices can legitimately differ in map order after a restart.
    // Persist these exact bytes so re-entry can recognize a completed rename.
    let bytes = serde_json::to_vec(&index)?;
    let content = Content {
        len: bytes.len() as u64,
        digest: files::digest(&bytes),
    };
    atomic_write_file(destination.as_std_path(), |file| file.write_all(&bytes))?;
    files::sync_parent(destination)?;
    files::verify(destination, &content)?;
    Ok(content)
}

pub fn repair(
    target: &LogTarget<'_>,
    token: &str,
    evidence: impl Fn(&AtomicBool) -> Result<RepairEvidence>,
) -> Result<RepairResult> {
    target.validate()?;
    ensure!(
        files::valid_digest(token),
        MaintenanceError::RecheckRequired
    );
    let root = target.root();
    if let Some(current) = record(root, target.kind)?
        && current.phase == Phase::Pending
    {
        ensure!(
            current.scope_digest == target.scope_digest
                && current.branch_id == target.branch_id
                && current.token == token,
            MaintenanceError::MaintenancePending
        );
        return resume_with_evidence(target, evidence);
    }
    if let Some(done) = receipt(root, target.kind, target.branch_id)?
        && done.scope_digest == target.scope_digest
        && done.token == token
    {
        let mut result = done.result(RepairState::AlreadyCompleted);
        result.history_only |= record(root, target.kind)?.is_some_and(|state| state.history_only);
        return Ok(result);
    }

    let never_cancel = AtomicBool::new(false);
    let checked = checked(target, &evidence, &never_cancel)?;
    ensure!(
        checked.view.token.as_deref() == Some(token),
        MaintenanceError::RecheckRequired
    );
    let path = scan::log_path(root, target.kind, target.branch_id)?;
    let mut op = MaintenanceRecord {
        phase: Phase::Pending,
        branch_id: target.branch_id.to_owned(),
        scope_digest: target.scope_digest.to_owned(),
        token: token.to_owned(),
        history_only: checked.view.history_only,
        generation: checked.generation,
        kind: target.kind,
        attempt_digest: attempt_digest(root)?,
        source: checked.scan.source.clone(),
        checkpoint: checked.scan.checkpoint.clone(),
        prefix: checked.scan.prefix.clone(),
        index: None,
        previous_generation: checked.scan.projection.as_ref().map(|i| i.generation),
        previous_history_only: checked.previous_history_only,
        latest_seq: checked.view.latest_seq,
        higher_branch: checked.higher_branch.clone(),
        evidence_digest: checked.evidence.digest.clone(),
        dependencies_digest: dependency_digest(&checked.dependencies)?,
        revision: checked.evidence.revision,
        side_effect_seq: checked.evidence.side_effect_seq,
    };
    let dir = op.backup_dir(root);
    fault!(NoSpace);
    files::directories(root, &dir, true).context(MaintenanceError::BackupFailed)?;
    files::clean_stages(&dir).context(MaintenanceError::BackupFailed)?;
    // Account for durable preparation plus the atomic second copy during
    // index publication. Reused backups are verified by protect below.
    let mut minimum = op.prefix.len.saturating_add(2 * files::BLOCK as u64);
    if files::optional(&dir.join("original.jsonl"))?.is_none() {
        minimum = minimum.saturating_add(op.source.bytes.len);
    }
    if let Some(path) = op.original_index(&dir)
        && files::optional(&path)?.is_none()
    {
        minimum = minimum.saturating_add(op.checkpoint.as_ref().map_or(0, |i| i.bytes.len));
    }
    if let Some(projection) = &checked.scan.projection {
        let mut counter = blake3::Hasher::new();
        serde_json::to_writer(&mut counter, projection)?;
        minimum = minimum.saturating_add(counter.count().saturating_add(1).saturating_mul(2));
    }
    ensure!(
        fs2::available_space(root.as_std_path())? >= minimum,
        MaintenanceError::InsufficientSpace
    );
    protect(&path, &dir, &op).context(MaintenanceError::BackupFailed)?;
    let temp = files::candidate(&dir.join("original.jsonl"), &dir, &op.prefix)
        .context(MaintenanceError::PublishFailed)?;
    if let Some(generation) = op.generation {
        op.index = Some(prepare_index(
            files::utf8_temp(&temp)?,
            &op.prepared_index(&dir),
            generation,
            &checked,
        )?);
    }
    fault!(PendingWrite);
    op.save(root)?;
    // Create only after durable intent and before replacing either original.
    // Failed preparations with backups alone are still safe to inspect again.
    let archive = receipts(root, op.kind);
    files::directories(root, &archive, true)?;
    files::sync_parent(&archive)?;
    // A failure from this point on leaves the admission barrier durable.
    target.validate()?;
    ensure!(
        checked.evidence == evidence(&never_cancel)?,
        MaintenanceError::RecheckRequired
    );
    verify_branches(root, op.kind, &op.branch_id, &op.dependencies_digest)?;
    verify_inputs(root, op.kind, &op.branch_id, &op.source, &op.checkpoint)?;
    fault!(BeforeLogReplace);
    temp.persist(&path)
        .map_err(|error| error.error)
        .context(MaintenanceError::PublishFailed)?;
    files::sync_parent(&path)?;
    fault!(AfterLogReplace);
    finish(root, &path, op)
}

fn publish_index(path: &Utf8Path, op: &MaintenanceRecord, dir: &Utf8Path) -> Result<()> {
    let Some(expected) = &op.index else {
        return Ok(());
    };
    let sidecar = timeline_index_path(path);
    let current = files::fingerprint(&sidecar)?;
    if current
        .as_ref()
        .is_some_and(|source| source.bytes == *expected)
    {
        return Ok(());
    }
    ensure!(
        current.is_none() || current == op.checkpoint,
        MaintenanceError::IndexConflict
    );
    let prepared = op.prepared_index(dir);
    files::verify(&prepared, expected)?;
    let (mut incoming, _) = files::required(&prepared)?;
    atomic_write_file(sidecar.as_std_path(), |file| -> Result<()> {
        let mut hash = blake3::Hasher::new();
        let mut buf = vec![0u8; files::BLOCK];
        loop {
            let n = incoming.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hash.update(&buf[..n]);
            file.write_all(&buf[..n])?;
        }
        ensure!(
            hash.count() == expected.len && hash.finalize().to_hex().as_str() == expected.digest,
            MaintenanceError::InvalidEvidence
        );
        Ok(())
    })
    .context(MaintenanceError::PublishFailed)?;
    files::sync_parent(&sidecar)?;
    Ok(())
}

fn finish(root: &Utf8Path, path: &Utf8Path, mut op: MaintenanceRecord) -> Result<RepairResult> {
    let dir = op.backup_dir(root);
    files::verify(path, &op.prefix)?;
    publish_index(path, &op, &dir)?;
    fault!(AfterIndexReplace);
    let verified = scan::scan(
        path,
        op.kind,
        &op.branch_id,
        &mut Default::default(),
        &AtomicBool::new(false),
    )?;
    ensure!(
        verified.source.bytes == op.prefix
            && verified.prefix == op.prefix
            && verified.checkpoint.as_ref().map(|source| &source.bytes) == op.index.as_ref()
            && verified.projection.as_ref().map(|i| i.generation) == op.generation
            // checked() compares effects to the combined execution watermark.
            // Both publication paths recheck the digests of every other branch.
            // Here only this branch was replaced and must retain its own seq.
            && verified.seq() == op.latest_seq
            && (op.kind == LogKind::Raw || op.history_only || !verified.unresolved),
        MaintenanceError::IndexConflict
    );
    if op.kind == LogKind::Timeline {
        item_reader::invalidate(path);
    }
    fault!(BeforeComplete);
    op.phase = Phase::Completed;
    ensure!(
        files::directories(root, &receipts(root, op.kind), false)?,
        MaintenanceError::InvalidEvidence
    );
    op.write(&receipt_path(root, op.kind, &op.branch_id)?)?;
    fault!(AfterReceipt);
    op.save_decision(root)?;
    if op.index.is_some() && std::fs::remove_file(op.prepared_index(&dir)).is_err() {
        tracing::warn!("acp.log-index-stage-cleanup-failed");
    }
    Ok(op.result(RepairState::Repaired))
}

pub fn resume(target: &LogTarget<'_>) -> Result<RepairResult> {
    resume_with_evidence(target, |cancel| {
        crate::acp::evidence::collect(target.lease, target.kind, cancel)
    })
}

pub(in crate::acp::timeline) fn resume_with_evidence(
    target: &LogTarget<'_>,
    evidence: impl Fn(&AtomicBool) -> Result<RepairEvidence>,
) -> Result<RepairResult> {
    target.validate()?;
    let root = target.root();
    let state = record(root, target.kind)?;
    if !state.as_ref().is_some_and(|r| r.phase == Phase::Pending) {
        return Ok(RepairResult {
            state: RepairState::NoPending,
            history_only: state.as_ref().is_some_and(|r| r.history_only),
            generation: state
                .filter(|r| r.phase == Phase::Completed && r.branch_id == target.branch_id)
                .and_then(|r| r.generation),
        });
    }
    let mut op = state.ok_or(MaintenanceError::InvalidEvidence)?;
    ensure!(
        op.scope_digest == target.scope_digest && op.branch_id == target.branch_id,
        MaintenanceError::InvalidScope
    );
    op.verify_backup(root)
        .context(MaintenanceError::BackupFailed)?;
    let path = scan::log_path(root, op.kind, &op.branch_id)?;
    let current = files::fingerprint(&path)?.ok_or(MaintenanceError::InvalidEvidence)?;
    if current == op.source {
        ensure!(
            op.kind == LogKind::Raw
                || files::fingerprint(&timeline_index_path(&path))? == op.checkpoint,
            MaintenanceError::IndexConflict
        );
        op.phase = Phase::Unpublished;
        op.history_only = op.previous_history_only;
        op.save_decision(root)?;
        return Ok(op.result(RepairState::Unpublished));
    }
    ensure!(
        current.bytes == op.prefix,
        MaintenanceError::InvalidEvidence
    );
    // Independent evidence may have advanced since an interrupted commit.
    // Raw cannot freeze normal business while pending, so only its idle and
    // ownership checks apply. Timeline also needs the same evidence and
    // complete branch set that the user confirmed.
    let observed = evidence(&AtomicBool::new(false))?;
    if op.kind == LogKind::Timeline {
        ensure!(
            observed.digest == op.evidence_digest
                && observed.revision == op.revision
                && observed.side_effect_seq == op.side_effect_seq
                && (!observed.history_only || op.history_only),
            MaintenanceError::RecheckRequired
        );
        verify_branches(root, op.kind, &op.branch_id, &op.dependencies_digest)?;
    }
    finish(root, &path, op)
}
