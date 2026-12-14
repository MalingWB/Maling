use anyhow::{Context, Result, bail};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontmatterDocument {
    pub fields: BTreeMap<String, String>,
    pub field_sources: BTreeMap<String, String>,
    pub body: String,
}

#[derive(Debug, Clone, Copy)]
pub struct FrontmatterUpdate<'a> {
    pub key: &'a str,
    pub value: &'a str,
    pub source: Option<&'a str>,
}

const MAX_HEADER_BYTES: usize = 16 * 1024;
const INVENTORY_BUFFER_BYTES: usize = 1024;

/// Directory projections share the selected-material YAML grammar but never request body data.
/// Limit physical I/O below the buffer too: 3 optional BOM bytes and one overflow probe.
/// No delimiter (including short unterminated Markdown) yields empty metadata; malformed
/// closed headers or headers over budget invalidate only the individual entry.
pub(crate) fn read_inventory_header(
    reader: impl std::io::Read,
) -> Result<BTreeMap<String, String>> {
    let mut reader = std::io::BufReader::with_capacity(
        INVENTORY_BUFFER_BYTES,
        reader.take((3 + MAX_HEADER_BYTES + 1) as u64),
    );
    if optional_header_start(&mut reader)?.is_none() {
        return Ok(BTreeMap::new());
    }
    Ok(read_header_fields(&mut reader)?.unwrap_or_default())
}

/// Read only the YAML header of selected material; a plain Markdown file keeps its body.
/// The reader remains on the same file handle for an optional bounded content read.
pub(crate) fn read_material_header<R: std::io::BufRead + std::io::Seek>(
    reader: &mut R,
) -> Result<Option<BTreeMap<String, String>>> {
    let Some(start_offset) = optional_header_start(reader)? else {
        return Ok(None);
    };
    // An unterminated header is plain Markdown for selected material.
    let fields = read_header_fields(reader)?;
    if fields.is_none() {
        reader.seek(std::io::SeekFrom::Start(start_offset))?;
    }
    Ok(fields)
}

fn optional_header_start(reader: &mut impl std::io::BufRead) -> Result<Option<u64>> {
    let bom = reader.fill_buf()?.starts_with(b"\xef\xbb\xbf");
    if bom {
        reader.consume(3);
    }
    let start = reader.fill_buf()?;
    Ok(
        (start.starts_with(b"---\n") || start.starts_with(b"---\r\n")).then_some(if bom {
            3
        } else {
            0
        }),
    )
}

#[derive(Debug, thiserror::Error)]
#[error("material header exceeds byte budget")]
struct HeaderLimit;

/// Unlike a display-only projection, installation must not infer that an unknown ID is absent.
/// An invalid closed header cannot describe a loadable role; an I/O error or an incomplete
/// over-budget header can. Support legacy long fields without reading an unbounded file.
pub(crate) fn read_role_header(
    reader: impl std::io::Read,
) -> Result<Option<BTreeMap<String, String>>> {
    const ROLE_HEADER_LIMIT: usize = 1024 * 1024;
    let mut reader = std::io::BufReader::with_capacity(
        INVENTORY_BUFFER_BYTES,
        reader.take((3 + ROLE_HEADER_LIMIT + 1) as u64),
    );
    if optional_header_start(&mut reader)?.is_none() {
        return Ok(None);
    }
    match read_header_fields_with_limit(&mut reader, ROLE_HEADER_LIMIT) {
        Err(e) if !e.is::<HeaderLimit>() && !e.is::<std::io::Error>() => Ok(None),
        result => result,
    }
}

fn read_header_fields(
    reader: &mut impl std::io::BufRead,
) -> Result<Option<BTreeMap<String, String>>> {
    read_header_fields_with_limit(reader, MAX_HEADER_BYTES)
}

fn read_header_fields_with_limit(
    reader: &mut impl std::io::BufRead,
    limit: usize,
) -> Result<Option<BTreeMap<String, String>>> {
    use std::io::{BufRead, Read};
    let mut limited = (&mut *reader).take(limit as u64 + 1);
    let mut header = Vec::new();
    loop {
        let start = header.len();
        if limited.read_until(b'\n', &mut header)? == 0 {
            return Ok(None);
        }
        anyhow::ensure!(header.len() <= limit, HeaderLimit);
        if start != 0 && matches!(&header[start..], b"---" | b"---\n" | b"---\r\n") {
            let parts = split_frontmatter(std::str::from_utf8(&header)?)
                .context("invalid header delimiter")?;
            return Ok(Some(parse_frontmatter_fields(parts.frontmatter)?));
        }
    }
}

