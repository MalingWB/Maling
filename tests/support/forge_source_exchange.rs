//! Exercises both the composer digest and actual persisted first-prompt material.
use super::{direct_command, fixture};
use camino::Utf8PathBuf;
use gold_band::{
    acp::branches,
    app::forge_service::{ForgeSourceMessage, ForgeSourceSession},
    provider::PromptHiddenSection,
    storage::read_json,
};
use serde_json::{Value, json};
use std::fs;
use std::io::Write;

// Equal wall-clock times deliberately force selection by message identity/sequence.
fn row(seq: u64, kind: &str, content: &str, raw: Value) -> String {
    json!({ "item": {"id": format!("message-{seq}"), "seq": seq,
        "timestamp": "2026-08-19T01:00:31Z", "kind": kind, "sessionId": "source-session",
        "content": content, "raw": raw } })
    .to_string()
        + "\n"
}

fn root_session(task_uuid: Option<String>) -> ForgeSourceSession {
    ForgeSourceSession {
        task_uuid,
        run_id: "run-1".into(),
        round_id: "round-1".into(),
        node_id: "node-1".into(),
        attempt_id: "attempt-1".into(),
        branch_id: "root".into(),
        outer_node_id: None,
        outer_attempt_id: None,
        selected: None,
    }
}

fn source_session(app: &super::App) -> (String, ForgeSourceSession, Utf8PathBuf) {
    let (source, _, _) = app
        .prepare_conversation_task(&direct_command())
        .unwrap()
        .accept();
    let session = root_session(app.task_show(&source).unwrap().uuid);
    let dir = app
        .paths
        .attempt_dir(&source, "run-1", "round-1", "node-1", "attempt-1");
    fs::create_dir_all(&dir).unwrap();
    (
        source,
        session,
        branches::branch_timeline_path(&dir, "root"),
    )
}

#[test]
fn forge_source_reads_verified_messages_with_a_stale_index_and_a_damaged_tail() {
    let (app, _temp) = fixture();
    let (source, session, path) = source_session(&app);
    fs::write(
        &path,
        row(1, "textDelta", "Verified before damage", Value::Null),
    )
    .unwrap();
    gold_band::acp::timeline::read_indexed_timeline_page(&path, None, None, None, 1).unwrap();
    let checkpoint = path.with_extension("index.json");
    let mut index: Value = read_json(&checkpoint).unwrap();
    index["itemLocators"]["message-1"]["revision"] = json!(77);
    let stale_index = index.to_string();
    fs::write(&checkpoint, &stale_index).unwrap();
    let tail = String::from("{}\n") + &row(2, "textDelta", "Verified after damage", Value::Null);
    fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(tail.as_bytes())
        .unwrap();

    let digest = app.forge_source_digest(&source, Some(&session)).unwrap();
    let material = app.forge_source_material(&source, Some(&session)).unwrap();
    assert_eq!(digest.markdown, material.hidden_section.content);
    for text in [
        "Verified before damage",
        "Verified after damage",
        "truncated",
    ] {
        assert!(digest.markdown.contains(text), "{:?}", digest.markdown);
    }
    assert_eq!(fs::read_to_string(checkpoint).unwrap(), stale_index);
}

#[test]
fn forge_selected_reply_has_priority_even_outside_the_recent_window() {
    let (app, _temp) = fixture();
    let (source, mut session, file) = source_session(&app);
    let user = json!({"source":"goldBandPrompt"});
    let mut transcript = [
        row(1, "userTextDelta", "Unrelated question", user.clone()),
        row(2, "textDelta", "Earlier answer", Value::Null),
        row(3, "userTextDelta", &"问".repeat(10_000), user),
        row(4, "textDelta", "Progress update", Value::Null),
        row(5, "toolCall", "private tool", Value::Null),
        row(
            6,
            "textDelta",
            &format!("private{}", "答".repeat(20_000)),
            json!({"runtimeControlOutputDisplay":{"start":0,"end":7}}),
        ),
    ]
    .concat();
    for seq in 7..80 {
        transcript.push_str(&row(seq, "textDelta", "Later answer", Value::Null));
    }
    fs::write(&file, transcript).unwrap();
    session.selected = Some(ForgeSourceMessage {
        event_id: "message-6".into(),
        event_seq: 6,
    });
    let preview = app.forge_source_digest(&source, Some(&session)).unwrap();
    let material = app.forge_source_material(&source, Some(&session)).unwrap();
    for (text, limit) in [
        (&preview.markdown, 2_000),
        (&material.hidden_section.content, 16_000),
    ] {
        assert!(text.chars().count() <= limit && text.contains("truncated"));
        assert!(text.contains("User: 问") && text.contains("Assistant: 答"));
        assert!(text.matches('答').count() >= limit / 2);
        for unrelated in ["Unrelated", "Earlier", "Progress", "private", "Later"] {
            assert!(!text.contains(unrelated));
        }
    }
}

