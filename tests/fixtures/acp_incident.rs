// One synthetic prefix, stale checkpoint, usage transaction and file mutation
// shared by the core repair, Tauri command and CLI continuation tests.
use camino::Utf8Path;
use gold_band::acp::{
    branches::ROOT_BRANCH_ID,
    events::{AcpAttemptPaths, AcpTimelinePatch, AcpUiEvent},
    timeline::read_indexed_runtime_restore,
    turn_files::{TurnFileCaptureConfig, TurnFileStore},
    usage,
};
use serde_json::{Value, json};
use std::fs::File;
use std::io::{BufWriter, Write};

pub const WHEN: &str = "2026-08-01T00:00:00Z";

// Keep exact byte counts without retaining a copy of either file in memory.
// Both the short checkpoint and the long, valid post-checkpoint portion use
// production JSON envelopes. Padding belongs to the synthetic event content.
pub fn write_rows(
    writer: &mut BufWriter<File>,
    count: u64,
    bytes: u64,
    make_row: impl Fn(u64, String) -> Value,
) {
    for n in 1..=count {
        let length = (bytes * n / count - bytes * (n - 1) / count) as usize;
        let overhead = serde_json::to_vec(&make_row(n, String::new()))
            .unwrap()
            .len()
            + 1;
        let content = "a".repeat(length.checked_sub(overhead).expect("row capacity"));
        serde_json::to_writer(&mut *writer, &make_row(n, content)).unwrap();
        writer.write_all(b"\n").unwrap();
    }
    writer.flush().unwrap();
}

pub fn append_zeros(mut writer: BufWriter<File>, total_bytes: u64, zero_bytes: u64) {
    let zeroes = [0; 64 * 1024];
    assert_eq!(
        writer.get_ref().metadata().unwrap().len(),
        total_bytes - zero_bytes
    );
    let mut remaining = zero_bytes;
    while remaining > 0 {
        let n = remaining.min(zeroes.len() as u64) as usize;
        writer.write_all(&zeroes[..n]).unwrap();
        remaining -= n as u64;
    }
    writer.flush().unwrap();
    writer.get_ref().sync_all().unwrap();
    assert_eq!(writer.get_ref().metadata().unwrap().len(), total_bytes);
}

pub fn sample_patch(n: u64, content: &str) -> AcpTimelinePatch {
    let revision = if n <= 271 {
        n * 5_331 / 271
    } else {
        5_331 + (n - 271) * (11_317 - 5_331) / 239
    };
    let item = AcpUiEvent {
        id: format!("record-{}", n % 48),
        seq: revision,
        timestamp: format!("{revision}Z"),
        kind: "textDelta".into(),
        session_id: Some("session-1".into()),
        content: Some(content.into()),
        title: None,
        tool_call_id: None,
        status: Some("completed".into()),
        started_seq: Some(revision),
        ended_seq: Some(revision),
        started_at: Some(format!("{revision}Z")),
        ended_at: Some(format!("{revision}Z")),
        timing: None,
        raw: Some(json!({ "source": "providerHistory" })),
    };
    AcpTimelinePatch {
        patch_type: "timelinePatch".into(),
        item_id: item.id.clone(),
        revision,
        op: "upsert".into(),
        item,
    }
}

pub fn write_timeline_sample_with(
    path: &Utf8Path,
    total_bytes: u64,
    zero_bytes: u64,
    patch: impl Fn(u64, &str) -> AcpTimelinePatch,
) {
    let mut writer = BufWriter::new(File::create(path).unwrap());
    let row = |n: u64, content: String| serde_json::to_value(patch(n, &content)).unwrap();
    write_rows(&mut writer, 271, 712_349, row);
    let restore = read_indexed_runtime_restore(path).unwrap();
    assert_eq!(restore.covered_revision, 5_331);
    assert_eq!(restore.index_locator_count, 48);
    write_rows(
        &mut writer,
        239,
        total_bytes - zero_bytes - 712_349,
        |n, content| row(271 + n, content),
    );
    append_zeros(writer, total_bytes, zero_bytes);
}

fn incident_patch(n: u64, content: &str) -> AcpTimelinePatch {
    let mut patch = sample_patch(n, content);
    match n {
        509 => {
            patch.item.kind = "userTextDelta".into();
            patch.item.raw = Some(json!({"source":"goldBandPrompt","promptId":"turn"}));
        }
        510 => {
            patch.item.kind = "toolCall".into();
            patch.item.tool_call_id = Some("edit".into());
        }
        _ => {}
    }
    patch
}

pub fn seed(root: &Utf8Path) -> (AcpUiEvent, u64) {
    let paths = AcpAttemptPaths::from_attempt_dir(root.to_owned());
    write_timeline_sample_with(&paths.timeline, 2_349_303, 48_501, incident_patch);
    let prompt = incident_patch(509, "").item;
    let seq = prompt.seq + 1;
    let transaction = usage::prompt_usage_transaction_id(&prompt.id, 1, seq);
    usage::append_prompt_started(&paths.prompt_usage, &transaction, seq, WHEN, None, None).unwrap();
    usage::append_prompt_completed(
        &paths.prompt_usage,
        &transaction,
        seq,
        WHEN,
        None,
        &Default::default(),
        None,
        None,
    )
    .unwrap();
    (prompt, seq)
}

pub fn record_mutation(root: &Utf8Path, prompt: &AcpUiEvent) -> TurnFileStore {
    let store = TurnFileStore::new(root.to_owned(), TurnFileCaptureConfig::default());
    let count = store
        .capture_event_diffs(
            "turn",
            &prompt.id,
            ROOT_BRANCH_ID,
            "edit",
            11_318,
            WHEN,
            &json!({"sessionUpdate":"tool_call_update","content":[
                {"type":"diff","path":"demo.txt","oldText":"old","newText":"changed"}
            ]}),
        )
        .unwrap();
    assert_eq!(count, 1);
    store
}