pub(crate) fn read_material_body(reader: impl std::io::Read, char_limit: usize) -> Result<String> {
    use std::io::Read;
    if char_limit == 0 {
        return Ok(String::new());
    }
    let byte_limit = char_limit * 4;
    let mut bytes = Vec::new();
    reader.take(byte_limit as u64).read_to_end(&mut bytes)?;
    let text = match std::str::from_utf8(&bytes) {
        Ok(text) => text,
        Err(e) => {
            let prefix = std::str::from_utf8(&bytes[..e.valid_up_to()])?;
            // Read-ahead can include bytes beyond the requested Unicode scalar prefix.
            // Invalid bytes *inside* that prefix still invalidate the material.
            if prefix.chars().take(char_limit).count() < char_limit {
                return Err(e.into());
            }
            prefix
        }
    };
    Ok(text.chars().take(char_limit).collect())
}

pub fn parse_frontmatter_document(content: &str) -> Result<FrontmatterDocument> {
    let content = strip_utf8_bom(content);
    let Some(parts) = split_frontmatter(content) else {
        bail!("document is missing front matter");
    };
    let fields = parse_frontmatter_fields(parts.frontmatter)?;
    let field_sources = parse_frontmatter_field_sources(parts.frontmatter, &fields);
    Ok(FrontmatterDocument {
        fields,
        field_sources,
        body: parts.body.to_string(),
    })
}

pub fn parse_optional_frontmatter_document(content: &str) -> Result<FrontmatterDocument> {
    let content = strip_utf8_bom(content);
    if !has_frontmatter_start(content) {
        return Ok(FrontmatterDocument {
            fields: BTreeMap::new(),
            field_sources: BTreeMap::new(),
            body: content.to_string(),
        });
    }
    if split_frontmatter(content).is_none() {
        return Ok(FrontmatterDocument {
            fields: BTreeMap::new(),
            field_sources: BTreeMap::new(),
            body: content.to_string(),
        });
    }
    parse_frontmatter_document(content)
}