#[test]
fn forge_selected_reply_uses_its_end_sequence_and_prompt_identity() {
    let (app, _temp) = fixture();
    let (source, mut session, file) = source_session(&app);
    let prompt = |id: &str| json!({"source":"goldBandPrompt", "promptId":id});
    let mut answer: Value =
        serde_json::from_str(&row(3, "textDelta", "Plan", json!({"promptId":"first"}))).unwrap();
    answer["item"]["endedSeq"] = json!(8);
    fs::write(
        &file,
        [
            row(1, "userTextDelta", "Original question", prompt("first")),
            row(2, "userTextDelta", "Another prompt", prompt("second")),
            format!("{answer}\n"),
        ]
        .concat(),
    )
    .unwrap();
    session.selected = Some(ForgeSourceMessage {
        event_id: "message-3".into(),
        event_seq: 8,
    });
    let digest = app.forge_source_digest(&source, Some(&session)).unwrap();
    assert!(digest.markdown.contains("User: Original question"));
    assert!(digest.markdown.contains("Assistant: Plan"));
    assert!(!digest.markdown.contains("Another prompt"));
    assert!(!digest.markdown.contains("truncated"));
}

#[test]
fn forge_selected_reply_rejects_legacy_cursor_instead_of_exporting_the_branch() {
    let mut session = serde_json::to_value(root_session(None)).unwrap();
    session["after"] = json!({"eventId":"message-1", "eventSeq":1});
    assert!(serde_json::from_value::<ForgeSourceSession>(session).is_err());
}

#[test]
fn forge_selected_reply_never_falls_back_to_unrelated_material() {
    let (app, _temp) = fixture();
    let (source, mut session, file) = source_session(&app);
    let mut pending: Value =
        serde_json::from_str(&row(3, "textDelta", "Partial", Value::Null)).unwrap();
    pending["item"]["status"] = json!("running");
    fs::write(
        &file,
        [
            row(
                1,
                "userTextDelta",
                "Question",
                json!({"source":"goldBandPrompt"}),
            ),
            row(2, "textDelta", "hidden", json!({"hiddenFromChat":true})),
            format!("{pending}\n"),
            row(
                4,
                "textDelta",
                "card",
                json!({"runtimeControlOutputDisplay":{"start":0,"end":4}}),
            ),
            row(
                5,
                "textDelta",
                "<hidden data-gold-band-hidden>secret</hidden>",
                Value::Null,
            ),
            row(6, "textDelta", "Later answer", Value::Null),
        ]
        .concat(),
    )
    .unwrap();
    for seq in 1..=5 {
        session.selected = Some(ForgeSourceMessage {
            event_id: format!("message-{seq}"),
            event_seq: seq,
        });
        assert_eq!(
            app.forge_source_digest(&source, Some(&session))
                .unwrap_err()
                .to_string(),
            "forge/stale-message"
        );
    }
}

