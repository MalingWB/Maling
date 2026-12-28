//! Structured document snapshots: tables (CSV/TSV/XLSX) and paged bytes for PDF/DOCX viewers.
//!
//! Routing is explicit (extension + signature) and happens only when a file is opened; the tree
//! and search never parse content. Tables follow `data-loading`: the snapshot carries the sheet
//! summaries and the first page only, and later pages are read through `read_table_page` with a
//! stable `(sheet, offset)` cursor. Documents hand the WebView a size-bounded preview grant; the
//! bytes are fetched by pdf.js / docx-preview, never inlined into the snapshot.

use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

use calamine::{DataRef, Reader, Xlsx};
use serde::Deserialize;

use super::models::{
    ExternalFileAccessGrantVm, FileRevisionVm, TableCellVm, TablePageVm, TableSheetSummaryVm,
    TableSnapshotVm, WorkspaceFileDocumentFormat, WorkspaceFileLocatorVm, WorkspaceFileSnapshotVm,
};
use super::paths::ResolvedWorkspaceRoot;
use super::runtime::WorkspaceFileRuntime;
#[cfg(test)]
use super::service::revision_for_path;
use super::service::revision_for_path_with;
use crate::commands::{CommandErrorVm, CommandResult};

const MIB: u64 = 1024 * 1024;
/// Largest XLSX opened through calamine (decompression ratio is attacker-controlled).
pub(crate) const XLSX_MAX_BYTES: u64 = 50 * MIB;
/// Largest declared uncompressed size of an XLSX package (zip-bomb guard, read from the central directory).
pub(crate) const XLSX_MAX_UNCOMPRESSED_BYTES: u64 = 512 * MIB;
const PDF_SIGNATURE: &[u8] = b"%PDF-";
const OLE_SIGNATURE: &[u8] = &[0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1];

// Conservative projection budget, not compressed bytes: include object/array and JSON overhead,
// and allow up to six JSON bytes per string byte (escaped controls). Also bounds UTF-16 in the UI.
const PAGE_BASE_BYTES: usize = 128;
const PAGE_SLOT_BYTES: usize = 64;
const TABLE_TOO_LARGE: &str = "workspace-file.table-too-large";
fn string_bytes(text: &str) -> usize {
    text.len().saturating_mul(6)
}
fn page_budget(root: &ResolvedWorkspaceRoot) -> usize {
    root.config.content_cache_max_bytes.min(XLSX_MAX_BYTES) as usize
}
fn too_large() -> CommandErrorVm {
    CommandErrorVm::new(TABLE_TOO_LARGE, serde_json::json!({}))
}

/// Explicit format routing by extension, cross-checked against the content signature.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RoutedFormat {
    Csv { delimiter: u8 },
    Xlsx,
    Pdf,
    Docx,
}

pub(crate) fn route(path: &Path, prefix: &[u8]) -> Option<RoutedFormat> {
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase())?;
    match extension.as_str() {
        "csv" => Some(RoutedFormat::Csv { delimiter: b',' }),
        "tsv" => Some(RoutedFormat::Csv { delimiter: b'\t' }),
        // An encrypted OOXML package is an OLE container, not a zip: route it so the snapshot can
        // report `document-encrypted` instead of a generic format failure.
        "xlsx" => {
            if starts_with(prefix, XLSX_ZIP_SIGNATURE) || starts_with(prefix, OLE_SIGNATURE) {
                Some(RoutedFormat::Xlsx)
            } else {
                None
            }
        }
        "pdf" => starts_with(prefix, PDF_SIGNATURE).then_some(RoutedFormat::Pdf),
        // An encrypted OOXML package is an OLE container, not a zip: route it so the viewer can say so.
        "docx" => {
            if starts_with(prefix, XLSX_ZIP_SIGNATURE) || starts_with(prefix, OLE_SIGNATURE) {
                Some(RoutedFormat::Docx)
            } else {
                None
            }
        }
        _ => None,
    }
}

const XLSX_ZIP_SIGNATURE: &[u8] = &[0x50, 0x4b, 0x03, 0x04];

fn starts_with(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.len() >= needle.len() && &haystack[..needle.len()] == needle
}

fn unsupported(
    locator: WorkspaceFileLocatorVm,
    name: String,
    revision: FileRevisionVm,
    mime_type: Option<String>,
    code: &str,
    grant: Option<ExternalFileAccessGrantVm>,
) -> CommandResult<WorkspaceFileSnapshotVm> {
    Ok(WorkspaceFileSnapshotVm::Unsupported {
        locator,
        name,
        revision,
        mime_type,
        limitation_code: code.to_string(),
        external_access_grant: grant,
    })
}

/// Snapshot for a routed table or document. Every branch returns a structured snapshot; only I/O
/// failures surface as command errors.
pub(crate) fn structured_snapshot(
    root: &ResolvedWorkspaceRoot,
    runtime: &WorkspaceFileRuntime,
    path: &Path,
    metadata_len: u64,
    locator: WorkspaceFileLocatorVm,
    name: String,
    prefix: &[u8],
    format: RoutedFormat,
    external_access_grant: Option<ExternalFileAccessGrantVm>,
) -> CommandResult<WorkspaceFileSnapshotVm> {
    let (revision, csv_probe) = revision_and_encoding_probe(
        path,
        matches!(format, RoutedFormat::Csv { .. }) && metadata_len <= root.config.table_max_bytes,
    )?;
    match format {
        RoutedFormat::Csv { delimiter } => {
            let mime = if delimiter == b'\t' {
                "text/tab-separated-values"
            } else {
                "text/csv"
            };
            if metadata_len > root.config.table_max_bytes {
                return unsupported(
                    locator,
                    name,
                    revision,
                    Some(mime.into()),
                    "workspace-file.table-too-large",
                    external_access_grant,
                );
            }
            let table = match csv_snapshot_encoded(
                path,
                delimiter,
                root.config.table_page_rows as u64,
                csv_probe.expect("CSV probe").encoding()?,
                page_budget(root),
            ) {
                Ok(table) => table,
                Err(error) if error.code == TABLE_TOO_LARGE => {
                    return unsupported(
                        locator,
                        name,
                        revision,
                        Some(mime.into()),
                        TABLE_TOO_LARGE,
                        external_access_grant,
                    );
                }
                Err(error) => return Err(error),
            };
            Ok(WorkspaceFileSnapshotVm::Table {
                locator,
                name,
                revision,
                mime_type: mime.into(),
                table,
                external_access_grant,
            })
        }
        RoutedFormat::Xlsx => {
            if metadata_len > root.config.table_max_bytes.min(XLSX_MAX_BYTES) {
                return unsupported(
                    locator,
                    name,
                    revision,
                    Some(XLSX_MIME.to_string()),
                    "workspace-file.table-too-large",
                    external_access_grant,
                );
            }
            if starts_with(prefix, OLE_SIGNATURE) {
                return unsupported(
                    locator,
                    name,
                    revision,
                    Some(XLSX_MIME.to_string()),
                    "workspace-file.document-encrypted",
                    external_access_grant,
                );
            }
            if xlsx_declared_uncompressed_bytes(path) > XLSX_MAX_UNCOMPRESSED_BYTES {
                return unsupported(
                    locator,
                    name,
                    revision,
                    Some(XLSX_MIME.to_string()),
                    "workspace-file.table-too-large",
                    external_access_grant,
                );
            }
            match xlsx_snapshot(path, root.config.table_page_rows as u64, page_budget(root)) {
                Ok(table) => Ok(WorkspaceFileSnapshotVm::Table {
                    locator,
                    name,
                    revision,
                    mime_type: XLSX_MIME.to_string(),
                    table,
                    external_access_grant,
                }),
                Err(code) => unsupported(
                    locator,
                    name,
                    revision,
                    Some(XLSX_MIME.to_string()),
                    &code,
                    external_access_grant,
                ),
            }
        }
        RoutedFormat::Pdf | RoutedFormat::Docx => {
            let format = match format {
                RoutedFormat::Pdf => WorkspaceFileDocumentFormat::Pdf,
                _ => WorkspaceFileDocumentFormat::Docx,
            };
            if metadata_len > root.config.document_max_bytes {
                return unsupported(
                    locator,
                    name,
                    revision,
                    Some(format.mime_type().to_string()),
                    "workspace-file.too-large",
                    external_access_grant,
                );
            }
            let encrypted = match format {
                WorkspaceFileDocumentFormat::Pdf => pdf_is_encrypted(path, metadata_len),
                WorkspaceFileDocumentFormat::Docx => starts_with(prefix, OLE_SIGNATURE),
            };
            if encrypted {
                return unsupported(
                    locator,
                    name,
                    revision,
                    Some(format.mime_type().to_string()),
                    "workspace-file.document-encrypted",
                    external_access_grant,
                );
            }
            let preview_grant = runtime.issue_preview(
                root.project_id.clone(),
                path.to_path_buf(),
                revision.clone(),
                format.mime_type().to_string(),
                root.config.preview_token_ttl_seconds,
            )?;
            Ok(WorkspaceFileSnapshotVm::Document {
                locator,
                name,
                revision,
                format,
                mime_type: format.mime_type().to_string(),
                byte_length: metadata_len,
                preview_grant,
                external_access_grant,
            })
        }
    }
}

