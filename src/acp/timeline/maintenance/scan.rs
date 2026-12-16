//! Explicit inspection visits every physical record, including obsolete
//! revisions. No suffix-sized buffers, directory walks, or blob hydration.
use super::*;
use crate::acp::branches::{branch_timeline_path, event_branch_id};
use crate::acp::evidence::RepairFacts;
use files::{Content, Source};

pub(super) struct Scan {
    pub source: Source,
    pub checkpoint: Option<Source>,
    pub prefix: Content,
    pub records: u64,
    pub timestamp: Option<String>,
    pub projection: Option<TimelineMaterializedIndex>,
    pub unresolved: bool,
}

impl Scan {
    pub fn seq(&self) -> u64 {
        self.projection
            .as_ref()
            .map_or(0, |index| index.runtime_projection.latest_seq)
    }
}

pub(super) fn check_cancel(cancelled: &AtomicBool) -> Result<()> {
    ensure!(
        !cancelled.load(std::sync::atomic::Ordering::Relaxed),
        MaintenanceError::Cancelled
    );
    Ok(())
}

pub(super) fn log_path(root: &Utf8Path, kind: LogKind, branch: &str) -> Result<Utf8PathBuf> {
    validate_conversation_branch_id(branch).context(MaintenanceError::InvalidScope)?;
    let path = match kind {
        LogKind::Timeline => branch_timeline_path(root, branch),
        LogKind::Raw => {
            ensure!(branch == ROOT_BRANCH_ID, MaintenanceError::InvalidScope);
            root.join("acp.raw.jsonl")
        }
    };
    ensure!(
        files::directories(
            root,
            path.parent().ok_or(MaintenanceError::InvalidScope)?,
            false
        )?,
        MaintenanceError::InvalidScope
    );
    Ok(path)
}

fn checkpoint(
    path: &Utf8Path,
    cancelled: &AtomicBool,
) -> Result<Option<(Source, TimelineMaterializedIndex)>> {
    let Some((mut file, identity)) = files::optional(&timeline_index_path(path))? else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    let mut block = vec![0u8; files::BLOCK];
    loop {
        check_cancel(cancelled)?;
        let size = file.read(&mut block)?;
        if size == 0 {
            break;
        }
        bytes.extend_from_slice(&block[..size]);
    }
    let index: TimelineMaterializedIndex =
        serde_json::from_slice(&bytes).context(MaintenanceError::IndexConflict)?;
    ensure!(
        index.format_version == TIMELINE_INDEX_FORMAT_VERSION && index.generation > 0,
        MaintenanceError::IndexConflict
    );
    let source = Source {
        identity,
        bytes: Content {
            len: bytes.len() as u64,
            digest: files::digest(&bytes),
        },
    };
    Ok(Some((source, index)))
}

// A locator must describe exactly the row selected by replay at the checkpoint
// boundary. Looking up the last revision alone misses corrupted old revisions.
pub(super) fn verify_checkpoint(
    path: &Utf8Path,
    index: &TimelineMaterializedIndex,
    replay: &TimelineMaterializedIndex,
) -> Result<()> {
    ensure!(
        index.covered_offset == replay.covered_offset
            && index.covered_revision == replay.covered_revision
            && index.event_count == replay.event_count
            // A saved projection may have coalesced repeated payloads. It
            // cannot claim an event past the last physical record it covers.
            && index.runtime_projection.latest_seq <= replay.runtime_projection.latest_seq
            && index.item_locators.len() == replay.item_locators.len()
            && index.covered_prefix_fingerprint
                == timeline_prefix_fingerprint(path, index.covered_offset)?
            && index.item_locators.iter().all(|(id, stored)| {
                replay.item_locators.get(id).is_some_and(|expected| {
                    stored.offset == expected.offset
                        && stored.line_length == expected.line_length
                        && stored.revision == expected.revision
                        && stored.fingerprint == expected.fingerprint
                        && stored.seq == expected.seq
                        && stored.ended_seq == expected.ended_seq
                })
            }),
        MaintenanceError::IndexConflict
    );
    Ok(())
}

pub(super) fn unresolved(index: &TimelineMaterializedIndex) -> bool {
    !index.pending_permissions.is_empty()
        || !index.pending_elicitations.is_empty()
        || index.pending_retry_prompt_id.is_some()
        || !index.runtime_projection.active_tool_item_ids.is_empty()
}

