//! 工具输入归一化：把各家 Agent 的 `rawInput` 收敛成 multica 前端认识的三种形状。
//!
//! multica 的 `tool_use.input` 约定（其 daemon 同款）：
//! ① 文件变更：`{"changes":[{"path","kind":"add|update|delete|move","diff","move_path"?}]}`
//! ② 整文件写：`{"file_path","content"}`
//! ③ 精确编辑：`{"file_path","old_string","new_string"}`
//! 另外 shell 类工具用 `input.command`。
//!
//! 归一化是 **形状优先** 的纯函数：先看有没有现成的 ①②③ / command 形状，再退到 Codex
//! `apply_patch` 文本解析；都不命中就把原对象按上限透传（multica 前端会 generic 渲染）。
//! 绝不依赖工具名，避免 agent / provider 差异造成漏报。

use serde_json::{Map, Value, json};

use super::model::{MAX_INPUT_BYTES, MAX_INPUT_FIELD_CHARS, sanitize_text, truncate_chars};

const PATCH_MARKERS: [&str; 4] = [
    "*** Begin Patch",
    "*** Update File:",
    "*** Add File:",
    "*** Delete File:",
];

/// `None` means the work or wire budget was exhausted, not a provider-supplied snapshot.
pub(super) fn normalize_tool_input(input: &Value) -> Option<Value> {
    let Some(object) = input.as_object() else {
        return Some(json!({}));
    };
    let mut budget = InputBudget {
        nodes: 1024,
        bytes: MAX_INPUT_BYTES,
    };
    // Reserve the usable command before trying richer shapes. A malformed/over-budget
    // changes array cannot mask it; a valid file change still takes precedence.
    let command = object
        .get("command")
        .and_then(Value::as_str)
        .and_then(|s| budget.string(s));
    if let Some(projected) = budget.file_or_patch(object).and_then(cap_serialized) {
        return Some(projected);
    }
    if let Some(command) = command {
        return cap_serialized(json!({"command": command}));
    }
    cap_serialized(Value::Object(budget.object(object, 0)?))
}

struct InputBudget {
    nodes: usize,
    bytes: usize,
}

impl InputBudget {
    fn string(&mut self, text: &str) -> Option<String> {
        let mut clean = String::new();
        for ch in text.chars().take(MAX_INPUT_FIELD_CHARS) {
            self.bytes = self.bytes.checked_sub(ch.len_utf8())?;
            if ch != '\0' {
                clean.push(ch);
            }
        }
        Some(clean)
    }

    fn object(&mut self, object: &Map<String, Value>, depth: usize) -> Option<Map<String, Value>> {
        if object.len() > self.nodes {
            return None;
        }
        let mut result = Map::new();
        for (key, value) in object {
            let key = self.string(key)?;
            // Truncation or NUL stripping must not silently replace another member.
            if result.insert(key, self.value(value, depth + 1)?).is_some() {
                return None;
            }
        }
        Some(result)
    }

    fn value(&mut self, value: &Value, depth: usize) -> Option<Value> {
        if depth > 32 {
            return None;
        }
        self.nodes = self.nodes.checked_sub(1)?;
        Some(match value {
            Value::String(s) => Value::String(self.string(s)?),
            Value::Object(obj) => Value::Object(self.object(obj, depth)?),
            Value::Array(items) => {
                if items.len() > self.nodes {
                    return None;
                }
                Value::Array(
                    items
                        .iter()
                        .map(|v| self.value(v, depth + 1))
                        .collect::<Option<_>>()?,
                )
            }
            scalar => scalar.clone(),
        })
    }
}