pub fn render_frontmatter_document(updates: &[FrontmatterUpdate<'_>], body: &str) -> String {
    let line_ending = "\n";
    let mut output = String::from("---\n");
    for update in updates {
        output.push_str(&render_field(
            update.key,
            update.source.unwrap_or(update.value),
            None,
            line_ending,
        ));
    }
    output.push_str("---\n");
    output.push_str(body);
    output
}

pub fn update_frontmatter_document(
    content: &str,
    updates: &[FrontmatterUpdate<'_>],
    body: &str,
) -> Result<String> {
    let content = strip_utf8_bom(content);
    let Some(parts) = split_frontmatter(content) else {
        return Ok(render_frontmatter_document(updates, body));
    };
    let parsed_fields = parse_frontmatter_fields(parts.frontmatter)?;
    let original_sources = parse_frontmatter_field_sources(parts.frontmatter, &parsed_fields);
    let update_keys = updates
        .iter()
        .map(|update| update.key)
        .collect::<BTreeSet<_>>();
    let updates_by_key = updates
        .iter()
        .map(|update| (update.key, *update))
        .collect::<BTreeMap<_, _>>();
    let line_ending = detect_line_ending(content);
    let lines = frontmatter_lines(parts.frontmatter);
    let mut output = String::new();
    output.push_str("---");
    output.push_str(line_ending);

    let mut seen = BTreeSet::new();
    let mut index = 0;
    while index < lines.len() {
        if let Some(key) = top_level_key(&lines[index]) {
            if let Some(update) = updates_by_key.get(key) {
                let next = next_top_level_field_index(&lines, index + 1);
                let original_source = original_sources.get(key).map(String::as_str);
                let update_source = update.source.unwrap_or(update.value);
                if original_source == Some(update_source) {
                    for line in &lines[index..next] {
                        output.push_str(line);
                        output.push_str(line_ending);
                    }
                } else {
                    let original_style = scalar_style(&lines[index]);
                    output.push_str(&render_field(
                        key,
                        update_source,
                        original_style,
                        line_ending,
                    ));
                }
                seen.insert(key);
                index = next;
                continue;
            }
        }
        output.push_str(&lines[index]);
        output.push_str(line_ending);
        index += 1;
    }

    for update in updates {
        if !seen.contains(update.key) && update_keys.contains(update.key) {
            output.push_str(&render_field(
                update.key,
                update.source.unwrap_or(update.value),
                None,
                line_ending,
            ));
        }
    }

    output.push_str("---");
    output.push_str(line_ending);
    output.push_str(body);
    Ok(output)
}

struct FrontmatterParts<'a> {
    frontmatter: &'a str,
    body: &'a str,
}

fn strip_utf8_bom(content: &str) -> &str {
    content.strip_prefix('\u{FEFF}').unwrap_or(content)
}

fn has_frontmatter_start(content: &str) -> bool {
    content.starts_with("---\n") || content.starts_with("---\r\n")
}

fn split_frontmatter(content: &str) -> Option<FrontmatterParts<'_>> {
    let rest = content
        .strip_prefix("---\r\n")
        .or_else(|| content.strip_prefix("---\n"))?;
    let mut search_start = 0;

    loop {
        let relative = rest[search_start..].find("---")?;
        let delimiter_start = search_start + relative;
        let delimiter_end = delimiter_start + 3;
        let starts_line = delimiter_start == 0 || rest[..delimiter_start].ends_with('\n');
        let after_delimiter = &rest[delimiter_end..];
        let ends_line = after_delimiter.is_empty()
            || after_delimiter.starts_with('\n')
            || after_delimiter.starts_with("\r\n");

        if starts_line && ends_line {
            let frontmatter = rest[..delimiter_start]
                .strip_suffix("\r\n")
                .or_else(|| rest[..delimiter_start].strip_suffix('\n'))
                .unwrap_or(&rest[..delimiter_start]);
            let body = after_delimiter
                .strip_prefix("\r\n")
                .or_else(|| after_delimiter.strip_prefix('\n'))
                .unwrap_or(after_delimiter);
            return Some(FrontmatterParts { frontmatter, body });
        }

        search_start = delimiter_end;
    }
}

pub fn parse_frontmatter_fields(frontmatter: &str) -> Result<BTreeMap<String, String>> {
    if frontmatter.trim().is_empty() {
        return Ok(BTreeMap::new());
    }

    let value: serde_yaml::Value =
        serde_yaml::from_str(frontmatter).context("failed to parse front matter YAML")?;
    let Some(mapping) = value.as_mapping() else {
        bail!("front matter must be a YAML mapping");
    };

    let mut fields = BTreeMap::new();
    for (key, value) in mapping {
        let Some(key) = key.as_str() else {
            continue;
        };
        if let Some(value) = yaml_value_to_string(value) {
            fields.insert(key.to_string(), value);
        }
    }
    Ok(fields)
}

fn parse_frontmatter_field_sources(
    frontmatter: &str,
    fields: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let lines = frontmatter_lines(frontmatter);
    let mut sources = BTreeMap::new();
    let mut index = 0;
    while index < lines.len() {
        let Some(key) = top_level_key(&lines[index]) else {
            index += 1;
            continue;
        };
        let next = next_top_level_field_index(&lines, index + 1);
        if let Some(value) = source_value_for_field(&lines[index..next], fields.get(key)) {
            sources.insert(key.to_string(), value);
        }
        index = next;
    }
    sources
}

fn source_value_for_field(lines: &[String], parsed_value: Option<&String>) -> Option<String> {
    let first = lines.first()?;
    let (_, value) = first.split_once(':')?;
    let trimmed = value.trim_start();
    if matches!(trimmed.chars().next(), Some('>' | '|')) {
        let block_lines = lines
            .iter()
            .skip(1)
            .map(|line| strip_block_indent(line))
            .collect::<Vec<_>>();
        return Some(block_lines.join("\n").trim_end_matches('\n').to_string());
    }
    Some(
        parsed_value
            .cloned()
            .unwrap_or_else(|| unquote(trimmed).to_string()),
    )
}