const XLSX_MIME: &str = "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet";

/// Reads one page of a sheet. The cursor is `(sheet, offset)` over the file revision the
/// WebView is displaying: a file that changed on disk fails with `changed-on-disk` instead of
/// mixing rows from two versions. Pages are re-read from the start of the file (csv/xlsx
/// streaming); workbook metadata and shared strings are additional to the returned page.
pub(crate) fn read_table_page(
    root: &ResolvedWorkspaceRoot,
    path: &Path,
    sheet: Option<&str>,
    offset: u64,
    limit: Option<u64>,
    expected_revision: Option<&FileRevisionVm>,
) -> CommandResult<TablePageVm> {
    let limit = limit
        .unwrap_or(root.config.table_page_rows as u64)
        .clamp(1, 5_000);
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase())
        .unwrap_or_default();
    let metadata =
        std::fs::metadata(path).map_err(|io| super::paths::io_path_error(io, path, "read"))?;
    let xlsx = extension == "xlsx";
    let max_bytes = if xlsx {
        root.config.table_max_bytes.min(XLSX_MAX_BYTES)
    } else {
        root.config.table_max_bytes
    };
    if metadata.len() > max_bytes {
        return Err(CommandErrorVm::new(
            "workspace-file.table-too-large",
            serde_json::json!({ "path": path.to_string_lossy() }),
        ));
    }
    let (revision, csv_probe) =
        revision_and_encoding_probe(path, matches!(extension.as_str(), "csv" | "tsv"))?;
    if let Some(expected) = expected_revision
        && &revision != expected
    {
        return Err(CommandErrorVm::new(
            "workspace-file.changed-on-disk",
            serde_json::json!({
                "path": path.to_string_lossy(),
                "expectedRevision": expected,
                "actualRevision": revision,
            }),
        ));
    }
    match extension.as_str() {
        "csv" | "tsv" => {
            let delimiter = if extension == "tsv" { b'\t' } else { b',' };
            let mut page = csv_page_encoded(
                path,
                delimiter,
                offset,
                limit,
                csv_probe.expect("CSV probe").encoding()?,
                page_budget(root),
            )?;
            page.total_rows = None;
            Ok(page)
        }
        "xlsx" => {
            if xlsx_declared_uncompressed_bytes(path) > XLSX_MAX_UNCOMPRESSED_BYTES {
                return Err(CommandErrorVm::new(
                    "workspace-file.table-too-large",
                    serde_json::json!({ "path": path.to_string_lossy() }),
                ));
            }
            xlsx_page(path, sheet, offset, limit, page_budget(root))
        }
        _ => Err(CommandErrorVm::new(
            "workspace-file.format-unsupported",
            serde_json::json!({ "path": path.to_string_lossy() }),
        )),
    }
}

// --- CSV / TSV ------------------------------------------------------------------

const DECODE_CHUNK_BYTES: usize = 64 * 1024;
type TableEncoding = (&'static encoding_rs::Encoding, usize);

struct CsvProbe {
    detector: chardetng::EncodingDetector,
    prefix: Vec<u8>,
    all_ascii: bool,
}
impl CsvProbe {
    fn new() -> Self {
        Self {
            detector: chardetng::EncodingDetector::new(),
            prefix: Vec::new(),
            all_ascii: true,
        }
    }
    fn feed(&mut self, bytes: &[u8]) {
        let take = (DECODE_CHUNK_BYTES - self.prefix.len()).min(bytes.len());
        self.prefix.extend_from_slice(&bytes[..take]);
        self.all_ascii &= bytes.is_ascii();
        self.detector.feed(bytes, false);
    }
    fn encoding(mut self) -> CommandResult<TableEncoding> {
        use encoding_rs::{Encoding, GB18030, GBK, UTF_8, WINDOWS_1252};
        let unsupported =
            || CommandErrorVm::new("workspace-file.encoding-unsupported", serde_json::json!({}));
        self.detector.feed(b"", true);
        let (encoding, bom) = Encoding::for_bom(&self.prefix).unwrap_or_else(|| {
            (
                if self.all_ascii {
                    UTF_8
                } else {
                    self.detector.guess(None, true)
                },
                0,
            )
        });
        if encoding == UTF_8 {
            return Ok((encoding, bom));
        }
        let chinese = encoding == GBK || encoding == GB18030;
        if bom == 0
            && ((!chinese && encoding != WINDOWS_1252)
                || super::service::looks_like_binary(&self.prefix))
        {
            return Err(unsupported());
        }
        let mut sample = String::with_capacity(self.prefix.len() * 3 + 4);
        let (_, _, replaced) = encoding
            .new_decoder_without_bom_handling()
            .decode_to_string(&self.prefix[bom..], &mut sample, false);
        if replaced
            || super::service::has_text_controls(&sample)
            || (bom == 0
                && (sample.contains(char::REPLACEMENT_CHARACTER)
                    || !super::service::looks_like_legacy_text(&sample, chinese)))
        {
            return Err(unsupported());
        }
        Ok((encoding, bom))
    }
}

// Character-set detection sees the full input on the existing version-hash pass, not just
// the current page (an ASCII-only prefix does not establish UTF-8).
fn revision_and_encoding_probe(
    path: &Path,
    csv: bool,
) -> CommandResult<(FileRevisionVm, Option<CsvProbe>)> {
    let mut probe = csv.then(CsvProbe::new);
    let revision = revision_for_path_with(path, |chunk| {
        if let Some(probe) = &mut probe {
            probe.feed(chunk);
        }
    })?;
    Ok((revision, probe))
}

/// Wraps a byte source and decodes it to UTF-8 incrementally so a page read never holds the
/// whole file in memory. The decoder is `encoding_rs`' own incremental decoder; this wrapper
/// only routes bytes through it and tracks the two things the table gates need: the decoded
/// UTF-8 window and whether any malformed sequence was replaced. Malformed input is remembered,
/// not silently accepted: the table reader turns it into `encoding-unsupported` at the record
/// that hits it, preserving the non-decodable-content gate of the whole-file reader.
struct DecodingReader<R: Read> {
    source: R,
    decoder: encoding_rs::Decoder,
    /// Reused source chunk: bytes not yet fed to the decoder start at `input_pos`.
    input: Vec<u8>,
    input_pos: usize,
    /// Decoded output not yet consumed by the reader, starting at `out_pos`. `decode_to_string`
    /// appends into the String's spare capacity, so chunks never reallocate or copy.
    output: String,
    out_pos: usize,
    malformed: bool,
    /// The source returned EOF; the next decoder call must be the final one.
    source_eof: bool,
    /// The final decoder call ran (a finished decoder must not be called again).
    finished: bool,
}

impl<R: Read> DecodingReader<R> {
    fn new(source: R, encoding: &'static encoding_rs::Encoding) -> Self {
        Self {
            source,
            decoder: encoding.new_decoder_without_bom_handling(),
            input: Vec::new(),
            input_pos: 0,
            output: String::with_capacity(DECODE_CHUNK_BYTES * 3 + 4),
            out_pos: 0,
            malformed: false,
            source_eof: false,
            finished: false,
        }
    }

    /// Feeds input to the decoder until at least one unread output byte exists or the stream
    /// ends. One call per source chunk; `decode_to_string` appends to `output`'s spare capacity.
    fn fill(&mut self) -> CommandResult<()> {
        if self.finished {
            return Ok(());
        }
        while self.out_pos >= self.output.len() {
            // The previous window is fully consumed; start a fresh one in the same allocation.
            self.output.clear();
            self.out_pos = 0;
            if self.input_pos >= self.input.len() && !self.source_eof {
                self.input.resize(DECODE_CHUNK_BYTES, 0);
                let read = read_up_to(&mut self.source, &mut self.input)?;
                self.input.truncate(read);
                self.input_pos = 0;
                self.source_eof = read < DECODE_CHUNK_BYTES;
            }
            if self.source_eof && self.input_pos >= self.input.len() {
                // Flush a pending partial sequence, if any: a truncated final multi-byte
                // sequence becomes malformed here instead of silently disappearing.
                let (_result, _read, replaced) =
                    self.decoder.decode_to_string(&[], &mut self.output, true);
                if replaced {
                    self.malformed = true;
                }
                self.finished = true;
                return Ok(());
            }
            let remaining = &self.input[self.input_pos..];
            let (_result, read, replaced) =
                self.decoder
                    .decode_to_string(remaining, &mut self.output, false);
            debug_assert!(read != 0 || !self.output.is_empty());
            if replaced {
                self.malformed = true;
            }
            self.input_pos += read;
        }
        Ok(())
    }
}

impl<R: Read> Read for DecodingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.out_pos >= self.output.len() {
            self.fill()
                .map_err(|error| std::io::Error::other(error.code.clone()))?;
            if self.out_pos >= self.output.len() {
                return Ok(0); // EOF
            }
        }
        let available = &self.output.as_bytes()[self.out_pos..];
        let count = buf.len().min(available.len());
        buf[..count].copy_from_slice(&available[..count]);
        self.out_pos += count;
        Ok(count)
    }
}