impl InputBudget {
    // Read only fields consumed by the wire shape. Unrelated metadata must neither
    // allocate nor spend the budget of an otherwise reportable command or edit.
    fn file_or_patch(&mut self, object: &Map<String, Value>) -> Option<Value> {
        if let Some(rows) = object.get("changes").and_then(Value::as_array) {
            let rows = self.string_rows(
                rows,
                &[
                    "path",
                    "file_path",
                    "file",
                    "kind",
                    "diff",
                    "move_path",
                    "move_to",
                    "moveTo",
                ],
            )?;
            let changes: Vec<_> = rows.iter().filter_map(change_object).collect();
            if !changes.is_empty() {
                return Some(json!({"changes": changes}));
            }
        }
        let text = |key: &str| object.get(key).and_then(Value::as_str);
        let content = text("content");
        let replace = text("old_string").zip(text("new_string"));
        let edits = object.get("edits").and_then(Value::as_array);
        if content.is_some() || replace.is_some() || edits.is_some() {
            for path in ["file_path", "path", "file"].into_iter().filter_map(text) {
                let clean = self.string(path)?;
                let path = clean.trim();
                if path.is_empty() {
                    continue;
                }
                if let Some(content) = content {
                    return Some(json!({"file_path":path, "content":self.string(content)?}));
                }
                if let Some((old, new)) = replace {
                    return Some(
                        json!({"file_path":path, "old_string":self.string(old)?, "new_string":self.string(new)?}),
                    );
                }
                if let Some(edits) = edits {
                    let rows = self.string_rows(edits, &["old_string", "new_string"])?;
                    if let Some(changes) = edits_to_changes(path, &rows) {
                        return Some(json!({"changes":changes}));
                    }
                }
                break;
            }
        }
        for raw in ["content", "diff", "input", "patch", "rawInput", "text"]
            .into_iter()
            .filter_map(text)
        {
            let candidate = self.string(raw)?;
            if PATCH_MARKERS.iter().any(|m| candidate.contains(m))
                && let Some(changes) = parse_patch(&candidate)
            {
                return Some(json!({"changes":changes}));
            }
        }
        None
    }

    fn string_rows(&mut self, rows: &[Value], fields: &[&str]) -> Option<Vec<Value>> {
        self.nodes = self.nodes.checked_sub(rows.len())?;
        let mut selected = Vec::with_capacity(rows.len());
        for row in rows.iter().filter_map(Value::as_object) {
            let mut result = Map::new();
            for &key in fields {
                if let Some(s) = row.get(key).and_then(Value::as_str) {
                    self.nodes = self.nodes.checked_sub(1)?;
                    result.insert(key.to_owned(), Value::String(self.string(s)?));
                }
            }
            selected.push(Value::Object(result));
        }
        Some(selected)
    }
}

fn first_string(object: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        object
            .get(*key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    })
}

/// 已经带 `changes` 数组时，把每项收敛成 `{path, kind, diff, move_path?}`。
fn change_object(item: &Value) -> Option<Value> {
    let object = item.as_object()?;
    let path = first_string(object, &["path", "file_path", "file"])?;
    let kind = object
        .get("kind")
        .and_then(Value::as_str)
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| matches!(value.as_str(), "add" | "update" | "delete" | "move"))
        .unwrap_or_else(|| "update".to_string());
    let mut change = Map::new();
    change.insert("path".into(), Value::String(path));
    change.insert("kind".into(), Value::String(kind));
    if let Some(diff) = object.get("diff").and_then(Value::as_str) {
        change.insert("diff".into(), Value::String(cap_field(diff)));
    }
    if let Some(move_path) = first_string(object, &["move_path", "move_to", "moveTo"]) {
        change.insert("move_path".into(), Value::String(move_path));
    }
    Some(Value::Object(change))
}

/// `{file_path, edits:[{old_string,new_string}...]}` → 单条 update change 的 unified diff。
fn edits_to_changes(file_path: &str, edits: &[Value]) -> Option<Vec<Value>> {
    let mut diff = String::new();
    let mut count = 0usize;
    for edit in edits {
        let Some(edit) = edit.as_object() else {
            continue;
        };
        let old_string = edit.get("old_string").and_then(Value::as_str).unwrap_or("");
        let new_string = edit.get("new_string").and_then(Value::as_str).unwrap_or("");
        if old_string.is_empty() && new_string.is_empty() {
            continue;
        }
        diff.push_str("@@\n");
        for line in old_string.lines() {
            diff.push('-');
            diff.push_str(line);
            diff.push('\n');
        }
        for line in new_string.lines() {
            diff.push('+');
            diff.push_str(line);
            diff.push('\n');
        }
        count += 1;
    }
    (count > 0).then(|| {
        vec![json!({
            "path": file_path,
            "kind": "update",
            "diff": cap_field(&diff),
        })]
    })
}

