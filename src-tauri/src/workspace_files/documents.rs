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

use calamine::{Data, Reader, Xlsx};
use serde::Deserialize;

use super::models::{
    ExternalFileAccessGrantVm, FileRevisionVm, TableCellVm, TablePageVm, TableSheetSummaryVm,
    TableSnapshotVm, WorkspaceFileDocumentFormat, WorkspaceFileLocatorVm, WorkspaceFileSnapshotVm,
};
use super::paths::ResolvedWorkspaceRoot;
use super::runtime::WorkspaceFileRuntime;
use super::service::revision_for_path;
use crate::commands::{CommandErrorVm, CommandResult};

const MIB: u64 = 1024 * 1024;
/// Largest XLSX opened through calamine (decompression ratio is attacker-controlled).
pub(crate) const XLSX_MAX_BYTES: u64 = 50 * MIB;
/// Largest declared uncompressed size of an XLSX package (zip-bomb guard, read from the central directory).
pub(crate) const XLSX_MAX_UNCOMPRESSED_BYTES: u64 = 512 * MIB;
const PDF_SIGNATURE: &[u8] = b"%PDF-";
const OLE_SIGNATURE: &[u8] = &[0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1];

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
    let revision = revision_for_path(path)?;
    match format {
        RoutedFormat::Csv { delimiter } => {
            if metadata_len > root.config.table_max_bytes {
                return unsupported(
                    locator,
                    name,
                    revision,
                    Some("text/csv".to_string()),
                    "workspace-file.table-too-large",
                    external_access_grant,
                );
            }
            let mut table = csv_snapshot(path, delimiter, root.config.table_page_rows as u64)?;
            table.total_rows = None;
            Ok(WorkspaceFileSnapshotVm::Table {
                locator,
                name,
                revision,
                mime_type: if delimiter == b'\t' {
                    "text/tab-separated-values".to_string()
                } else {
                    "text/csv".to_string()
                },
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
            match xlsx_snapshot(path, root.config.table_page_rows as u64) {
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
/// streaming), which keeps memory bounded to one page regardless of file size.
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
    let revision = revision_for_path(path)?;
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
            let mut page = csv_page(path, delimiter, offset, limit)?;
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
            xlsx_page(path, sheet, offset, limit)
        }
        _ => Err(CommandErrorVm::new(
            "workspace-file.format-unsupported",
            serde_json::json!({ "path": path.to_string_lossy() }),
        )),
    }
}

// --- CSV / TSV ------------------------------------------------------------------

fn decode_table_bytes(bytes: &[u8]) -> CommandResult<String> {
    super::service::decode_table_text(bytes)
        .map_err(|code| CommandErrorVm::new(code, serde_json::json!({})))
}

fn csv_reader(path: &Path, delimiter: u8) -> CommandResult<csv::Reader<std::io::Cursor<Vec<u8>>>> {
    let bytes = std::fs::read(path).map_err(|io| super::paths::io_path_error(io, path, "read"))?;
    let content = decode_table_bytes(&bytes)?;
    let mut builder = csv::ReaderBuilder::new();
    builder
        .has_headers(false)
        .flexible(true)
        .delimiter(delimiter);
    Ok(builder.from_reader(std::io::Cursor::new(content.into_bytes())))
}

pub(crate) fn csv_snapshot(
    path: &Path,
    delimiter: u8,
    page_rows: u64,
) -> CommandResult<TableSnapshotVm> {
    let page = csv_page(path, delimiter, 0, page_rows)?;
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
/// Offsets count data rows, so the cursor is stable whether or not a header exists.
fn csv_page(path: &Path, delimiter: u8, offset: u64, limit: u64) -> CommandResult<TablePageVm> {
    let mut reader = csv_reader(path, delimiter)?;
    let mut records = reader.records();
    let invalid = || CommandErrorVm::new("workspace-file.table-invalid", serde_json::json!({}));
    let first = match records.next() {
        Some(result) => Some(result.map_err(|_| invalid())?),
        None => None,
    };
    let header_record = first
        .as_ref()
        .filter(|record| record.iter().any(|field| cell_is_text(&csv_cell(field))))
        .cloned();
    let columns = normalise_columns(&match &header_record {
        Some(record) => record
            .iter()
            .map(|field| field.trim().to_string())
            .collect(),
        None => vec![String::new(); first.as_ref().map_or(1, csv::StringRecord::len)],
    });
    let mut rows: Vec<Vec<TableCellVm>> = Vec::new();
    let mut skipped = 0u64;
    let mut truncated = false;
    let admit = |rows: &mut Vec<Vec<TableCellVm>>,
                 skipped: &mut u64,
                 truncated: &mut bool,
                 record: csv::StringRecord| {
        if *skipped < offset {
            *skipped += 1;
            return;
        }
        if rows.len() as u64 >= limit {
            *truncated = true;
            return;
        }
        rows.push(record.iter().map(csv_cell).collect());
    };
    // A header row is never data; a headerless first record flows through as the first data row.
    if header_record.is_none()
        && let Some(record) = first
    {
        admit(&mut rows, &mut skipped, &mut truncated, record);
    }
    for result in records {
        let record = result.map_err(|_| invalid())?;
        if truncated {
            break;
        }
        admit(&mut rows, &mut skipped, &mut truncated, record);
    }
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

fn xlsx_snapshot(path: &Path, page_rows: u64) -> Result<TableSnapshotVm, String> {
    let mut workbook =
        open_xlsx_auto(path).map_err(|_| "workspace-file.table-invalid".to_string())?;
    let names = workbook.sheet_names().to_vec();
    let active = names.first().cloned().unwrap_or_default();
    let page = xlsx_sheet_page(&mut workbook, &active, 0, page_rows)?;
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
) -> CommandResult<TablePageVm> {
    let mut workbook = open_xlsx_auto(path)?;
    let names = workbook.sheet_names().to_vec();
    let sheet = sheet
        .filter(|name| names.iter().any(|candidate| candidate == name))
        .or_else(|| names.first().map(String::as_str))
        .unwrap_or_default()
        .to_string();
    xlsx_sheet_page(&mut workbook, &sheet, offset, limit)
        .map_err(|code| CommandErrorVm::new(code, serde_json::json!({})))
}

fn xlsx_sheet_page(
    workbook: &mut Xlsx<BufReader<File>>,
    sheet: &str,
    offset: u64,
    limit: u64,
) -> Result<TablePageVm, String> {
    let range = workbook
        .worksheet_range(sheet)
        .map_err(|_| "workspace-file.table-invalid".to_string())?;
    let mut rows: Vec<Vec<TableCellVm>> = Vec::new();
    let mut truncated = false;
    let width = range.width();
    let mut index = 0u64;
    let mut header: Vec<String> = Vec::new();
    let mut header_seen = false;
    for row in range.rows() {
        let mut cells: Vec<TableCellVm> = row.iter().map(xlsx_cell).collect();
        cells.resize(width, TableCellVm::Empty);
        // Same header rule as CSV: a first row with any text cell labels the columns and is not data.
        if !header_seen && index == 0 && cells.iter().any(cell_is_text) {
            header = cells
                .iter()
                .map(|cell| match cell {
                    TableCellVm::Text { value } => value.clone(),
                    TableCellVm::Number { raw, .. } => raw.clone(),
                    TableCellVm::Bool { value } => value.to_string(),
                    _ => String::new(),
                })
                .collect();
            header_seen = true;
            index += 1;
            continue;
        }
        // Offsets count data rows.
        let data_index = index - u64::from(header_seen);
        index += 1;
        if data_index < offset {
            continue;
        }
        if rows.len() as u64 >= limit {
            truncated = true;
            break;
        }
        rows.push(cells);
    }
    let columns = normalise_columns(&header);
    Ok(TablePageVm {
        sheet: sheet.to_string(),
        columns,
        rows,
        offset,
        total_rows: None,
        truncated,
    })
}

fn xlsx_cell(value: &Data) -> TableCellVm {
    // XLSX stores doubles; `raw` is the shortest round-trip decimal so the grid never shows a
    // locale-formatted or rounded value that differs from the stored one.
    fn number(value: f64) -> TableCellVm {
        TableCellVm::Number {
            value,
            raw: value.to_string(),
        }
    }
    match value {
        Data::Empty => TableCellVm::Empty,
        Data::Int(value) => number(*value as f64),
        Data::Float(value) => number(*value),
        Data::Bool(value) => TableCellVm::Bool { value: *value },
        Data::String(text) => TableCellVm::Text {
            value: text.clone(),
        },
        Data::DateTime(value) => number(value.as_f64()),
        Data::DateTimeIso(text) | Data::DurationIso(text) => TableCellVm::Text {
            value: text.clone(),
        },
        Data::Error(_) => TableCellVm::Error,
    }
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
        for (index, row) in rows.iter().enumerate() {
            let row_number = index + 1;
            sheet.push_str(&format!(r#"<row r="{row_number}">"#));
            for (column, value) in row.iter().enumerate() {
                let reference = format!("{}{row_number}", spreadsheet_column(column));
                if value.parse::<f64>().is_ok() {
                    sheet.push_str(&format!(r#"<c r="{reference}"><v>{value}</v></c>"#));
                } else {
                    sheet.push_str(&format!(
                        r#"<c r="{reference}" t="inlineStr"><is><t>{value}</t></is></c>"#
                    ));
                }
            }
            sheet.push_str("</row>");
        }
        sheet.push_str("</sheetData></worksheet>");
        put_zip_entry(&mut zip, "xl/worksheets/sheet1.xml", &sheet);
        zip.finish().unwrap();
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
        let table = xlsx_snapshot(&path, 2).unwrap();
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
        let second = xlsx_page(&path, Some("Data"), 2, 500).unwrap();
        assert_eq!(second.rows.len(), 1);
        assert_eq!(second.rows[0][0], text("plum"));
        assert!(!second.truncated);
        // Unknown sheet names fall back to the first sheet instead of failing.
        let fallback = xlsx_page(&path, Some("Missing"), 0, 500).unwrap();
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