fn yaml_value_to_string(value: &serde_yaml::Value) -> Option<String> {
    match value {
        serde_yaml::Value::Null => None,
        serde_yaml::Value::String(value) => Some(value.clone()),
        serde_yaml::Value::Bool(value) => Some(value.to_string()),
        serde_yaml::Value::Number(value) => Some(value.to_string()),
        _ => serde_yaml::to_string(value)
            .ok()
            .map(|value| value.trim().to_string()),
    }
}

fn frontmatter_lines(frontmatter: &str) -> Vec<String> {
    frontmatter
        .replace("\r\n", "\n")
        .split('\n')
        .filter(|line| !line.is_empty())
        .map(ToString::to_string)
        .collect()
}

fn top_level_key(line: &str) -> Option<&str> {
    if line.starts_with(char::is_whitespace) {
        return None;
    }
    let (key, _) = line.split_once(':')?;
    let key = key.trim();
    if key.is_empty() { None } else { Some(key) }
}

fn next_top_level_field_index(lines: &[String], start: usize) -> usize {
    lines[start..]
        .iter()
        .position(|line| top_level_key(line).is_some())
        .map(|offset| start + offset)
        .unwrap_or(lines.len())
}

fn scalar_style(line: &str) -> Option<char> {
    let (_, value) = line.split_once(':')?;
    match value.trim_start().chars().next() {
        Some('>' | '|') => value.trim_start().chars().next(),
        _ => None,
    }
}

fn render_field(
    key: &str,
    value: &str,
    preferred_style: Option<char>,
    line_ending: &str,
) -> String {
    let style = preferred_style.or_else(|| value.contains('\n').then_some('|'));
    if let Some(style) = style {
        let mut output = format!("{key}: {style}{line_ending}");
        let lines = if value.is_empty() {
            vec![""]
        } else {
            value.lines().collect::<Vec<_>>()
        };
        for line in lines {
            output.push_str("  ");
            output.push_str(line);
            output.push_str(line_ending);
        }
        return output;
    }
    format!("{key}: {}{line_ending}", yaml_scalar(value.trim()))
}

fn strip_block_indent(line: &str) -> &str {
    line.strip_prefix("  ")
        .or_else(|| line.strip_prefix('\t'))
        .unwrap_or(line)
}

fn yaml_scalar(value: &str) -> String {
    if value.is_empty() {
        return "\"\"".to_string();
    }
    // Existing boolean flags use these canonical unquoted spellings. They also
    // round-trip unchanged through this module's string projection.
    if matches!(value, "true" | "false") {
        return value.to_owned();
    }
    if value
        .chars()
        .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.'))
    {
        // Let the same YAML codec that reads the header decide which strings
        // need quotes (e.g. null, hex integers, exponent and document markers).
        return serde_yaml::to_string(value)
            .expect("a string scalar is serializable")
            .trim_end_matches('\n')
            .to_owned();
    }
    serde_json::to_string(value).expect("a string scalar is serializable")
}

fn unquote(value: &str) -> &str {
    value
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
        .or_else(|| {
            value
                .strip_prefix('\'')
                .and_then(|value| value.strip_suffix('\''))
        })
        .unwrap_or(value)
}

