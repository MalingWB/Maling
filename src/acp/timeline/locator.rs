use super::*;

#[derive(Debug, thiserror::Error)]
#[error("acp.timeline-index-locator-corrupt")]
struct InvalidLocator {
    item_id: String,
}

#[derive(Debug, thiserror::Error)]
#[error("acp.timeline-record-corrupt")]
pub(super) struct InvalidTimelineRecord {
    pub(super) offset: u64,
}

pub(super) struct RecordReader<'a> {
    path: &'a Utf8Path,
    opened: Option<(File, u64)>,
}

impl<'a> RecordReader<'a> {
    pub(super) fn new(path: &'a Utf8Path) -> Self {
        Self { path, opened: None }
    }

    pub(super) fn read(
        &mut self,
        id: &str,
        offset: u64,
        length: u64,
        revision: u64,
    ) -> Result<AcpUiEvent> {
        let invalid = || InvalidLocator {
            item_id: id.to_owned(),
        };
        let (file, file_len) = match &mut self.opened {
            Some(opened) => opened,
            slot @ None => {
                let file = File::open(self.path)?;
                let len = file.metadata()?.len();
                slot.insert((file, len))
            }
        };
        if offset.checked_add(length).is_none_or(|end| end > *file_len) {
            return Err(invalid().into());
        }
        file.seek(SeekFrom::Start(offset))?;
        let mut bytes = vec![0; usize::try_from(length).map_err(|_| invalid())?];
        if let Err(error) = file.read_exact(&mut bytes) {
            if error.kind() == std::io::ErrorKind::UnexpectedEof {
                return Err(invalid().into());
            }
            return Err(error.into());
        }
        let (actual_revision, event, _) = std::str::from_utf8(&bytes)
            .ok()
            .and_then(parse_timeline_record)
            .ok_or_else(invalid)?;
        if event.id != id || actual_revision != revision {
            return Err(invalid().into());
        }
        Ok(event)
    }

    pub(super) fn read_locator(
        &mut self,
        id: &str,
        locator: &TimelineItemLocator,
    ) -> Result<AcpUiEvent> {
        self.read(id, locator.offset, locator.line_length, locator.revision)
    }
}

/// All locator reads in an operation must precede its durable mutations, so only
/// an invalid derived location can request a single retry. I/O errors propagate.
pub(super) fn with_locator_recovery<T>(
    path: &Utf8Path,
    mut operation: impl FnMut(Option<TimelineRestoreMode>) -> Result<T>,
) -> Result<T> {
    with_jsonl_file_lock(path, || {
        let error = match operation(None) {
            Ok(value) => return Ok(value),
            Err(error) => error,
        };
        let Some(invalid) = error.downcast_ref::<InvalidLocator>() else {
            return Err(error);
        };
        let mode = repair_locator_index_unlocked(path, &invalid.item_id)?;
        item_reader::invalidate(path);
        operation(Some(mode))
    })
}

fn repair_locator_index_unlocked(path: &Utf8Path, id: &str) -> Result<TimelineRestoreMode> {
    // A resident reader can predate another reader's repair. Check that checkpoint
    // directly: ordinary index migration may compact the journal, whereas repairing
    // a derived offset must preserve every original byte and revision.
    let index: TimelineMaterializedIndex = crate::storage::read_json(&timeline_index_path(path))?;
    if index.format_version == TIMELINE_INDEX_FORMAT_VERSION
        && index.covered_offset == timeline_file_len(path)
        && timeline_prefix_fingerprint(path, index.covered_offset)?
            == index.covered_prefix_fingerprint
    {
        let Some(locator) = index.item_locators.get(id) else {
            return Ok(TimelineRestoreMode::IndexHit);
        };
        match RecordReader::new(path).read_locator(id, locator) {
            Ok(_) => return Ok(TimelineRestoreMode::IndexHit),
            Err(error) if error.is::<InvalidLocator>() => {}
            Err(error) => return Err(error),
        }
    }
    let generation = index.generation;
    drop(index);
    let (mut rebuilt, _) = rebuild_index_unlocked(path)?;
    if !rebuilt.item_locators.contains_key(id) {
        return Err(InvalidLocator {
            item_id: id.to_owned(),
        }
        .into());
    }
    rebuilt.generation = generation;
    persist_index_unlocked(path, &rebuilt)?;
    tracing::warn!(target: "gold_band::timeline_index", %path, item_id = id, generation, "rebuilt ACP index after invalid locator");
    Ok(TimelineRestoreMode::FullRebuild)
}