/// Reads until the buffer is full or the source ends; `Interrupted` retries like `Read::read_exact`.
fn read_up_to<R: Read>(source: &mut R, buf: &mut [u8]) -> CommandResult<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match source.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(read) => filled += read,
            Err(io) if io.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(io) => {
                return Err(CommandErrorVm::new(
                    "workspace-file.read-failed",
                    serde_json::json!({ "io": io.to_string() }),
                ));
            }
        }
    }
    Ok(filled)
}

fn csv_reader(
    path: &Path,
    delimiter: u8,
    (encoding, bom): TableEncoding,
) -> CommandResult<csv::Reader<DecodingReader<File>>> {
    use std::io::{Seek, SeekFrom};
    let mut file = File::open(path).map_err(|io| super::paths::io_path_error(io, path, "read"))?;
    if bom != 0 {
        file.seek(SeekFrom::Start(bom as u64))
            .map_err(|io| super::paths::io_path_error(io, path, "read"))?;
    }
    let decoding = DecodingReader::new(file, encoding);
    let mut builder = csv::ReaderBuilder::new();
    builder
        .has_headers(false)
        .flexible(true)
        .delimiter(delimiter);
    Ok(builder.from_reader(decoding))
}

#[cfg(test)]
fn csv_snapshot(path: &Path, delimiter: u8, page_rows: u64) -> CommandResult<TableSnapshotVm> {
    let (_, probe) = revision_and_encoding_probe(path, true)?;
    csv_snapshot_encoded(
        path,
        delimiter,
        page_rows,
        probe.unwrap().encoding()?,
        XLSX_MAX_BYTES as usize,
    )
}
fn csv_snapshot_encoded(
    path: &Path,
    delimiter: u8,
    page_rows: u64,
    encoding: TableEncoding,
    budget: usize,
) -> CommandResult<TableSnapshotVm> {
    let page = csv_page_encoded(path, delimiter, 0, page_rows, encoding, budget)?;
    Ok(TableSnapshotVm {
        sheets: vec![TableSheetSummaryVm {
            name: String::new(),
            columns: page.columns.clone(),
            row_count: None,
            truncated: false,
        }],
        active_sheet: String::new(),
        columns: page.columns.clone(),
        rows: page.rows,
        offset: 0,
        total_rows: None,
        truncated: page.truncated,
    })
}

/// Pages over the data rows of a CSV/TSV. The first record is the header when any of its fields
/// is not a plain number/bool; otherwise every record is data and columns get spreadsheet labels.
/// Offsets count data rows, so the cursor is stable whether or not a header exists. The file is
/// streamed (never fully buffered) and a page past the last row returns empty rows and columns.
#[cfg(test)]
fn csv_page(path: &Path, delimiter: u8, offset: u64, limit: u64) -> CommandResult<TablePageVm> {
    let (_, probe) = revision_and_encoding_probe(path, true)?;
    csv_page_encoded(
        path,
        delimiter,
        offset,
        limit,
        probe.unwrap().encoding()?,
        XLSX_MAX_BYTES as usize,
    )
}
fn csv_page_encoded(
    path: &Path,
    delimiter: u8,
    offset: u64,
    limit: u64,
    encoding: TableEncoding,
    budget: usize,
) -> CommandResult<TablePageVm> {
    let mut reader = csv_reader(path, delimiter, encoding)?;
    let read_record = |reader: &mut csv::Reader<DecodingReader<File>>,
                       record: &mut csv::StringRecord|
     -> CommandResult<bool> {
        let result = reader.read_record(record);
        if reader.get_ref().malformed {
            // The streaming decoder replaced bytes (now or earlier in the stream): same gate
            // as the whole-file reader — the page fails instead of showing mojibake.
            return Err(CommandErrorVm::new(
                "workspace-file.encoding-unsupported",
                serde_json::json!({}),
            ));
        }
        match result {
            Ok(read) => Ok(read),
            Err(error) => {
                if error.is_io_error() {
                    // The streaming reader surfaces disk failures mid-page as read errors.
                    Err(CommandErrorVm::new(
                        "workspace-file.read-failed",
                        serde_json::json!({ "io": error.to_string() }),
                    ))
                } else {
                    Err(CommandErrorVm::new(
                        "workspace-file.table-invalid",
                        serde_json::json!({}),
                    ))
                }
            }
        }
    };
    let mut record = csv::StringRecord::new();
    let mut have_record = read_record(&mut reader, &mut record)?;
    let has_header = have_record && record.iter().any(|field| cell_is_text(&csv_cell(field)));
    let mut width = 0;
    let mut used = PAGE_BASE_BYTES;
    if used > budget {
        return Err(too_large());
    }
    let header = if has_header {
        // The first snapshot also carries the single sheet's column summary.
        let labels = record
            .iter()
            .map(|f| PAGE_SLOT_BYTES + string_bytes(f.trim()))
            .sum::<usize>();
        used = used.saturating_add(labels.saturating_mul(2));
        if used > budget {
            return Err(too_large());
        }
        let fields = record
            .iter()
            .map(|f| f.trim().to_owned())
            .collect::<Vec<_>>();
        have_record = read_record(&mut reader, &mut record)?;
        Some(normalise_columns(&fields))
    } else {
        None
    };
    let mut rows = Vec::new();
    let mut skipped = 0;
    let mut truncated = false;
    while have_record {
        let next_width = width.max(record.len());
        let extra_labels = if has_header {
            0
        } else {
            (next_width - width) * 2 * PAGE_SLOT_BYTES
        };
        if skipped < offset {
            used = used.saturating_add(extra_labels);
            if used > budget {
                return Err(too_large());
            }
            skipped += 1;
        } else {
            if rows.len() as u64 >= limit {
                truncated = true;
                break;
            }
            let row_bytes = PAGE_SLOT_BYTES
                + record
                    .iter()
                    .map(|f| PAGE_SLOT_BYTES + string_bytes(f))
                    .sum::<usize>();
            let next_bytes = used.saturating_add(extra_labels).saturating_add(row_bytes);
            if next_bytes > budget {
                if rows.is_empty() {
                    return Err(too_large());
                }
                truncated = true;
                break;
            }
            used = next_bytes;
            rows.push(record.iter().map(csv_cell).collect());
        }
        width = next_width;
        have_record = read_record(&mut reader, &mut record)?;
    }
    let columns = if rows.is_empty() && skipped < offset {
        Vec::new()
    } else {
        header.unwrap_or_else(|| (0..width.max(1)).map(spreadsheet_column).collect())
    };
    Ok(TablePageVm {
        sheet: String::new(),
        columns,
        rows,
        offset,
        total_rows: None,
        truncated,
    })
}

fn cell_is_text(cell: &TableCellVm) -> bool {
    matches!(cell, TableCellVm::Text { value } if !value.trim().is_empty())
}

pub(crate) fn normalise_columns(header: &[String]) -> Vec<String> {
    if header.iter().any(|field| !field.trim().is_empty()) {
        return header
            .iter()
            .enumerate()
            .map(|(index, field)| {
                let trimmed = field.trim();
                if trimmed.is_empty() {
                    spreadsheet_column(index)
                } else {
                    trimmed.to_string()
                }
            })
            .collect();
    }
    (0..header.len().max(1)).map(spreadsheet_column).collect()
}

fn spreadsheet_column(index: usize) -> String {
    let mut index = index;
    let mut label = String::new();
    loop {
        label.insert(0, (b'A' + (index % 26) as u8) as char);
        if index < 26 {
            break;
        }
        index = index / 26 - 1;
    }
    label
}

/// CSV has no types on disk: integers, floats and booleans are recognised so the grid can align
/// numbers to the right; everything else stays text. `raw` keeps the field exactly as written so
/// the viewer shows the file's text (leading zeros, full precision), never a reformatted number.
pub(crate) fn csv_cell(field: &str) -> TableCellVm {
    let trimmed = field.trim();
    if trimmed.is_empty() {
        return TableCellVm::Empty;
    }
    if trimmed.eq_ignore_ascii_case("true") {
        return TableCellVm::Bool { value: true };
    }
    if trimmed.eq_ignore_ascii_case("false") {
        return TableCellVm::Bool { value: false };
    }
    if let Ok(int) = trimmed.parse::<i64>() {
        return TableCellVm::Number {
            value: int as f64,
            raw: trimmed.to_string(),
        };
    }
    if trimmed
        .chars()
        .all(|c| c.is_ascii_digit() || c == '.' || c == '-' || c == '+' || c == 'e' || c == 'E')
        && let Ok(float) = trimmed.parse::<f64>()
    {
        return TableCellVm::Number {
            value: float,
            raw: trimmed.to_string(),
        };
    }
    TableCellVm::Text {
        value: field.to_string(),
    }
}

// --- XLSX -----------------------------------------------------------------------