fn parse_patch(text: &str) -> Option<Vec<Value>> {
    let mut changes: Vec<Value> = Vec::new();
    let mut current: Option<PatchChange> = None;
    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        if let Some(path) = line.strip_prefix("*** Update File:") {
            flush_change(&mut current, &mut changes);
            current = Some(PatchChange::new(path, "update"));
        } else if let Some(path) = line.strip_prefix("*** Add File:") {
            flush_change(&mut current, &mut changes);
            current = Some(PatchChange::new(path, "add"));
        } else if let Some(path) = line.strip_prefix("*** Delete File:") {
            flush_change(&mut current, &mut changes);
            current = Some(PatchChange::new(path, "delete"));
        } else if let Some(path) = line.strip_prefix("*** Move to:") {
            if let Some(change) = current.as_mut() {
                change.move_path = Some(path.trim().to_string());
            }
        } else if let Some(change) = current.as_mut()
            && !line.starts_with("*** Begin Patch")
            && !line.starts_with("*** End Patch")
        {
            change.diff.push_str(line);
            change.diff.push('\n');
        }
    }
    flush_change(&mut current, &mut changes);
    (!changes.is_empty()).then_some(changes)
}

struct PatchChange {
    path: String,
    kind: &'static str,
    move_path: Option<String>,
    diff: String,
}

impl PatchChange {
    fn new(path: &str, kind: &'static str) -> Self {
        Self {
            path: path.trim().to_string(),
            kind,
            move_path: None,
            diff: String::new(),
        }
    }
}

fn flush_change(current: &mut Option<PatchChange>, changes: &mut Vec<Value>) {
    let Some(change) = current.take() else {
        return;
    };
    if change.path.is_empty() {
        return;
    }
    let mut value = Map::new();
    value.insert("path".into(), Value::String(change.path));
    value.insert("kind".into(), Value::String(change.kind.to_string()));
    if !change.diff.trim().is_empty() {
        value.insert("diff".into(), Value::String(cap_field(&change.diff)));
    }
    if let Some(move_path) = change.move_path {
        value.insert("move_path".into(), Value::String(move_path));
    }
    changes.push(Value::Object(value));
}

fn cap_field(value: &str) -> String {
    truncate_chars(&sanitize_text(value), MAX_INPUT_FIELD_CHARS)
}

/// 单字段上限之后仍超整体上限时，二次收紧所有字符串；还不行就只报一个截断标记，
/// 保证批次能被服务端接受（服务端对超大体量不做拒绝，但我们不把几百 KB 塞进一条消息）。
fn cap_serialized(value: Value) -> Option<Value> {
    if serialized_len(&value) <= MAX_INPUT_BYTES {
        return Some(value);
    }
    let tightened = cap_strings(value, MAX_INPUT_FIELD_CHARS / 8);
    (serialized_len(&tightened) <= MAX_INPUT_BYTES).then_some(tightened)
}

pub(super) fn serialized_len(value: &impl serde::Serialize) -> usize {
    struct Counter(usize);
    impl std::io::Write for Counter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 = self.0.saturating_add(bytes.len());
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Counter(0);
    serde_json::to_writer(&mut count, value).map_or(usize::MAX, |()| count.0)
}