#[test]
fn forge_selected_reply_includes_its_question_and_excludes_later_messages() {
    let (app, temp) = fixture();
    let mut ordinary = direct_command();
    ordinary.content = "Implement sign-in".into();
    let (source, _, _) = app.prepare_conversation_task(&ordinary).unwrap().accept();
    let task = app.task_show(&source).unwrap();
    assert!(task.origin.is_none());
    let mut session = root_session(task.uuid);
    let dir = app
        .paths
        .attempt_dir(&source, "run-1", "round-1", "node-1", "attempt-1");
    fs::create_dir_all(&dir).unwrap();
    let file = branches::branch_timeline_path(&dir, "root");
    let user = json!({"source":"goldBandPrompt"});
    let history =
        json!({"source":"providerHistory", "historyProvider":"test", "historyTurnIndex":0});
    let transcript = [
        row(1, "userTextDelta", "First question", user.clone()),
        row(2, "thoughtDelta", "private reasoning", Value::Null),
        row(3, "toolCall", "private tool output", Value::Null),
        row(4, "textDelta", "Two-step proposal", Value::Null),
        row(
            5,
            "userTextDelta",
            "Confirmed!<hidden data-gold-band-hidden=\"true\">private instructions</hidden>",
            user,
        ),
        row(
            6,
            "userTextDelta",
            "private repair",
            json!({"source":"goldBandPrompt", "hiddenFromChat":true}),
        ),
        row(7, "userTextDelta", "First question", history.clone()),
        row(8, "textDelta", "Superseded proposal", history),
    ]
    .concat();
    fs::write(&file, &transcript).unwrap();
    let sibling = branches::stable_agent_execution_id("source-session", "tool-1");
    let sibling_file = branches::branch_timeline_path(&dir, &sibling);
    fs::create_dir_all(sibling_file.parent().unwrap()).unwrap();
    fs::write(
        sibling_file,
        row(
            1,
            "textDelta",
            "Sibling proposal",
            json!({"_meta":{"goldBandConversation":{"branchId":sibling}}}),
        ),
    )
    .unwrap();

    // Same task and attempt IDs in a separate, genuine project scope.
    let other_repo = Utf8PathBuf::from_path_buf(temp.path().join("other-project")).unwrap();
    fs::create_dir_all(&other_repo).unwrap();
    let other_app = app.with_repo_root(other_repo, app.config.clone());
    assert_ne!(other_app.paths.project_id, app.paths.project_id);
    let foreign = other_app
        .paths
        .attempt_dir(&source, "run-1", "round-1", "node-1", "attempt-1");
    fs::create_dir_all(&foreign).unwrap();
    fs::copy(
        app.paths.task_dir(&source).join("task.json"),
        other_app.paths.task_dir(&source).join("task.json"),
    )
    .unwrap();
    fs::write(
        foreign.join("acp.timeline.jsonl"),
        transcript.replace("Two-step proposal", "Foreign proposal"),
    )
    .unwrap();
    assert!(
        other_app
            .forge_source_digest(&source, Some(&session))
            .unwrap()
            .markdown
            .contains("Foreign proposal")
    );
    let preview = app.forge_source_digest(&source, Some(&session)).unwrap();
    let material = app.forge_source_material(&source, Some(&session)).unwrap();
    for text in [&preview.markdown, &material.hidden_section.content] {
        assert!(text.find("First question").unwrap() < text.find("Two-step proposal").unwrap());
        assert!(text.find("Two-step proposal").unwrap() < text.find("Confirmed!").unwrap());
        for unrelated in [
            "private",
            "Sibling proposal",
            "Foreign proposal",
            "Superseded proposal",
        ] {
            assert!(!text.contains(unrelated));
        }
    }
    let other = ForgeSourceSession {
        branch_id: sibling,
        ..session.clone()
    };
    let branch = app
        .forge_source_digest(&source, Some(&other))
        .unwrap()
        .markdown;
    assert!(branch.contains("Sibling proposal") && !branch.contains("First question"));

    session.selected = Some(ForgeSourceMessage {
        event_id: "message-4".into(),
        event_seq: 4,
    });
    let preview = app
        .forge_source_digest(&source, Some(&session))
        .unwrap()
        .markdown;
    assert!(
        preview.contains("Assistant: Two-step proposal"),
        "{preview}"
    );
    assert!(preview.contains("User: First question"));
    assert!(preview.contains("Implement sign-in"));
    assert!(!preview.contains("Confirmed!"));
    let mut command = direct_command();
    command.forge_source_task_id = Some(source.clone());
    command.forge_source_session = Some(session.clone());
    let id = app.prepare_conversation_task(&command).unwrap().accept().0;
    let sections: Vec<PromptHiddenSection> =
        read_json(&app.paths.first_prompt_hidden_sections_file(&id)).unwrap();
    let hidden = sections.iter().find(|s| s.title == "源会话材料").unwrap();
    assert_eq!(hidden.content, preview);
    session.selected.as_mut().unwrap().event_seq += 1;
    assert_eq!(
        app.forge_source_digest(&source, Some(&session))
            .unwrap_err()
            .to_string(),
        "forge/stale-message"
    );
    session.selected = Some(ForgeSourceMessage {
        event_id: "message-8".into(),
        event_seq: 8,
    });
    assert_eq!(
        app.forge_source_digest(&source, Some(&session))
            .unwrap_err()
            .to_string(),
        "forge/stale-message"
    );
    session.selected = None;
    fs::write(
        &file,
        transcript + &row(9, "textDelta", &"大".repeat(20_000), Value::Null),
    )
    .unwrap();
    let bounded = app
        .forge_source_material(&source, Some(&session))
        .unwrap()
        .hidden_section
        .content;
    assert!(bounded.contains("truncated") && bounded.chars().count() <= 16_000);
    // No unbounded legacy read or index maintenance hidden inside an export.
    fs::File::create(&file)
        .unwrap()
        .set_len(32 * 1024 * 1024)
        .unwrap();
    assert!(
        app.forge_source_digest(&source, Some(&session))
            .unwrap()
            .markdown
            .contains("truncated")
    );
    session.selected = Some(ForgeSourceMessage {
        event_id: "message-4".into(),
        event_seq: 4,
    });
    assert_eq!(
        app.forge_source_material(&source, Some(&session))
            .unwrap_err()
            .to_string(),
        "forge/source-session-unavailable"
    );
    assert!(!file.with_extension("index.json").exists());
}