/// Sums the uncompressed sizes declared in the package's central directory without inflating
/// anything, so a zip bomb is rejected before calamine allocates.
pub(crate) fn xlsx_declared_uncompressed_bytes(path: &Path) -> u64 {
    let Ok(file) = File::open(path) else {
        return u64::MAX;
    };
    let Ok(mut archive) = zip::ZipArchive::new(BufReader::new(file)) else {
        return u64::MAX;
    };
    let names = archive.file_names().map(str::to_owned).collect::<Vec<_>>();
    let mut total = 0u64;
    for name in names {
        if let Ok(file) = archive.by_name(&name) {
            total = total.saturating_add(file.size());
        }
    }
    total
}

fn open_xlsx_auto(path: &Path) -> CommandResult<Xlsx<BufReader<File>>> {
    let file = File::open(path).map_err(|io| super::paths::io_path_error(io, path, "read"))?;
    calamine::Xlsx::new(BufReader::new(file))
        .map_err(|_| CommandErrorVm::new("workspace-file.table-invalid", serde_json::json!({})))
}

fn xlsx_snapshot(path: &Path, page_rows: u64, budget: usize) -> Result<TableSnapshotVm, String> {
    let mut workbook =
        open_xlsx_auto(path).map_err(|_| "workspace-file.table-invalid".to_string())?;
    let names = workbook.sheet_names();
    let active = names.first().cloned().unwrap_or_default();
    let summaries = names
        .iter()
        .map(|name| PAGE_SLOT_BYTES + string_bytes(name))
        .sum::<usize>();
    let budget = budget.checked_sub(summaries).ok_or(TABLE_TOO_LARGE)?;
    let page = xlsx_sheet_page(&mut workbook, &active, 0, page_rows, budget)?;
    let sheets = names
        .iter()
        .map(|name| TableSheetSummaryVm {
            name: name.clone(),
            columns: Vec::new(),
            row_count: None,
            truncated: false,
        })
        .collect();
    Ok(TableSnapshotVm {
        sheets,
        active_sheet: active,
        columns: page.columns,
        rows: page.rows,
        offset: 0,
        total_rows: None,
        truncated: page.truncated,
    })
}

fn xlsx_page(
    path: &Path,
    sheet: Option<&str>,
    offset: u64,
    limit: u64,
    budget: usize,
) -> CommandResult<TablePageVm> {
    let mut workbook = open_xlsx_auto(path)?;
    let names = workbook.sheet_names().to_vec();
    let sheet = sheet
        .filter(|name| names.iter().any(|candidate| candidate == name))
        .or_else(|| names.first().map(String::as_str))
        .unwrap_or_default()
        .to_string();
    xlsx_sheet_page(&mut workbook, &sheet, offset, limit, budget)
        .map_err(|code| CommandErrorVm::new(code, serde_json::json!({})))
}

/// Densifies one staged row against the page's column window `[col_min, col_max]`, padding to
/// the full width like `Range::rows()` does for the materialised rectangle.
fn densify(cells: Vec<(u32, TableCellVm)>, col_min: u32, width: usize) -> Vec<TableCellVm> {
    let mut dense = vec![TableCellVm::Empty; width.max(1)];
    for (column, value) in cells {
        let index = (column - col_min) as usize;
        if index < dense.len() {
            dense[index] = value;
        }
    }
    dense
}

/// Pages one sheet by streaming its cells (`worksheet_cells_reader`) instead of materialising
/// the whole sheet as a `Range`: only the header-candidate row and the rows inside the requested
/// window become `TableCellVm` DTOs; rows before the window are counted, not converted. Row and
/// column positions reproduce the `Range` semantics the paged viewer was built on: cells are
/// laid out relative to the sheet's used bounding box, missing rows inside the box are emitted
/// as all-empty data rows, and a late wider column pads the whole page. The header rule matches
/// CSV: a first row with any text cell labels the columns and is not data; a headerless sheet
/// gets full-width spreadsheet labels. A page past the last row returns empty rows and columns
/// so the viewer keeps its previous window.
///
/// `open_xlsx_auto` (calamine) loads the shared-string table and styles eagerly; the zip-bomb
/// and size gates in the callers bound that allocation before any sheet is read. This function
/// itself only holds the page's staged rows.
fn xlsx_sheet_page(
    workbook: &mut Xlsx<BufReader<File>>,
    sheet: &str,
    offset: u64,
    limit: u64,
    budget: usize,
) -> Result<TablePageVm, String> {
    let base = PAGE_BASE_BYTES + string_bytes(sheet);
    if base > budget {
        return Err(TABLE_TOO_LARGE.into());
    }
    let invalid = "workspace-file.table-invalid";
    let mut cell_reader = match workbook.worksheet_cells_reader(sheet) {
        Ok(reader) => reader,
        // calamine treats non-worksheet parts (chartsheets) as empty, same as `worksheet_range`.
        Err(calamine::XlsxError::NotAWorksheet(_)) => {
            return Ok(empty_xlsx_page(sheet, offset));
        }
        Err(_) => return Err(invalid.to_string()),
    };
    let dims = cell_reader.dimensions();
    // Excel sheets can omit <dimension>. In that case inspect coordinates (not DTOs) to
    // keep a stable column origin across pages even when a later row extends to the left.
    const EXCEL_COLUMNS: u32 = 16_384;
    const EXCEL_ROWS: u32 = 1_048_576;
    let hinted = dims.start != dims.end && dims.start.1 <= dims.end.1 && dims.end.1 < EXCEL_COLUMNS;
    let mut col_min = if hinted { dims.start.1 } else { u32::MAX };
    let mut col_max = if hinted { dims.end.1 } else { 0 };
    let mut first_row = None;
    let mut header_candidate = Vec::new();
    let mut staged_bytes = base;
    // Without dimensions keep reading coordinates after the cutoff for a stable column origin,
    // but never copy more cell payloads. A partly staged row belongs to the next page in full.
    let mut row_limit = limit;
    let mut header = None;
    let mut data_start = None;
    let mut last_row = 0u32;
    let mut staged: Vec<Vec<(u32, TableCellVm)>> = Vec::new();
    while let Some(cell) = cell_reader.next_cell().map_err(|_| invalid.to_string())? {
        if matches!(cell.get_value(), calamine::DataRef::Empty) {
            continue;
        }
        let (row, col) = cell.get_position();
        if col >= EXCEL_COLUMNS || row >= EXCEL_ROWS || row < last_row {
            return Err(invalid.into());
        }
        col_min = col_min.min(col);
        col_max = col_max.max(col);
        last_row = row;
        let first = *first_row.get_or_insert(row);
        if row == first {
            if header_candidate.len() >= EXCEL_COLUMNS as usize {
                return Err(invalid.into());
            }
            let value = bounded_xlsx_cell(cell.get_value(), &mut staged_bytes, budget)
                .ok_or(TABLE_TOO_LARGE)?;
            header_candidate.push((col, value));
            continue;
        }
        let data_first = *data_start.get_or_insert_with(|| {
            let first_cells = std::mem::take(&mut header_candidate);
            if first_cells.iter().any(|(_, c)| cell_is_text(c)) {
                header = Some(first_cells);
                u64::from(first) + 1
            } else {
                if offset == 0 {
                    staged.push(first_cells);
                } else {
                    staged_bytes = base;
                }
                u64::from(first)
            }
        });
        let index = u64::from(row) - data_first;
        if index < offset {
            continue;
        }
        let page_row = index - offset;
        if page_row >= row_limit {
            if hinted {
                break;
            }
            continue;
        }
        let Some(value) = bounded_xlsx_cell(cell.get_value(), &mut staged_bytes, budget) else {
            row_limit = page_row;
            staged.truncate(page_row as usize);
            if hinted {
                break;
            }
            continue;
        };
        staged.resize_with(page_row as usize + 1, Vec::new);
        staged[page_row as usize].push((col, value));
    }
    let Some(first) = first_row else {
        return Ok(empty_xlsx_page(sheet, offset));
    };
    let data_first = data_start.unwrap_or_else(|| {
        if header_candidate.iter().any(|(_, c)| cell_is_text(c)) {
            header = Some(header_candidate);
            u64::from(first) + 1
        } else {
            if offset == 0 {
                staged.push(header_candidate);
            }
            u64::from(first)
        }
    });
    let observed_rows = u64::from(last_row) + 1 - data_first;
    if offset > observed_rows {
        return Ok(empty_xlsx_page(sheet, offset));
    }
    let available = observed_rows - offset;
    let width = (col_max - col_min + 1) as usize;
    let row_base = (width + 1) * PAGE_SLOT_BYTES;
    let mut used = base
        + width * PAGE_SLOT_BYTES
        + header
            .iter()
            .flatten()
            .map(|(_, cell)| cell_string_bytes(cell))
            .sum::<usize>();
    if used > budget {
        return Err(TABLE_TOO_LARGE.into());
    }
    let mut count = 0;
    while count < available.min(row_limit) as usize {
        let strings = staged
            .get(count)
            .into_iter()
            .flatten()
            .map(|(_, c)| cell_string_bytes(c))
            .sum::<usize>();
        used = used.saturating_add(row_base).saturating_add(strings);
        if used > budget {
            break;
        }
        count += 1;
    }
    if available > 0 && count == 0 {
        return Err(TABLE_TOO_LARGE.into());
    }
    staged.resize_with(count, Vec::new);
    let mut labels = vec![String::new(); width];
    for (c, value) in header.into_iter().flatten() {
        labels[(c - col_min) as usize] = match value {
            TableCellVm::Text { value } => value,
            TableCellVm::Number { raw, .. } => raw,
            TableCellVm::Bool { value } => value.to_string(),
            _ => String::new(),
        };
    }
    Ok(TablePageVm {
        sheet: sheet.to_string(),
        columns: normalise_columns(&labels),
        rows: staged
            .into_iter()
            .map(|r| densify(r, col_min, width))
            .collect(),
        offset,
        total_rows: None,
        truncated: available > count as u64,
    })
}