// Feed only complete LF-terminated records to the format-specific validator.
// Once the first zero appears no parsing, allocation or seeking is necessary.
fn visit(
    file: &mut File,
    cancelled: &AtomicBool,
    mut visit: impl FnMut(&[u8], u64) -> Result<()>,
) -> Result<(Content, Content, u64)> {
    let mut block = vec![0; files::BLOCK];
    let mut row = Vec::new();
    let mut source = blake3::Hasher::new();
    let mut prefix = blake3::Hasher::new();
    let mut len = 0;
    let mut valid = 0;
    let mut count = 0;
    let mut zeros = false;
    loop {
        check_cancel(cancelled)?;
        let n = file.read(&mut block)?;
        if n == 0 {
            break;
        }
        len += n as u64;
        let bytes = &block[..n];
        source.update(bytes);
        let boundary = if zeros {
            0
        } else {
            bytes.iter().position(|b| *b == 0).unwrap_or(n)
        };
        prefix.update(&bytes[..boundary]);
        for segment in bytes[..boundary].split_inclusive(|b| *b == b'\n') {
            row.extend_from_slice(segment);
            if segment.last() == Some(&b'\n') {
                check_cancel(cancelled)?;
                visit(&row, valid)?;
                valid += row.len() as u64;
                count += 1;
                row.clear();
            }
        }
        if boundary < n {
            ensure!(
                valid != 0 && row.is_empty() && bytes[boundary..].iter().all(|b| *b == 0),
                MaintenanceError::UnsupportedDamage
            );
            zeros = true;
        }
    }
    ensure!(
        count > 0 && row.is_empty(),
        MaintenanceError::UnsupportedDamage
    );
    Ok((
        Content {
            len,
            digest: source.finalize().to_hex().to_string(),
        },
        Content {
            len: valid,
            digest: prefix.finalize().to_hex().to_string(),
        },
        count,
    ))
}

pub(super) fn scan(
    path: &Utf8Path,
    kind: LogKind,
    branch: &str,
    facts: &mut RepairFacts,
    cancelled: &AtomicBool,
) -> Result<Scan> {
    let (mut file, identity) = files::required(path)?;
    let mut timestamp = None;
    if kind == LogKind::Raw {
        let (bytes, prefix, records) = visit(&mut file, cancelled, |row, _| {
            let frame = raw_frame(row)?;
            timestamp = Some(frame.timestamp);
            Ok(())
        })?;
        return Ok(Scan {
            source: Source { identity, bytes },
            prefix,
            records,
            timestamp,
            projection: None,
            checkpoint: None,
            unresolved: false,
        });
    }

    let saved = checkpoint(path, cancelled)?;
    let mut replay = TimelineMaterializedIndex::default();
    if let Some((_, index)) = &saved {
        replay.generation = index.generation;
    }
    let mut reader = RecordReader::new(path, replay.generation);
    let mut previous = None;
    let mut matched = false;
    if let Some((_, index)) = &saved
        && index.covered_offset == 0
    {
        verify_checkpoint(path, index, &replay)?;
        matched = true;
    }
    let mut highest = 0;
    let (bytes, prefix, records) = visit(&mut file, cancelled, |row, offset| {
        let (revision, item, is_patch, event_seq) = std::str::from_utf8(row)
            .ok()
            .and_then(|line| parse_timeline_record_at(line, offset))
            .ok_or(MaintenanceError::UnsupportedDamage)?;
        ensure!(
            !item.id.trim().is_empty()
                && !item.kind.trim().is_empty()
                && !item.timestamp.trim().is_empty()
                && event_branch_id(&item) == branch
                && revision > 0,
            MaintenanceError::UnsupportedDamage
        );
        timestamp = Some(item.timestamp.clone());
        highest = highest.max(event_seq);
        let length = row.len() as u64;
        let record = journal::JournalRecord {
            offset,
            length,
            revision,
            event_seq,
            item,
            is_patch,
        };
        ensure!(
            replay_index_record(&mut replay, record, &mut reader, &mut previous, false, None)?,
            MaintenanceError::InvalidEvidence
        );
        replay.covered_offset = offset + length;
        replay.event_count += 1;
        if let Some((_, index)) = &saved
            && index.covered_offset == replay.covered_offset
        {
            verify_checkpoint(path, index, &replay)?;
            matched = true;
        }
        Ok(())
    })?;
    if let Some((_, index)) = &saved {
        ensure!(
            matched
                && index.covered_offset <= index.observed_length
                && index.observed_length <= prefix.len,
            MaintenanceError::IndexConflict
        );
    }
    replay.observed_length = prefix.len;
    replay.covered_prefix_fingerprint = timeline_prefix_fingerprint(path, prefix.len)?;
    rebuild_runtime_projection(&mut replay);
    rebuild_semantic_blocks(&mut replay);
    // A restored older checkpoint may still match every byte it covers.
    // A completed publication is independent proof of the minimum generation
    // and event watermark for this branch, including after later compaction.
    let floor = publication::published_floor(&timeline_attempt_dir(path), branch)?;
    ensure!(
        replay.generation >= floor.generation && replay.runtime_projection.latest_seq >= floor.seq,
        MaintenanceError::IndexConflict
    );
    for (id, entry) in &replay.item_locators {
        check_cancel(cancelled)?;
        let item = reader
            .read_locator(id, entry)
            .context(MaintenanceError::IndexConflict)?;
        facts.observe(branch, &item);
    }
    let unresolved = unresolved(&replay) || highest > replay.runtime_projection.latest_seq;
    Ok(Scan {
        source: Source { identity, bytes },
        prefix,
        records,
        timestamp,
        projection: Some(replay),
        checkpoint: saved.map(|(source, _)| source),
        unresolved,
    })
}