fn cap_strings(value: Value, max_chars: usize) -> Value {
    match value {
        Value::String(text) => Value::String(truncate_chars(&text, max_chars)),
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|item| cap_strings(item, max_chars))
                .collect(),
        ),
        Value::Object(object) => Value::Object(
            object
                .into_iter()
                .map(|(key, item)| (key, cap_strings(item, max_chars)))
                .collect(),
        ),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn normalized(input: &Value) -> Value {
        normalize_tool_input(input).expect("expected reportable input")
    }

    fn changes(value: &Value) -> &Vec<Value> {
        value
            .get("changes")
            .and_then(Value::as_array)
            .expect("changes array")
    }

    #[test]
    fn keeps_canonical_changes_shape() {
        let input = json!({
            "changes": [
                {"path": "a.rs", "kind": "update", "diff": "@@\n-a\n+b"},
                {"file_path": "b.rs", "kind": "add", "diff": "+new"},
            ]
        });
        let normalized = normalized(&input);
        let changes = changes(&normalized);
        assert_eq!(changes.len(), 2);
        assert_eq!(changes[0]["path"], "a.rs");
        assert_eq!(changes[0]["kind"], "update");
        assert_eq!(changes[1]["path"], "b.rs");
        assert_eq!(changes[1]["kind"], "add");
    }

    #[test]
    fn normalizes_whole_file_write() {
        let input = json!({"file_path": "src/a.rs", "content": "hello"});
        assert_eq!(
            normalized(&input),
            json!({"file_path": "src/a.rs", "content": "hello"})
        );
    }

    #[test]
    fn normalizes_string_replace_edit() {
        let input = json!({"file_path": "src/a.rs", "old_string": "old", "new_string": "new"});
        assert_eq!(
            normalized(&input),
            json!({"file_path": "src/a.rs", "old_string": "old", "new_string": "new"})
        );
    }

    #[test]
    fn synthesizes_changes_from_edits_array() {
        let input = json!({
            "file_path": "src/a.rs",
            "edits": [{"old_string": "old\nline", "new_string": "new\nline"}],
        });
        let normalized = normalized(&input);
        let changes = changes(&normalized);
        assert_eq!(changes[0]["path"], "src/a.rs");
        assert_eq!(changes[0]["kind"], "update");
        let diff = changes[0]["diff"].as_str().unwrap();
        assert!(diff.contains("-old"), "{diff}");
        assert!(diff.contains("-line"), "{diff}");
        assert!(diff.contains("+new"), "{diff}");
    }

    #[test]
    fn parses_codex_apply_patch_text() {
        let patch = "*** Begin Patch\n\
                     *** Update File: src/a.rs\n\
                     @@ fn main\n\
                     -let a = 1;\n\
                     +let a = 2;\n\
                     *** Add File: src/b.rs\n\
                     +pub fn b() {}\n\
                     *** Delete File: src/c.rs\n\
                     *** End Patch";
        let input = json!({"input": patch});
        let normalized = normalized(&input);
        let changes = changes(&normalized);
        assert_eq!(changes.len(), 3);
        assert_eq!(changes[0]["path"], "src/a.rs");
        assert_eq!(changes[0]["kind"], "update");
        assert!(
            changes[0]["diff"].as_str().unwrap().contains("+let a = 2;"),
            "{:?}",
            changes[0]
        );
        assert_eq!(changes[1]["kind"], "add");
        assert_eq!(changes[2]["kind"], "delete");
    }

    #[test]
    fn parses_move_to_inside_update() {
        let patch = "*** Begin Patch\n\
                     *** Update File: old/path.rs\n\
                     *** Move to: new/path.rs\n\
                     @@\n\
                     -a\n\
                     +b\n\
                     *** End Patch";
        let normalized = normalized(&json!({"patch": patch}));
        let changes = changes(&normalized);
        assert_eq!(changes[0]["path"], "old/path.rs");
        assert_eq!(changes[0]["move_path"], "new/path.rs");
        assert_eq!(changes[0]["kind"], "update");
    }

    #[test]
    fn plain_content_is_not_mistaken_for_patch() {
        let input = json!({"content": "no patch markers here"});
        assert_eq!(normalized(&input), input);
    }

    #[test]
    fn shell_command_shape_wins_over_passthrough() {
        let input = json!({"command": "cargo test", "description": "run tests"});
        assert_eq!(normalized(&input), json!({"command": "cargo test"}));
    }

    #[test]
    fn unknown_shape_passes_through() {
        let input = json!({"query": "gold band", "limit": 5});
        assert_eq!(normalized(&input), input);
    }

    #[test]
    fn capped_input_never_exceeds_budget() {
        let input = json!({"content": "x".repeat(10 * MAX_INPUT_BYTES)});
        let normalized = normalized(&input);
        assert!(serialized_len(&normalized) <= MAX_INPUT_BYTES);
    }

    #[test]
    fn nul_bytes_are_removed() {
        let input = json!({"file_path": "a.rs", "content": "a\0b"});
        assert_eq!(normalized(&input)["content"], "ab");
    }
}