fn empty_xlsx_page(sheet: &str, offset: u64) -> TablePageVm {
    TablePageVm {
        sheet: sheet.to_string(),
        columns: Vec::new(),
        rows: Vec::new(),
        offset,
        total_rows: None,
        truncated: false,
    }
}

fn cell_string_bytes(cell: &TableCellVm) -> usize {
    match cell {
        TableCellVm::Text { value } => string_bytes(value),
        TableCellVm::Number { raw, .. } => string_bytes(raw),
        _ => 0,
    }
}

// A shared string can appear thousands of times. Charge it before cloning it into a staged row.
fn bounded_xlsx_cell(value: &DataRef<'_>, used: &mut usize, budget: usize) -> Option<TableCellVm> {
    let number = |value: f64| TableCellVm::Number {
        value,
        raw: value.to_string(),
    };
    let text = |s: &str| {
        (used
            .saturating_add(PAGE_SLOT_BYTES)
            .saturating_add(string_bytes(s))
            <= budget)
            .then(|| TableCellVm::Text {
                value: s.to_owned(),
            })
    };
    let cell = match value {
        DataRef::SharedString(s) => text(s)?,
        DataRef::String(s) | DataRef::DateTimeIso(s) | DataRef::DurationIso(s) => text(s)?,
        DataRef::Empty => TableCellVm::Empty,
        DataRef::Int(n) => number(*n as f64),
        DataRef::Float(n) => number(*n),
        DataRef::DateTime(n) => number(n.as_f64()),
        DataRef::Bool(b) => TableCellVm::Bool { value: *b },
        DataRef::Error(_) => TableCellVm::Error,
    };
    let next = used
        .saturating_add(PAGE_SLOT_BYTES)
        .saturating_add(cell_string_bytes(&cell));
    if next > budget {
        return None;
    }
    *used = next;
    Some(cell)
}

// --- PDF ------------------------------------------------------------------------

/// `/Encrypt` marks a password-protected document. Producers write the encryption dictionary in

/// the trailer at the end of the file (and, for linearised files, near the start), so both the

/// head and the tail are scanned. Failure to read either range counts as "not encrypted here";

/// pdf.js then reports the password prompt itself.

pub(crate) fn pdf_is_encrypted(path: &Path, byte_length: u64) -> bool {
    const WINDOW: u64 = 64 * 1024;

    let head = read_range(path, 0, byte_length.min(WINDOW));

    let tail_start = byte_length.saturating_sub(WINDOW);

    let tail = read_range(path, tail_start, byte_length - tail_start);

    [&head, &tail]
        .into_iter()
        .flatten()
        .any(|bytes| contains_encrypt(bytes))
}

fn contains_encrypt(bytes: &[u8]) -> bool {
    bytes
        .windows(b"/Encrypt".len())
        .any(|window| window == b"/Encrypt")
}

fn read_range(path: &Path, start: u64, length: u64) -> Option<Vec<u8>> {
    if length == 0 {
        return Some(Vec::new());
    }

    let mut file = File::open(path).ok()?;

    use std::io::Seek;

    file.seek(std::io::SeekFrom::Start(start)).ok()?;

    let mut buffer = vec![0u8; length as usize];

    file.read_exact(&mut buffer).ok()?;

    Some(buffer)
}

