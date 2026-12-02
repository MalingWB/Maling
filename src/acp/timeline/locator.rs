use super::*;

#[derive(Debug, thiserror::Error)]
#[error("acp.timeline-index-locator-corrupt")]
pub(super) struct InvalidLocator {
    item_id: String,
    generation: u64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RecordLocation {
    pub(super) offset: u64,
    pub(super) length: u64,
    pub(super) revision: u64,
}

impl From<&TimelineItemLocator> for RecordLocation {
    fn from(locator: &TimelineItemLocator) -> Self {
        Self {
            offset: locator.offset,
            length: locator.line_length,
            revision: locator.revision,
        }
    }
}

impl TimelineItemLocator {
    /// A replayed revision may also read its original body and timing record.
    pub(super) fn read_bytes(&self) -> u64 {
        let Some(placement) = &self.replay_placement else {
            return self.line_length;
        };
        self.line_length
            .saturating_add(placement.source.map_or(0, |source| source.length))
            .saturating_add(placement.timing_source.map_or(0, |source| source.length))
    }
}

/// Some historical patches carry a new start for an existing item. Keep the
/// canonical placement next to its physical locator, without copying its body.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ReplayPlacement {
    source: Option<RecordLocation>,
    seq: u64,
    timestamp: String,
    started_seq: Option<u64>,
    ended_seq: Option<u64>,
    started_at: Option<String>,
    ended_at: Option<String>,
    timing_source: Option<RecordLocation>,
}

impl ReplayPlacement {
    pub(super) fn merge(
        previous: RecordLocation,
        previous_placement: Option<&Self>,
        prior: &AcpUiEvent,
        incoming: AcpUiEvent,
    ) -> (AcpUiEvent, Option<Box<Self>>) {
        let previous_source = previous_placement
            .and_then(|p| p.source)
            .unwrap_or(previous);
        let prior_timing = previous_placement.and_then(|p| p.timing_source);
        let keep_body = crate::acp::events::retains_previous_timeline_payload(prior, &incoming);
        let timing_would_change = incoming.timing != prior.timing;
        let original = Self::from_event(&incoming, None, None);
        let item = merge_timeline_item_revision(prior, incoming);
        let timing_source = if keep_body {
            prior_timing
        } else if timing_would_change && item.timing == prior.timing {
            Some(prior_timing.unwrap_or(previous_source))
        } else {
            None
        };
        if !keep_body && timing_source.is_none() && original.matches(&item) {
            return (item, None);
        }
        let placement =
            Self::from_event(&item, keep_body.then_some(previous_source), timing_source);
        (item, Some(Box::new(placement)))
    }

    fn from_event(
        item: &AcpUiEvent,
        source: Option<RecordLocation>,
        timing_source: Option<RecordLocation>,
    ) -> Self {
        Self {
            source,
            timing_source,
            seq: item.seq,
            timestamp: item.timestamp.clone(),
            started_seq: item.started_seq,
            ended_seq: item.ended_seq,
            started_at: item.started_at.clone(),
            ended_at: item.ended_at.clone(),
        }
    }

    fn matches(&self, item: &AcpUiEvent) -> bool {
        self.seq == item.seq
            && self.timestamp == item.timestamp
            && self.started_seq == item.started_seq
            && self.ended_seq == item.ended_seq
            && self.started_at == item.started_at
            && self.ended_at == item.ended_at
    }

    pub(super) fn bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.timestamp.capacity()
            + self.started_at.as_ref().map_or(0, String::capacity)
            + self.ended_at.as_ref().map_or(0, String::capacity)
    }
}

pub(super) struct RecordReader<'a> {
    path: &'a Utf8Path,
    generation: u64,
    opened: Option<(File, u64)>,
}

impl<'a> RecordReader<'a> {
    pub(super) fn new(path: &'a Utf8Path, generation: u64) -> Self {
        Self {
            path,
            generation,
            opened: None,
        }
    }

    fn read_raw(
        &mut self,
        id: &str,
        offset: u64,
        length: u64,
        revision: u64,
    ) -> Result<AcpUiEvent> {
        let invalid = || InvalidLocator {
            item_id: id.to_owned(),
            generation: self.generation,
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

    pub(super) fn read(
        &mut self,
        id: &str,
        offset: u64,
        length: u64,
        revision: u64,
        placement: Option<&ReplayPlacement>,
    ) -> Result<AcpUiEvent> {
        let mut event = self.read_raw(id, offset, length, revision)?;
        if let Some(p) = placement {
            if let Some(source) = &p.source {
                event = self.read_raw(id, source.offset, source.length, source.revision)?;
            }
            event.seq = p.seq;
            event.timestamp.clone_from(&p.timestamp);
            event.started_seq = p.started_seq;
            event.ended_seq = p.ended_seq;
            event.started_at.clone_from(&p.started_at);
            event.ended_at.clone_from(&p.ended_at);
            if let Some(source) = p.timing_source {
                event.timing = self
                    .read_raw(id, source.offset, source.length, source.revision)?
                    .timing;
            }
        }
        Ok(event)
    }

    pub(super) fn read_locator(
        &mut self,
        id: &str,
        locator: &TimelineItemLocator,
    ) -> Result<AcpUiEvent> {
        self.read(
            id,
            locator.offset,
            locator.line_length,
            locator.revision,
            locator.replay_placement.as_deref(),
        )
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
        let mode = repair_locator_index_unlocked(path, invalid)?;
        item_reader::invalidate(path);
        operation(Some(mode))
    })
}

fn repair_locator_index_unlocked(
    path: &Utf8Path,
    invalid: &InvalidLocator,
) -> Result<TimelineRestoreMode> {
    let id = &invalid.item_id;
    // A resident reader can predate either a repair or the loss of the sidecar.
    let checkpoint = read_timeline_checkpoint(&timeline_index_path(path))?;
    if let Some(index) = &checkpoint
        && index.format_version == TIMELINE_INDEX_FORMAT_VERSION
        && index.covered_offset == journal_len(path)?
        && timeline_prefix_fingerprint(path, index.covered_offset)?
            == index.covered_prefix_fingerprint
    {
        let Some(locator) = index.item_locators.get(id) else {
            return Ok(TimelineRestoreMode::IndexHit);
        };
        match RecordReader::new(path, index.generation).read_locator(id, locator) {
            Ok(_) => return Ok(TimelineRestoreMode::IndexHit),
            Err(error) if error.is::<InvalidLocator>() => {}
            Err(error) => return Err(error),
        }
    }
    let generation = checkpoint.map_or(invalid.generation, |index| index.generation);
    rebuild_checkpoint_unlocked(path, generation)?;
    tracing::warn!(target: "gold_band::timeline_index", %path, item_id = id, generation, "rebuilt ACP index after invalid locator");
    Ok(TimelineRestoreMode::FullRebuild)
}