fn detect_line_ending(content: &str) -> &str {
    if content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn role_identity_reads_one_header_not_a_large_body() {
        use std::io::Cursor;
        let mut bytes = b"---\nid: pf-role\n---\n".to_vec();
        bytes.resize(9 * 1024 * 1024, b'x');
        let mut file = Cursor::new(bytes);
        assert_eq!(
            read_role_header(&mut file).unwrap().unwrap()["id"],
            "pf-role"
        );
        assert_eq!(file.position(), INVENTORY_BUFFER_BYTES as u64);
    }

    #[test]
    fn inventory_header_bounds_physical_io_even_for_a_single_long_line() {
        use std::io::Cursor;
        for (prefix, expected, valid) in [
            ("# legacy", INVENTORY_BUFFER_BYTES, true),
            ("---\nname: ok\n---\n", INVENTORY_BUFFER_BYTES, true),
            ("\u{feff}---\r\nname: ", 3 + MAX_HEADER_BYTES + 1, false),
        ] {
            for body_bytes in [64 * 1024, 4 * 1024 * 1024] {
                let mut bytes = prefix.as_bytes().to_vec();
                bytes.resize(body_bytes, b'x');
                let mut source = Cursor::new(bytes);
                assert_eq!(read_inventory_header(&mut source).is_ok(), valid);
                assert_eq!(source.position(), expected as u64);
            }
        }
    }

    #[test]
    fn material_summary_io_depends_on_header_not_body_size() {
        use std::io::{BufReader, Cursor};
        let header = b"---\nname: selected\n---\n";
        for size in [1024, 4 * 1024 * 1024] {
            let mut bytes = header.to_vec();
            bytes.resize(bytes.len() + size, 0xff);
            let mut reader = BufReader::with_capacity(1024, Cursor::new(bytes));
            let fields = read_material_header(&mut reader).unwrap().unwrap();
            assert_eq!(fields["name"], "selected");
            assert_eq!(read_material_body(&mut reader, 0).unwrap(), "");
            assert_eq!(
                reader.get_ref().position(),
                1024,
                "only buffered header I/O"
            );
        }
    }

    #[test]
    fn string_scalar_literals_survive_first_save_and_edit() {
        for value in [
            "null",
            "NULL",
            "0x10",
            "1.50",
            "-0",
            "True",
            "---",
            "role-normal",
        ] {
            let fields = [FrontmatterUpdate {
                key: "name",
                value,
                source: None,
            }];
            let fresh = render_frontmatter_document(&fields, "body");
            let edited =
                update_frontmatter_document("---\nname: old\n---\nbody", &fields, "body").unwrap();
            for doc in [fresh, edited] {
                assert_eq!(
                    parse_frontmatter_document(&doc)
                        .unwrap()
                        .fields
                        .get("name")
                        .map(String::as_str),
                    Some(value),
                    "{doc}"
                );
            }
        }
    }

    #[test]
    fn parses_folded_block_scalar() {
        let document = parse_frontmatter_document(
            "---\nsummary: >\n  one line\n  two line\nnext: value\n---\nbody",
        )
        .unwrap();

        assert_eq!(
            document.fields.get("summary").map(String::as_str),
            Some("one line two line\n")
        );
        assert_eq!(
            document.field_sources.get("summary").map(String::as_str),
            Some("one line\ntwo line")
        );
        assert_eq!(
            document.fields.get("next").map(String::as_str),
            Some("value")
        );
        assert_eq!(document.body, "body");
    }

    #[test]
    fn parses_crlf_frontmatter_delimiters() {
        let document = parse_frontmatter_document(
            "---\r\nsummary: >\r\n  one line\r\n  two line\r\nnext: value\r\n---\r\nbody",
        )
        .unwrap();

        assert_eq!(
            document.fields.get("summary").map(String::as_str),
            Some("one line two line\n")
        );
        assert_eq!(
            document.fields.get("next").map(String::as_str),
            Some("value")
        );
        assert_eq!(document.body, "body");
    }

    #[test]
    fn updates_known_fields_and_preserves_unknown_fields() {
        let updated = update_frontmatter_document(
            "---\nname: demo\ndescription: >\n  old line\ncompatibility: claude-code-only\n---\nbody",
            &[
                FrontmatterUpdate {
                    key: "name",
                    value: "demo",
                    source: None,
                },
                FrontmatterUpdate {
                    key: "description",
                    value: "new line\nnext line",
                    source: Some("new line\nnext line"),
                },
            ],
            "new body",
        )
        .unwrap();

        assert!(updated.contains("compatibility: claude-code-only"));
        assert!(updated.contains("description: >\n  new line\n  next line\n"));
        assert!(updated.ends_with("---\nnew body"));
    }

    #[test]
    fn parses_document_prefixed_with_utf8_bom() {
        let document =
            parse_frontmatter_document("\u{FEFF}---\nname: demo\nnext: value\n---\nbody").unwrap();

        assert_eq!(
            document.fields.get("name").map(String::as_str),
            Some("demo")
        );
        assert_eq!(
            document.fields.get("next").map(String::as_str),
            Some("value")
        );
        assert_eq!(document.body, "body");
    }
}