/// Input of the table page command.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadTablePageInput {
    pub project_id: String,
    #[serde(default)]
    pub workspace_path: Option<String>,
    pub canonical_path: String,
    #[serde(default)]
    pub external_access_token: Option<String>,
    #[serde(default)]
    pub sheet: Option<String>,
    #[serde(default)]
    pub offset: Option<u64>,
    #[serde(default)]
    pub limit: Option<u64>,
    /// Revision of the snapshot the WebView is paging through; a changed file is rejected.
    #[serde(default)]
    pub expected_revision: Option<FileRevisionVm>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use gold_band::config::WorkspaceFilesConfig;
    use std::io::Write;

    fn temp_file(name: &str, bytes: &[u8]) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).expect("write fixture");
        (dir, path)
    }

    fn root_config() -> ResolvedWorkspaceRoot {
        ResolvedWorkspaceRoot {
            project_id: "p".to_string(),
            path: std::env::temp_dir(),
            workspace_scope_path: None,
            config: WorkspaceFilesConfig::default(),
        }
    }

    fn text(value: &str) -> TableCellVm {
        TableCellVm::Text {
            value: value.to_string(),
        }
    }

    fn num(value: f64, raw: &str) -> TableCellVm {
        TableCellVm::Number {
            value,
            raw: raw.to_string(),
        }
    }

    #[test]
    fn byte_limited_pages_resume_at_the_first_unreturned_row() {
        let dir = tempfile::tempdir().unwrap();
        let mut root = root_config();
        root.config.content_cache_max_bytes = 8192;
        let values: Vec<_> = (0..20)
            .map(|i| format!("{i}-{}", "x".repeat(1024)))
            .collect();
        for ext in ["csv", "tsv", "xlsx"] {
            let path = dir.path().join(format!("wide.{ext}"));
            if ext == "xlsx" {
                let mut cells = vec![(0, 0, "header")];
                cells.extend(
                    values
                        .iter()
                        .enumerate()
                        .map(|(i, v)| (i as u32 + 1, 0, v.as_str())),
                );
                write_sparse_xlsx(&path, &cells);
            } else {
                std::fs::write(&path, format!("header\n{}", values.join("\n"))).unwrap();
            }
            let open = |root: &ResolvedWorkspaceRoot| {
                let prefix = std::fs::read(&path).unwrap();
                structured_snapshot(
                    root,
                    &WorkspaceFileRuntime::default(),
                    &path,
                    prefix.len() as u64,
                    WorkspaceFileLocatorVm {
                        project_id: root.project_id.clone(),
                        canonical_path: path.to_string_lossy().into_owned(),
                        relative_path: None,
                        scope: "workspace".into(),
                    },
                    format!("wide.{ext}"),
                    &prefix,
                    route(&path, &prefix).unwrap(),
                    None,
                )
                .unwrap()
            };
            let WorkspaceFileSnapshotVm::Table { table, .. } = open(&root) else {
                panic!("expected initial page for {ext}");
            };
            assert!(table.truncated && !table.rows.is_empty());
            assert!(serde_json::to_vec(&table).unwrap().len() <= 8192);
            let mut seen: Vec<_> = table
                .rows
                .into_iter()
                .map(|mut row| row.remove(0))
                .collect();
            loop {
                let page =
                    read_table_page(&root, &path, None, seen.len() as u64, None, None).unwrap();
                assert!(
                    serde_json::to_vec(&page).unwrap().len() <= 8192,
                    "{ext}: oversized response"
                );
                assert!(!page.rows.is_empty());
                seen.extend(page.rows.into_iter().map(|mut row| row.remove(0)));
                if !page.truncated {
                    break;
                }
            }
            assert_eq!(seen, values.iter().map(|v| text(v)).collect::<Vec<_>>());
            root.config.content_cache_max_bytes = 256;
            assert!(
                matches!(open(&root), WorkspaceFileSnapshotVm::Unsupported { limitation_code, .. } if limitation_code == TABLE_TOO_LARGE)
            );
            let error = read_table_page(&root, &path, None, 0, None, None).unwrap_err();
            assert_eq!(error.code, "workspace-file.table-too-large");
            root.config.content_cache_max_bytes = 8192;
        }
    }

    #[test]
    fn xlsx_budget_replays_a_partially_staged_row_and_counts_sparse_gaps() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("partial.xlsx");
        let heavy = "x".repeat(300);
        write_sparse_xlsx(
            &path,
            &[
                (0, 0, "h"),
                (0, 1, "c"),
                (1, 0, "a"),
                (3, 0, &heavy),
                (3, 1, &heavy),
            ],
        );
        let mut root = root_config();
        root.config.content_cache_max_bytes = 4096;
        let first = read_table_page(&root, &path, None, 0, None, None).unwrap();
        assert!(first.truncated);
        assert_eq!(
            first.rows,
            vec![
                vec![text("a"), TableCellVm::Empty],
                vec![TableCellVm::Empty; 2]
            ]
        );
        let next =
            read_table_page(&root, &path, None, first.rows.len() as u64, None, None).unwrap();
        assert_eq!(next.rows, vec![vec![text(&heavy), text(&heavy)]]);
        assert!(!next.truncated);
        root.config.content_cache_max_bytes = 2048;
        let small = read_table_page(&root, &path, None, 0, None, None).unwrap();
        assert_eq!(small.rows, first.rows);
        assert!(small.truncated);
        assert_eq!(
            read_table_page(&root, &path, None, small.rows.len() as u64, None, None)
                .unwrap_err()
                .code,
            TABLE_TOO_LARGE
        );
    }

    #[test]
    fn routes_by_extension_and_signature() {
        let zip = [0x50, 0x4b, 0x03, 0x04, 0, 0];
        assert_eq!(
            route(Path::new("a.csv"), b""),
            Some(RoutedFormat::Csv { delimiter: b',' })
        );
        assert_eq!(
            route(Path::new("a.TSV"), b""),
            Some(RoutedFormat::Csv { delimiter: b'\t' })
        );
        assert_eq!(route(Path::new("a.xlsx"), &zip), Some(RoutedFormat::Xlsx));
        assert_eq!(route(Path::new("a.xlsx"), b"not a zip"), None);
        // A password-protected workbook is an OLE container: routed so it reports the encryption.
        assert_eq!(
            route(Path::new("a.xlsx"), OLE_SIGNATURE),
            Some(RoutedFormat::Xlsx)
        );
        assert_eq!(
            route(Path::new("a.pdf"), b"%PDF-1.7"),
            Some(RoutedFormat::Pdf)
        );
        assert_eq!(route(Path::new("a.pdf"), b"PK"), None);
        assert_eq!(route(Path::new("a.docx"), &zip), Some(RoutedFormat::Docx));
        assert_eq!(
            route(Path::new("a.docx"), OLE_SIGNATURE),
            Some(RoutedFormat::Docx)
        );
        assert_eq!(route(Path::new("a.txt"), b"%PDF-"), None);
        assert_eq!(route(Path::new("noext"), b""), None);
    }

    #[test]
    fn csv_snapshot_types_cells_keeps_raw_text_and_pages() {
        let (_dir, path) = temp_file(
            "rows.csv",
            b"name,amount,active,note\n\"quoted, comma\",42,true,\nsecond,-1.5,false,x\nthird,007,maybe,y\n",
        );
        let table = csv_snapshot(&path, b',', 10).unwrap();
        assert_eq!(table.columns, vec!["name", "amount", "active", "note"]);
        assert!(!table.truncated);
        assert_eq!(table.rows.len(), 3);
        assert_eq!(table.rows[0][0], text("quoted, comma"));
        assert_eq!(table.rows[0][1], num(42.0, "42"));
        assert_eq!(table.rows[0][2], TableCellVm::Bool { value: true });
        assert_eq!(table.rows[0][3], TableCellVm::Empty);
        assert_eq!(table.rows[1][1], num(-1.5, "-1.5"));
        // Leading zeros survive in `raw`: the grid shows `007`, not `7`.
        assert_eq!(table.rows[2][1], num(7.0, "007"));
        assert_eq!(table.rows[2][2], text("maybe"));

        // The first page is bounded and reports truncation; the next page resumes at the offset.
        let first = csv_page(&path, b',', 0, 2).unwrap();
        assert_eq!(first.rows.len(), 2);
        assert!(first.truncated);
        let second = csv_page(&path, b',', 2, 2).unwrap();
        assert_eq!(second.rows.len(), 1);
        assert_eq!(second.rows[0][0], text("third"));
        assert!(!second.truncated);
    }

    #[test]
    fn headerless_csv_gets_spreadsheet_column_labels() {
        let (_dir, path) = temp_file("plain.csv", b"1,2\n3,4\n");
        let table = csv_snapshot(&path, b',', 10).unwrap();
        // Every record is numeric, so nothing is mistaken for a header: labels come from the column index.
        assert_eq!(table.columns, vec!["A", "B"]);
        assert_eq!(table.rows.len(), 2);
        assert_eq!(table.rows[0], vec![num(1.0, "1"), num(2.0, "2")]);
        assert_eq!(
            csv_page(&path, b',', 1, 10).unwrap().rows,
            vec![vec![num(3.0, "3"), num(4.0, "4")]]
        );
        assert_eq!(spreadsheet_column(0), "A");
        assert_eq!(spreadsheet_column(25), "Z");
        assert_eq!(spreadsheet_column(26), "AA");
        assert_eq!(spreadsheet_column(701), "ZZ");
        assert_eq!(spreadsheet_column(702), "AAA");
        assert_eq!(
            normalise_columns(&["".to_string(), "B".to_string()]),
            vec!["A", "B"]
        );
    }

    #[test]
    fn csv_rejects_undecodable_content_with_a_stable_code() {
        let (_dir, path) = temp_file("binary.csv", &[0xff, 0xfe, 0x00, 0x01, 0x02, 0x00]);
        assert_eq!(
            csv_snapshot(&path, b',', 10).unwrap_err().code,
            "workspace-file.encoding-unsupported"
        );
    }

    #[test]
    fn csv_columns_follow_the_widest_record_not_the_first_row() {
        // First row is all numbers (no text header anywhere), but a later record is wider:
        // columns must cover every record's cells, not just the first row's.
        let (_dir, path) = temp_file("wide.csv", b"1,2\n3,4,5\n");
        let table = csv_snapshot(&path, b',', 10).unwrap();
        assert_eq!(table.columns, vec!["A", "B", "C"]);
        assert_eq!(
            table.rows[1],
            vec![num(3.0, "3"), num(4.0, "4"), num(5.0, "5")]
        );
        // The page cursor reports the same columns.
        assert_eq!(csv_page(&path, b',', 0, 10).unwrap().columns.len(), 3);
    }

    #[test]
    fn xlsx_columns_cover_all_columns_of_headerless_sheets() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("numeric.xlsx");
        // No text cell anywhere, so there is no header: the sheet must show full-width A/B/C.
        write_minimal_xlsx(&path, &[["1", "2", "3"], ["4", "5", "6"], ["7", "8", "9"]]);
        let page = xlsx_page(&path, Some("Data"), 0, 500, page_budget(&root_config())).unwrap();
        assert_eq!(page.columns, vec!["A", "B", "C"]);
        assert_eq!(page.rows.len(), 3);
        assert_eq!(page.rows[0][1], num(2.0, "2"));
        // A boolean-only sheet gets the same treatment.
        let path_bool = dir.path().join("bools.xlsx");
        write_minimal_xlsx(&path_bool, &[["true", "false", ""]]);
        let page_bool = xlsx_page(
            &path_bool,
            Some("Data"),
            0,
            500,
            page_budget(&root_config()),
        )
        .unwrap();
        assert_eq!(page_bool.columns, ["A", "B", "C"]);
        assert_eq!(page_bool.rows[0][0], TableCellVm::Bool { value: true });
    }

    #[test]
    fn xlsx_streaming_page_matches_the_materialised_result_on_sparse_rows() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("sparse.xlsx");
        write_minimal_xlsx(
            &path,
            &[
                ["item", "qty", "ok"],
                ["apple", "3", "1"],
                ["pear", "", "0"],
            ],
        );
        // `worksheet_cells_reader` yields cells in stream order; a paged read must still
        // produce a rectangular page with the header suppressed and blanks preserved.
        let page = xlsx_page(&path, Some("Data"), 0, 500, page_budget(&root_config())).unwrap();
        assert_eq!(page.columns, vec!["item", "qty", "ok"]);
        assert_eq!(page.rows.len(), 2);
        assert_eq!(page.rows[0][0], text("apple"));
        assert_eq!(page.rows[1][1], text("")); // an explicitly stored empty inline string, not an absent cell
    }

    #[test]
    fn csv_page_after_the_last_row_returns_an_empty_page_with_no_columns() {
        let (_dir, path) = temp_file("rows.csv", b"a,b\n1,2\n");
        let past_end = csv_page(&path, b',', 5, 2).unwrap();
        assert!(past_end.rows.is_empty());
        assert!(past_end.columns.is_empty());
        assert!(!past_end.truncated);
    }

    #[test]
    fn xlsx_page_after_the_last_row_returns_an_empty_page() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("book.xlsx");
        write_minimal_xlsx(&path, &[["item", "qty", "ok"], ["apple", "3", "1"]]);
        let past_end = xlsx_page(&path, Some("Data"), 5, 2, page_budget(&root_config())).unwrap();
        assert!(past_end.rows.is_empty());
        assert!(past_end.columns.is_empty());
        assert!(!past_end.truncated);
    }

    #[test]
    fn pdf_encryption_is_detected_from_the_trailer_or_the_head() {
        // Ordinary encrypted PDFs carry /Encrypt in the trailer at the very end of the file.
        let mut body = b"%PDF-1.7\n".to_vec();
        body.extend(std::iter::repeat_n(b' ', 150_000));
        body.extend_from_slice(b"trailer<</Encrypt 1 0 R>>\n%%EOF");
        let (_dir, path) = temp_file("locked.pdf", &body);
        assert!(pdf_is_encrypted(
            &path,
            std::fs::metadata(&path).unwrap().len()
        ));
        // Linearised files may declare it near the start only.
        let (_dir, linear) = temp_file(
            "linear.pdf",
            b"%PDF-1.7\n1 0 obj<</Encrypt 2 0 R>>endobj\n%%EOF",
        );
        assert!(pdf_is_encrypted(
            &linear,
            std::fs::metadata(&linear).unwrap().len()
        ));
        let open = body[..body.len() - 31].to_vec();
        let (_dir, open) = temp_file("open.pdf", &open);
        assert!(!pdf_is_encrypted(
            &open,
            std::fs::metadata(&open).unwrap().len()
        ));
    }

    fn put_zip_entry(zip: &mut zip::ZipWriter<std::io::BufWriter<File>>, name: &str, body: &str) {
        zip.start_file(
            name,
            zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated),
        )
        .unwrap();
        zip.write_all(body.as_bytes()).unwrap();
    }

    /// Minimal OOXML workbook with one inline-string sheet, zipped on disk.
    fn write_minimal_xlsx(path: &Path, rows: &[[&str; 3]]) {
        let cells: Vec<_> = rows
            .iter()
            .enumerate()
            .flat_map(|(r, row)| {
                row.iter()
                    .enumerate()
                    .map(move |(c, v)| (r as u32, c as u32, *v))
            })
            .collect();
        write_sparse_xlsx(path, &cells);
    }

    /// Minimal OOXML workbook whose single sheet holds exactly the cells listed (positions are
    /// 0-based `(row, column)`); values are numbers or inline strings. Used to check the
    /// streaming pager against sparse sheets: gaps, boxes not rooted at A1, late wide columns.
    fn write_sparse_xlsx(path: &Path, cells: &[(u32, u32, &str)]) {
        let mut zip = zip::ZipWriter::new(std::io::BufWriter::new(File::create(path).unwrap()));
        put_zip_entry(
            &mut zip,
            "[Content_Types].xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/></Types>"#,
        );
        put_zip_entry(
            &mut zip,
            "_rels/.rels",
            r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
        );
        put_zip_entry(
            &mut zip,
            "xl/workbook.xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Data" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
        );
        put_zip_entry(
            &mut zip,
            "xl/_rels/workbook.xml.rels",
            r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
        );
        let mut sheet = String::from(
            r#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>"#,
        );
        // Group the cells by row (they arrive sorted), one <row> per row index.
        let mut current_row: Option<u32> = None;
        for (row, column, value) in cells {
            if current_row != Some(*row) {
                if current_row.is_some() {
                    sheet.push_str("</row>");
                }
                sheet.push_str(&format!(r#"<row r="{}">"#, row + 1));
                current_row = Some(*row);
            }
            let reference = format!("{}{}", spreadsheet_column(*column as usize), row + 1);
            if let Ok(flag) = value.parse::<bool>() {
                sheet.push_str(&format!(
                    r#"<c r="{reference}" t="b"><v>{}</v></c>"#,
                    u8::from(flag)
                ));
            } else if value.parse::<f64>().is_ok() {
                sheet.push_str(&format!(r#"<c r="{reference}"><v>{value}</v></c>"#));
            } else {
                sheet.push_str(&format!(
                    r#"<c r="{reference}" t="inlineStr"><is><t>{value}</t></is></c>"#
                ));
            }
        }
        if current_row.is_some() {
            sheet.push_str("</row>");
        }
        sheet.push_str("</sheetData></worksheet>");
        put_zip_entry(&mut zip, "xl/worksheets/sheet1.xml", &sheet);
        zip.finish().unwrap();
    }

    #[test]
    fn xlsx_streaming_page_matches_the_materialised_layout_on_sparse_sheets() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("sparse.xlsx");
        // A box rooted at B3 (not A1), a hole at sheet row 4 and a late wider column in D5.
        write_sparse_xlsx(
            &path,
            &[(2, 1, "label"), (2, 2, "1"), (4, 1, "5"), (4, 3, "7")],
        );
        let page = xlsx_page(&path, Some("Data"), 0, 500, page_budget(&root_config())).unwrap();
        // The header is the first row of the box (B3); its labels are relative to column B,
        // so column C (no header cell) falls back to its spreadsheet label — the same
        // normalisation the materialised `Range` path produced.
        assert_eq!(page.columns, vec!["label", "1", "C"]);
        // The hole at sheet row 4 is an all-empty data row of the box, like `Range::rows`.
        assert_eq!(page.rows.len(), 2);
        assert_eq!(page.rows[0], vec![TableCellVm::Empty; 3]);
        assert_eq!(
            page.rows[1],
            vec![num(5.0, "5"), TableCellVm::Empty, num(7.0, "7")]
        );
        assert!(!page.truncated);
        // Offset 1 skips the gap row and lands on the wide row; D pads the whole page.
        let wide = xlsx_page(&path, Some("Data"), 1, 500, page_budget(&root_config())).unwrap();
        assert_eq!(wide.rows.len(), 1);
        assert_eq!(
            wide.rows[0],
            vec![num(5.0, "5"), TableCellVm::Empty, num(7.0, "7")]
        );
        // Offset 2 is exactly the end: no rows, header labels kept (same as the old loop).
        let end = xlsx_page(&path, Some("Data"), 2, 500, page_budget(&root_config())).unwrap();
        assert!(end.rows.is_empty());
        assert_eq!(end.columns, vec!["label", "1", "C"]);
        // Offset 3 is past the end: an empty page with no columns.
        let last = xlsx_page(&path, Some("Data"), 3, 500, page_budget(&root_config())).unwrap();
        assert!(last.rows.is_empty());
        assert!(last.columns.is_empty());
    }

    #[test]
    fn xlsx_streaming_skips_rows_before_the_window_without_building_cells() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("window.xlsx");
        // One header row plus 6 data rows; the window starts at data offset 4, one row fits.
        let mut cells = vec![(0u32, 0u32, "h"), (0, 1, "c1"), (0, 2, "c2")];
        for row in 1..=6u32 {
            for column in 0..3u32 {
                cells.push((row, column, "1"));
            }
        }
        write_sparse_xlsx(&path, &cells);
        let page = xlsx_page(&path, Some("Data"), 4, 1, page_budget(&root_config())).unwrap();
        assert_eq!(page.columns, vec!["h", "c1", "c2"]);
        // Only the in-window row is returned and the remaining row is reported truncated.
        assert_eq!(page.rows.len(), 1);
        assert!(page.truncated);
        // A window that exactly reaches the last row reports the end, not truncation.
        let tail = xlsx_page(&path, Some("Data"), 5, 1, page_budget(&root_config())).unwrap();
        assert_eq!(tail.rows.len(), 1);
        assert!(!tail.truncated);
    }

    #[test]
    fn csv_streaming_decodes_legacy_encodings_and_reports_binary_as_unsupported() {
        let dir = tempfile::tempdir().expect("tempdir");
        // GB18030 bytes for a small Chinese CSV with a header and a data row.
        let csv_text = "名称,数量\n苹果,3\n项目文件与目录的编号以及任务执行记录,4\n";
        let (gb_bytes, _, _) = encoding_rs::GB18030.encode(csv_text);
        let path = dir.path().join("gbk.csv");
        std::fs::write(&path, &gb_bytes).unwrap();
        let table = csv_snapshot(&path, b',', 10).unwrap();
        assert_eq!(table.columns, vec!["名称", "数量"]);
        assert_eq!(table.rows[0][0], text("苹果"));
        assert_eq!(table.rows[0][1], num(3.0, "3"));
        assert_eq!(table.rows.len(), 2);
        // UTF-16 LE with BOM streams too.
        let utf16: Vec<u8> = "\u{feff}a,b\n1,2\n"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        let path16 = dir.path().join("utf16.csv");
        std::fs::write(&path16, &utf16).unwrap();
        let table16 = csv_snapshot(&path16, b',', 10).unwrap();
        assert_eq!(table16.columns, vec!["a", "b"]);
        assert_eq!(table16.rows[0][1], num(2.0, "2"));
        // Malformed GB18030 (truncated sequence) still fails with the stable code.
        let mut broken: Vec<u8> = gb_bytes.to_vec();
        broken.push(0x81);
        let path_broken = dir.path().join("broken.csv");
        std::fs::write(&path_broken, &broken).unwrap();
        assert_eq!(
            csv_snapshot(&path_broken, b',', 10).unwrap_err().code,
            "workspace-file.encoding-unsupported"
        );
    }

    #[test]
    fn csv_streaming_handles_a_file_larger_than_one_decode_chunk() {
        // A file crossing the 64 KiB sample/chunk boundary still pages correctly at the far end.
        let mut body = String::from("name,value\n");
        for index in 0..5000 {
            body.push_str(&format!("row-{index},{}\n", index));
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("large.csv");
        std::fs::write(&path, body.as_bytes()).unwrap();
        let last = csv_page(&path, b',', 4995, 10).unwrap();
        assert_eq!(last.rows.len(), 5);
        assert_eq!(last.rows[0][0], text("row-4995"));
        assert_eq!(last.rows[4][1], num(4999.0, "4999"));
        assert!(!last.truncated);
    }

    #[test]
    fn csv_streaming_utf8_file_whose_sample_cuts_mid_character() {
        // 90 KiB of Chinese UTF-8: the 64 KiB detection sample ends mid 3-byte character and
        // the file must still detect as UTF-8 and stream correctly (no GB18030 fallback).
        let mut body = String::from("名称,数量\n");
        let line = "苹果,3\n";
        while body.len() < 96 * 1024 {
            body.push_str(line);
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("utf8.csv");
        std::fs::write(&path, body.as_bytes()).unwrap();
        let page = csv_page(&path, b',', 0, 5).unwrap();
        assert_eq!(page.columns, vec!["名称", "数量"]);
        assert_eq!(page.rows.len(), 5);
        assert_eq!(page.rows[0][0], text("苹果"));
        assert!(page.truncated);
        // A page at the far end still decodes: the row count is 1 header + N data rows.
        let data_rows = (body.matches('\n').count() - 1) as u64;
        let last = csv_page(&path, b',', data_rows - 2, 500).unwrap();
        assert_eq!(last.rows.len(), 2);
        assert!(!last.truncated);
    }

    #[test]
    fn csv_streaming_detects_a_western_tail_but_rejects_it_when_utf8_is_explicit() {
        // ASCII header plus a raw invalid byte beyond the sample: the file is not valid UTF-8
        // anywhere, so the malformed gate must reject it instead of showing replacement glyphs.
        let mut body = b"name,value\n".to_vec();
        body.extend(std::iter::repeat_n(b'a', 70 * 1024));
        body.extend_from_slice(b"\nprice,\xe9\n");
        let (_dir, path) = temp_file("western.csv", &body);
        let page = csv_page(&path, b',', 1, 10).unwrap();
        assert_eq!(page.rows[0][1], text("é"));
        let mut explicit = vec![0xef, 0xbb, 0xbf];
        explicit.extend_from_slice(&body);
        let (_dir, path) = temp_file("broken-utf8.csv", &explicit);
        assert_eq!(
            csv_page(&path, b',', 1, 10).unwrap_err().code,
            "workspace-file.encoding-unsupported"
        );
    }

    /// Timing scaffold for the paged table path (run with `cargo test -- --ignored`).
    /// Measures the review's fixed scenarios: 3 pure-number columns, 1k/100k/300k rows,
    /// first and last page, 500-row page size — CSV/TSV streaming and XLSX cell streaming.
    /// Not part of the regular suite: timings depend on the machine and the shared target.
    #[test]
    #[ignore]
    fn table_page_timing_baseline() {
        use std::time::Instant;
        for rows in [1_000_u64, 100_000, 300_000] {
            let mut body = String::from("a,b,c\n");
            for index in 0..rows {
                body.push_str(&format!("{index},{index},{index}\n"));
            }
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join("bench.csv");
            std::fs::write(&path, body.as_bytes()).unwrap();
            let first = Instant::now();
            let page = csv_page(&path, b',', 0, 500).unwrap();
            let first_ms = first.elapsed().as_millis();
            assert_eq!(page.rows.len(), 500);
            let last = Instant::now();
            let tail = csv_page(&path, b',', rows - 5, 500).unwrap();
            let last_ms = last.elapsed().as_millis();
            assert_eq!(tail.rows.len(), 5);
            println!("csv rows={rows}: first 500 rows {first_ms}ms, last page {last_ms}ms");

            // Same shape as an XLSX: one header row plus `rows` numeric rows.
            let xlsx_path = dir.path().join("bench.xlsx");
            let mut cells = vec![(0u32, 0u32, "a"), (0, 1, "b"), (0, 2, "c")];
            for row in 1..=(rows as u32) {
                for column in 0..3u32 {
                    cells.push((row, column, "1"));
                }
            }
            write_sparse_xlsx(&xlsx_path, &cells);
            let first = Instant::now();
            let page = xlsx_page(
                &xlsx_path,
                Some("Data"),
                0,
                500,
                page_budget(&root_config()),
            )
            .unwrap();
            let xlsx_first_ms = first.elapsed().as_millis();
            assert_eq!(page.rows.len(), 500);
            let last = Instant::now();
            let tail = xlsx_page(
                &xlsx_path,
                Some("Data"),
                rows - 5,
                500,
                page_budget(&root_config()),
            )
            .unwrap();
            let xlsx_last_ms = last.elapsed().as_millis();
            assert_eq!(tail.rows.len(), 5);
            println!(
                "xlsx rows={rows}: first 500 rows {xlsx_first_ms}ms, last page {xlsx_last_ms}ms"
            );
        }
    }

    #[test]
    fn xlsx_snapshot_lists_sheets_and_pages_cells() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("book.xlsx");
        write_minimal_xlsx(
            &path,
            &[
                ["item", "qty", "ok"],
                ["apple", "3", "1"],
                ["pear", "2.5", "0"],
                ["plum", "4", "1"],
            ],
        );
        let table = xlsx_snapshot(&path, 2, page_budget(&root_config())).unwrap();
        assert_eq!(
            table
                .sheets
                .iter()
                .map(|sheet| sheet.name.as_str())
                .collect::<Vec<_>>(),
            vec!["Data"]
        );
        assert_eq!(table.active_sheet, "Data");
        assert_eq!(table.columns, vec!["item", "qty", "ok"]);
        // The first row is a header; two data rows fit the page and the rest is reported as truncated.
        assert_eq!(table.rows.len(), 2);
        assert_eq!(table.rows[0][0], text("apple"));
        assert!(table.truncated);
        assert_eq!(table.rows[1][1], num(2.5, "2.5"));
        assert_eq!(table.rows[1][2], num(0.0, "0"));
        let second = xlsx_page(&path, Some("Data"), 2, 500, page_budget(&root_config())).unwrap();
        assert_eq!(second.rows.len(), 1);
        assert_eq!(second.rows[0][0], text("plum"));
        assert!(!second.truncated);
        // Unknown sheet names fall back to the first sheet instead of failing.
        let fallback =
            xlsx_page(&path, Some("Missing"), 0, 500, page_budget(&root_config())).unwrap();
        assert_eq!(fallback.sheet, "Data");
        assert_eq!(
            read_table_page(&root_config(), &path, None, 0, Some(500), None)
                .unwrap()
                .rows
                .len(),
            3
        );
        // Paging a file whose revision moved on is refused instead of mixing two versions.
        let stale = FileRevisionVm {
            byte_length: 1,
            modified_at_ns: "0".to_string(),
            content_hash: "stale".to_string(),
        };
        let refused =
            read_table_page(&root_config(), &path, None, 0, Some(500), Some(&stale)).unwrap_err();
        assert_eq!(refused.code, "workspace-file.changed-on-disk");
        let fresh = revision_for_path(&path).unwrap();
        assert!(read_table_page(&root_config(), &path, None, 0, Some(500), Some(&fresh)).is_ok());
        // The page command applies the same size gate as the snapshot.
        let tiny = ResolvedWorkspaceRoot {
            config: WorkspaceFilesConfig {
                table_max_bytes: 10,
                ..Default::default()
            },
            ..root_config()
        };
        assert_eq!(
            read_table_page(&tiny, &path, None, 0, Some(500), None)
                .unwrap_err()
                .code,
            "workspace-file.table-too-large"
        );
    }

    #[test]
    fn xlsx_size_and_encryption_gates_report_structured_limitations() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("book.xlsx");
        write_minimal_xlsx(&path, &[["a", "1", ""]]);
        let root = ResolvedWorkspaceRoot {
            project_id: "p".to_string(),
            path: dir.path().to_path_buf(),
            workspace_scope_path: None,
            config: WorkspaceFilesConfig {
                table_max_bytes: 10,
                ..Default::default()
            },
        };
        let roomy = ResolvedWorkspaceRoot {
            config: WorkspaceFilesConfig::default(),
            ..root.clone()
        };
        let runtime = WorkspaceFileRuntime::default();
        let locator = WorkspaceFileLocatorVm {
            project_id: "p".to_string(),
            canonical_path: path.to_string_lossy().into_owned(),
            relative_path: Some("book.xlsx".to_string()),
            scope: "workspace".to_string(),
        };
        let prefix = std::fs::read(&path).unwrap()[..8].to_vec();
        let snapshot = structured_snapshot(
            &root,
            &runtime,
            &path,
            std::fs::metadata(&path).unwrap().len(),
            locator.clone(),
            "book.xlsx".to_string(),
            &prefix,
            RoutedFormat::Xlsx,
            None,
        )
        .unwrap();
        match snapshot {
            WorkspaceFileSnapshotVm::Unsupported {
                limitation_code, ..
            } => assert_eq!(limitation_code, "workspace-file.table-too-large"),
            other => panic!("expected unsupported, got {other:?}"),
        }
        let encrypted = structured_snapshot(
            &roomy,
            &runtime,
            &path,
            100,
            locator,
            "book.xlsx".to_string(),
            OLE_SIGNATURE,
            RoutedFormat::Xlsx,
            None,
        )
        .unwrap();
        match encrypted {
            WorkspaceFileSnapshotVm::Unsupported {
                limitation_code, ..
            } => assert_eq!(limitation_code, "workspace-file.document-encrypted"),
            other => panic!("expected unsupported, got {other:?}"),
        }
    }
}
