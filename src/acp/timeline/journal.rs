use super::*;

#[cfg(test)]
thread_local! {
    pub(super) static FULL_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[derive(Debug, Clone, Copy, Serialize, thiserror::Error)]
#[serde(tag = "code", rename = "acp.timeline-record-corrupt")]
#[error("acp.timeline-record-corrupt")]
pub struct TimelineRecordCorruption {
    pub offset: u64,
    pub count: usize,
}

/// Visits canonical records in journal order and returns the verified byte
/// boundary. A missing journal represents an empty branch. An interrupted
/// final record is outside the verified boundary.
pub(crate) fn visit_verified_timeline_records_unlocked(
    path: &Utf8Path,
    visit: impl FnMut(u64, AcpUiEvent, bool),
) -> Result<u64> {
    visit_verified_records(path, visit).map(|(offset, _)| offset)
}

pub(super) fn visit_verified_records(
    path: &Utf8Path,
    mut visit: impl FnMut(u64, AcpUiEvent, bool),
) -> Result<(u64, u64)> {
    let mut reader = match JournalReader::open(path, 0) {
        Ok(reader) => reader,
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|cause| cause.kind() == std::io::ErrorKind::NotFound) =>
        {
            return Ok((0, 0));
        }
        Err(error) => return Err(error),
    };
    let mut highest = 0;
    while let Some(record) = reader.next_record()? {
        highest = highest.max(record.event_seq);
        visit(record.revision, record.item, record.is_patch);
    }
    Ok((reader.offset, highest))
}

/// Older checkpoints may have included an unterminated fragment in their
/// fingerprint. Validate only that last record, even if a newer revision
/// elsewhere in the journal means it has no current locator.
pub(super) fn prefix_ends_with_record(
    path: &Utf8Path,
    end: u64,
    bytes_left: &mut u64,
) -> Result<bool> {
    let mut file = File::open(path)?;
    let mut start = end;
    let mut block = [0; 4096];
    while start != 0 {
        let len = start.min(block.len() as u64).min(*bytes_left) as usize;
        if len == 0 {
            return Ok(false);
        }
        *bytes_left -= len as u64;
        start -= len as u64;
        file.seek(SeekFrom::Start(start))?;
        file.read_exact(&mut block[..len])?;
        if let Some(newline) = block[..len].iter().rposition(|&b| b == b'\n') {
            start += newline as u64 + 1;
            break;
        }
    }
    if !take_read_bytes(bytes_left, end - start) {
        return Ok(false);
    }
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.take(end - start).read_to_end(&mut bytes)?;
    Ok(std::str::from_utf8(&bytes)
        .ok()
        .and_then(parse_timeline_record)
        .is_some())
}

pub(super) struct JournalRecord {
    pub(super) offset: u64,
    pub(super) length: u64,
    pub(super) revision: u64,
    pub(super) event_seq: u64,
    pub(super) item: AcpUiEvent,
    pub(super) is_patch: bool,
}

pub(super) fn is_interrupted_row(bytes: &[u8]) -> bool {
    !bytes.contains(&0)
        && std::str::from_utf8(bytes)
            .err()
            .is_none_or(|error| error.error_len().is_none())
        && serde_json::from_slice::<Value>(bytes).is_err_and(|error| error.is_eof())
}

/// Advances over each complete physical row, including a corrupt row reported
/// to the caller. An interrupted final row stays at its original offset.
pub(super) struct JournalReader<'a> {
    path: &'a Utf8Path,
    reader: BufReader<File>,
    line: Vec<u8>,
    pub(super) offset: u64,
}

impl<'a> JournalReader<'a> {
    pub(super) fn open(path: &'a Utf8Path, offset: u64) -> Result<Self> {
        let mut file = File::open(path)?;
        #[cfg(test)]
        if offset == 0 {
            FULL_READS.set(FULL_READS.get() + 1);
        }
        if offset != 0 {
            file.seek(SeekFrom::Start(offset))?;
        }
        Ok(Self {
            path,
            reader: BufReader::new(file),
            line: Vec::new(),
            offset,
        })
    }

    pub(super) fn next_record(&mut self) -> Result<Option<JournalRecord>> {
        loop {
            self.line.clear();
            let length = self.reader.read_until(b'\n', &mut self.line)? as u64;
            if length == 0 {
                return Ok(None);
            }
            let terminated = self.line.last() == Some(&b'\n');
            let text = std::str::from_utf8(&self.line);
            if text.is_ok_and(|line| line.trim().is_empty()) {
                if !terminated {
                    return Ok(None);
                }
                self.offset += length;
                continue;
            }
            let offset = self.offset;
            if let Some((revision, item, is_patch, event_seq)) = text
                .ok()
                .and_then(|line| parse_timeline_record_at(line, offset))
            {
                self.offset += length;
                return Ok(Some(JournalRecord {
                    offset,
                    length,
                    revision,
                    event_seq,
                    item,
                    is_patch,
                }));
            }
            // A complete but unrecognized JSON value is a bad historical record even
            // without LF. Only a parse stopped by EOF may be completed by the writer.
            if !terminated && is_interrupted_row(&self.line) {
                return Ok(None);
            }
            self.offset += length;
            let error = TimelineRecordCorruption { offset, count: 1 };
            tracing::warn!(target: "gold_band::timeline_index", path = %self.path, offset = error.offset, "invalid canonical ACP timeline record");
            return Err(error.into());
        }
    }
}
