//! Pure/in-memory tests for the production HTTP gateway: token table bounds,
//! claim mapping, conclusion mapping, validation and local capability gates.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gold_band::{
    app::multica_task::{Claim, Gateway, InputFile, Target},
    config::{RemoteRetryOwner, RemoteTranscriptOrigin},
    multica_delivery::{
        BlockCategory, DefectSeverity, Delivery, DeliveryFields, FieldValue, FoundStage, NewDefect,
        NodeRules,
        local::{
            CreateDefectReply, CreateDefectRequest, DeliveryTask, EvidenceRef, NodeState,
            PendingScope, ResourceRef, SubmissionReply, SubmissionRequest, UploadReply,
            UploadRequest, VerificationError, VerificationEvidence, VerificationRequest,
        },
    },
    runtime::RunState,
};
use serde_json::{Number, json};
use tauri::Manager;
use uuid::Uuid;

use crate::multica::{
    client::{
        CreateBugOutcome, DaemonIssueAttachment, DaemonIssueChild, DaemonIssueDetail,
        DaemonIssueFlow, DaemonIssueNode, DaemonIssueNodeOutput, DaemonIssueNodeTask, DaemonTask,
        DaemonTaskFlow, DaemonTaskFlowAttachment, DaemonTaskFlowInput, DaemonTaskFlowNode,
        DaemonTaskFlowRun, DaemonWriteOutcome, RUNTIME_TASK_DELIVERY_V1, UploadFileOutcome,
        UploadedAttachment,
    },
    shared_state,
    state::RuntimeRegistration,
    task::gateway::{
        CLAIM_TTL, ClaimRejection, Conclusion, ConclusionCheck, HttpGateway, Negotiated,
        ResourceReply, StartAction, StoredClaim, SubmissionBody, TokenKey, TokenTable,
        apply_registration, attachment_ids, check_conclusion, create_bug_body,
        evaluate_verification, execution_enabled, fields_to_json, found_stage_wire,
        input_file_name, map_claim, map_submission, node_state_from_issue, open_defect_ids,
        parse_defect_reply, parse_upload_reply, registration_execution_enabled,
        retain_claim_after_send, severity_wire, start_action, started_task_matches,
        submission_reply, task_live_from_status,
    },
};

struct DummyGateway;

impl Gateway for DummyGateway {
    fn ready(&self, _: &Target) -> anyhow::Result<()> {
        anyhow::bail!("offline")
    }

    fn claim_queued(&self, _: &Target, _: Option<&str>) -> anyhow::Result<Claim> {
        anyhow::bail!("unavailable")
    }

    fn register(&self, _: &Target, _: &DeliveryTask, _: &RunState) -> bool {
        false
    }

    fn start(&self, _: &Target, _: &DeliveryTask) -> bool {
        false
    }

    fn live(&self, _: &Target, _: &DeliveryTask, _: Option<&[u8]>) -> bool {
        false
    }

    fn send(&self, _: &Target, _: SubmissionRequest<'_>) -> SubmissionReply {
        SubmissionReply::Unknown
    }
}

fn manage_shared(
    app: &tauri::App<tauri::test::MockRuntime>,
) -> (crate::multica::state::SharedMulticaState, String) {
    let shared = shared_state();
    shared.lock().unwrap().set_runtime_id_with_capabilities(
        "ws",
        "runtime",
        vec![RUNTIME_TASK_DELIVERY_V1.to_string()],
    );
    let registration_id = shared.lock().unwrap().runtime_ids["ws"]
        .registration_id
        .clone();
    app.manage(shared.clone());
    (shared, registration_id)
}

fn target() -> Target {
    Target {
        scope: PendingScope {
            origin: RemoteTranscriptOrigin {
                server: "http://127.0.0.1:1".into(),
                account: "test@example.invalid".into(),
            },
            workspace_id: "ws".into(),
            runtime_id: "runtime".into(),
        },
        generation: 0,
        remote_task_id: "remote-task".into(),
    }
}

fn target_with(workspace: &str, runtime: &str, generation: u64, remote: &str) -> Target {
    let mut target = target();
    target.scope.workspace_id = workspace.into();
    target.scope.runtime_id = runtime.into();
    target.generation = generation;
    target.remote_task_id = remote.into();
    target
}

/// The upstream attachment every fixture claim lists as its input (E2).
const INPUT_ID: &str = "33333333-3333-4333-8333-333333333333";

fn daemon_task() -> DaemonTask {
    DaemonTask {
        id: Some("remote-task".into()),
        runtime_id: Some("runtime".into()),
        workspace_id: Some("ws".into()),
        issue_id: Some("issue".into()),
        issue_description: Some("task body".into()),
        agent_id: Some("agent".into()),
        auth_token: Some("mat_secret_token".into()),
        project_id: Some("project-1".into()),
        auto_execute: Some(false),
        flow_node_run_id: Some("fnr".into()),
        flow: Some(DaemonTaskFlow {
            run: Some(DaemonTaskFlowRun {
                id: Some("flow-run".into()),
                seq: None,
            }),
            node: Some(DaemonTaskFlowNode {
                id: Some("dev".into()),
                ..Default::default()
            }),
            round: Some(2),
            inputs: Some(vec![DaemonTaskFlowInput {
                node_id: Some("n0".into()),
                node_key: Some("design".into()),
                node_name: Some("设计".into()),
                round: Some(1),
                attachments: vec![DaemonTaskFlowAttachment {
                    id: INPUT_ID.into(),
                    filename: "设计说明.md".into(),
                    content_type: Some("text/markdown".into()),
                    size_bytes: Some(1234),
                }],
            }]),
            output_schema: None,
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn delivery_task(target: &Target) -> DeliveryTask {
    DeliveryTask {
        owner: RemoteRetryOwner {
            origin: target.scope.origin.clone(),
            workspace_id: target.scope.workspace_id.clone(),
            runtime_id: target.scope.runtime_id.clone(),
            agent_id: "agent".into(),
            issue_id: Some("issue".into()),
            project_id: "project".into(),
            task_uuid: "task-uuid".into(),
            run_uuid: "run-uuid".into(),
        },
        remote_task_id: target.remote_task_id.clone(),
        flow_run_id: "flow-run".into(),
        flow_node_id: "dev".into(),
        flow_round: 2,
    }
}

fn token_claim(token: &str, expires_at: Instant) -> StoredClaim {
    StoredClaim {
        token: token.into(),
        registration_id: String::new(),
        issue_id: "issue".into(),
        agent_id: "agent".into(),
        flow_run_id: "flow-run".into(),
        flow_node_id: "dev".into(),
        flow_round: 2,
        schema: Some(b"[]".to_vec()),
        node_rules: NodeRules::default(),
        registered: None,
        expires_at,
        lease_stop: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        reporting_stop: Default::default(),
    }
}

#[test]
fn token_table_stops_lease_on_remove_evict_replace_and_prune() {
    use std::sync::atomic::Ordering;
    let now = Instant::now();
    let mut table = TokenTable::new(2);
    let a = TokenKey::from_target(&target_with("ws", "runtime", 0, "task-a"));
    let b = TokenKey::from_target(&target_with("ws", "runtime", 0, "task-b"));
    let c = TokenKey::from_target(&target_with("ws", "runtime", 0, "task-c"));
    let stored_a = token_claim("a", now + Duration::from_secs(10));
    let stop_a = stored_a.lease_stop.clone();
    let old_reports = stored_a.reporting_stop.clone();
    table.insert(a.clone(), stored_a, now);
    // Replacing the same key stops the old lease.
    let replaced = token_claim("a2", now + Duration::from_secs(15));
    let stop_replaced = replaced.lease_stop.clone();
    table.insert(a.clone(), replaced, now);
    assert!(stop_a.load(Ordering::SeqCst));
    assert!(old_reports.is_cancelled());
    assert!(!table.get(&a, now).unwrap().reporting_stop.is_cancelled());
    assert!(!stop_replaced.load(Ordering::SeqCst));
    // Capacity eviction stops the earliest-expiring entry's lease.
    let stored_b = token_claim("b", now + Duration::from_secs(20));
    let stop_b = stored_b.lease_stop.clone();
    table.insert(b.clone(), stored_b, now);
    let stored_c = token_claim("c", now + Duration::from_secs(30));
    let stop_c = stored_c.lease_stop.clone();
    table.insert(c.clone(), stored_c, now);
    // Capacity eviction removes the earliest-expiring entry (a2, 15s) and stops its lease.
    assert!(stop_replaced.load(Ordering::SeqCst));
    assert!(!stop_b.load(Ordering::SeqCst));
    assert!(!stop_c.load(Ordering::SeqCst));
    assert!(table.get_mut(&c, now).is_some());
    // Explicit stop (used when start is confirmed) stops the lease without removing the claim.
    table.stop_lease(&c);
    assert!(stop_c.load(Ordering::SeqCst));
    assert!(!table.get(&c, now).unwrap().reporting_stop.is_cancelled());
    // Removal stops the lease.
    table.remove(&c);
    assert!(stop_c.load(Ordering::SeqCst));
    // Expiry pruning stops the lease of expired entries.
    let expired = token_claim("old", now);
    let stop_expired = expired.lease_stop.clone();
    table.insert(a, expired, now);
    table.prune_expired(now + Duration::from_secs(1));
    assert!(stop_expired.load(Ordering::SeqCst));
}

fn rejected(task: DaemonTask) -> ClaimRejection {
    map_claim(
        &target(),
        task,
        Instant::now(),
        CLAIM_TTL,
        Negotiated::default(),
    )
    .err()
    .expect("claim must be rejected")
}

fn request_with<'a>(task: &'a DeliveryTask, delivery: &'a Delivery) -> SubmissionRequest<'a> {
    SubmissionRequest {
        task,
        revision: 2,
        operation_id: Uuid::new_v4(),
        delivery,
        attachment_ids: Vec::new(),
    }
}

// ---- token table ----

#[test]
fn token_table_isolates_full_scope_and_removes_only_the_target() {
    let now = Instant::now();
    let mut table = TokenTable::new(16);
    let server = {
        let mut target = target();
        target.scope.origin.server = "http://127.0.0.1:2".into();
        target
    };
    let account = {
        let mut target = target();
        target.scope.origin.account = "other@example.invalid".into();
        target
    };
    let keys = vec![
        TokenKey::from_target(&target()),
        TokenKey::from_target(&target_with("other-ws", "runtime", 0, "remote-task")),
        TokenKey::from_target(&target_with("ws", "other-runtime", 0, "remote-task")),
        TokenKey::from_target(&target_with("ws", "runtime", 1, "remote-task")),
        TokenKey::from_target(&target_with("ws", "runtime", 0, "other-task")),
        TokenKey::from_target(&server),
        TokenKey::from_target(&account),
    ];
    for (index, key) in keys.iter().enumerate() {
        table.insert(
            key.clone(),
            token_claim(&format!("token-{index}"), now + Duration::from_secs(60)),
            now,
        );
    }
    assert_eq!(table.len(), keys.len());
    for (index, key) in keys.iter().enumerate() {
        assert_eq!(
            table.get_mut(key, now).unwrap().token,
            format!("token-{index}")
        );
    }
    assert_eq!(table.remove(&keys[0]).unwrap().token, "token-0");
    assert_eq!(table.len(), keys.len() - 1);
    assert!(table.get(&keys[0], now).is_none());
    assert!(table.get_mut(&keys[0], now).is_none());
    assert_eq!(table.get(&keys[1], now).unwrap().token, "token-1");
    for (index, key) in keys.iter().enumerate().skip(1) {
        assert_eq!(
            table.get_mut(key, now).unwrap().token,
            format!("token-{index}")
        );
    }
}

#[test]
fn token_table_prunes_expired_entries_on_lookup_and_insert() {
    let now = Instant::now();
    let mut table = TokenTable::new(4);
    let key = TokenKey::from_target(&target());
    table.insert(
        key.clone(),
        token_claim("expiring", now + Duration::from_secs(10)),
        now,
    );
    assert!(table.get_mut(&key, now + Duration::from_secs(9)).is_some());
    assert!(table.get_mut(&key, now + Duration::from_secs(10)).is_none());
    assert_eq!(table.len(), 0);

    table.insert(
        key.clone(),
        token_claim("short", now + Duration::from_secs(5)),
        now,
    );
    let other = TokenKey::from_target(&target_with("other-ws", "runtime", 0, "remote-task"));
    table.insert(
        other.clone(),
        token_claim("long", now + Duration::from_secs(20)),
        now,
    );
    // Inserting after the short entry expired prunes it.
    let third = TokenKey::from_target(&target_with("ws", "runtime", 1, "remote-task"));
    table.insert(
        third,
        token_claim("later", now + Duration::from_secs(30)),
        now + Duration::from_secs(6),
    );
    assert_eq!(table.len(), 2);
    assert!(table.get_mut(&key, now + Duration::from_secs(6)).is_none());
    assert!(
        table
            .get_mut(&other, now + Duration::from_secs(6))
            .is_some()
    );
}

#[test]
fn token_table_capacity_evicts_the_earliest_expiring_entry() {
    let now = Instant::now();
    let mut table = TokenTable::new(2);
    let first = TokenKey::from_target(&target_with("ws", "runtime", 0, "task-a"));
    let second = TokenKey::from_target(&target_with("ws", "runtime", 0, "task-b"));
    let third = TokenKey::from_target(&target_with("ws", "runtime", 0, "task-c"));
    table.insert(
        first.clone(),
        token_claim("a", now + Duration::from_secs(10)),
        now,
    );
    table.insert(
        second.clone(),
        token_claim("b", now + Duration::from_secs(20)),
        now,
    );
    table.insert(
        third.clone(),
        token_claim("c", now + Duration::from_secs(30)),
        now,
    );
    assert_eq!(table.len(), 2);
    assert!(table.get_mut(&first, now).is_none());
    assert!(table.get_mut(&second, now).is_some());
    assert!(table.get_mut(&third, now).is_some());

    // Replacing an existing key at capacity does not evict another entry.
    table.insert(
        second.clone(),
        token_claim("b-2", now + Duration::from_secs(25)),
        now,
    );
    assert_eq!(table.len(), 2);
    assert_eq!(table.get_mut(&second, now).unwrap().token, "b-2");
    assert!(table.get_mut(&third, now).is_some());
}

#[test]
fn stored_claim_debug_redacts_the_task_token() {
    let claim = token_claim("mat_do_not_print", Instant::now() + Duration::from_secs(30));
    let debug = format!("{claim:?}");
    assert!(!debug.contains("mat_do_not_print"));
    assert!(debug.contains("<redacted>"));
}

// ---- claim mapping ----

#[test]
fn claim_mapping_accepts_valid_claim_and_defaults_schema_to_empty_array() {
    let now = Instant::now();
    let target = target();
    let (claim, stored) = map_claim(
        &target,
        daemon_task(),
        now,
        CLAIM_TTL,
        Negotiated::default(),
    )
    .unwrap();
    assert!(claim.target == target);
    assert_eq!(claim.agent_id, "agent");
    assert_eq!(claim.issue_id, "issue");
    assert_eq!(claim.flow_run_id, "flow-run");
    assert_eq!(claim.flow_node_id, "dev");
    assert_eq!(claim.flow_round, 2);
    assert_eq!(claim.content, "task body");
    assert_eq!(claim.output_schema.as_deref(), Some(&b"[]"[..]));
    assert_eq!(stored.token, "mat_secret_token");
    assert_eq!(stored.issue_id, "issue");
    assert_eq!(stored.agent_id, "agent");
    assert_eq!(stored.flow_run_id, "flow-run");
    assert_eq!(stored.flow_node_id, "dev");
    assert_eq!(stored.flow_round, 2);
    assert_eq!(stored.node_rules, claim.node_rules);
    assert_eq!(stored.schema.as_deref(), Some(&b"[]"[..]));
    assert!(stored.registered.is_none());
    assert_eq!(stored.expires_at, now + CLAIM_TTL);
    // E2 / E3: the task-row fields and the upstream files come through as answered.
    assert_eq!(claim.inputs.len(), 1);
    assert_eq!(claim.inputs[0].id, INPUT_ID);
    assert_eq!(claim.inputs[0].name, "设计说明.md");
    assert_eq!(claim.inputs[0].bytes, Some(1234));
    assert!(!claim.inputs_required);
    assert_eq!(claim.flow_node_run_id.as_deref(), Some("fnr"));
    assert_eq!(claim.auto_execute, Some(false));
    assert_eq!(claim.project_id.as_deref(), Some("project-1"));

    // Null output_schema is the same authoritative empty schema; round falls
    // back to task.flow_round and missing description becomes empty content.
    // A server before E3 answers without the task-row fields: none of them is invented.
    let mut task = daemon_task();
    task.issue_description = None;
    task.flow_round = Some(3);
    task.project_id = None;
    task.auto_execute = None;
    {
        let flow = task.flow.as_mut().unwrap();
        flow.round = None;
        flow.output_schema = Some(serde_json::Value::Null);
    }
    let (claim, stored) = map_claim(&target, task, now, CLAIM_TTL, Negotiated::default()).unwrap();
    assert_eq!(claim.flow_round, 3);
    assert_eq!(claim.content, "");
    assert_eq!(claim.output_schema.as_deref(), Some(&b"[]"[..]));
    assert_eq!(stored.flow_round, 3);
    assert_eq!(claim.auto_execute, None);
    assert_eq!(claim.project_id, None);
}

/// E0/E2: only a server that echoed `runtime-flow-file-delivery-v1` owes `flow.inputs`. For it a
/// missing key refuses the claim; for any other server the key is not required.
#[test]
fn claim_mapping_requires_inputs_only_when_the_registration_negotiated_them() {
    let now = Instant::now();
    let negotiated = Negotiated {
        file_delivery: true,
    };
    // The explicit empty list is a valid answer: there simply are no upstream files.
    let mut empty = daemon_task();
    empty.flow.as_mut().unwrap().inputs = Some(Vec::new());
    let (claim, stored) = map_claim(&target(), empty, now, CLAIM_TTL, negotiated).unwrap();
    assert!(claim.inputs.is_empty());
    assert!(claim.inputs_required);
    assert_eq!(
        claim.node_rules,
        NodeRules {
            can_fail: false,
            require_output: false,
            output_note: true,
            attachment_list: true,
        }
    );
    assert_eq!(stored.node_rules, claim.node_rules);

    // A missing key is "not loaded": refused, never read as "no inputs".
    let mut missing = daemon_task();
    missing.flow.as_mut().unwrap().inputs = None;
    assert_eq!(
        map_claim(&target(), missing, now, CLAIM_TTL, negotiated)
            .err()
            .expect("a claim without inputs is refused"),
        ClaimRejection::MissingInputs
    );
    // Without the capability the same answer is accepted with no inputs and no file list.
    let (claim, _) = map_claim(
        &target(),
        daemon_task(),
        now,
        CLAIM_TTL,
        Negotiated::default(),
    )
    .unwrap();
    assert!(!claim.node_rules.attachment_list);
}

/// Every upstream node's files keep the server's order; a node without files adds nothing.
#[test]
fn claim_mapping_flattens_the_inputs_of_every_upstream_node() {
    let mut task = daemon_task();
    task.flow.as_mut().unwrap().inputs = Some(vec![
        DaemonTaskFlowInput {
            attachments: vec![DaemonTaskFlowAttachment {
                id: "11111111-1111-4111-8111-111111111111".into(),
                filename: "a.md".into(),
                content_type: None,
                size_bytes: None,
            }],
            ..Default::default()
        },
        DaemonTaskFlowInput::default(),
        DaemonTaskFlowInput {
            attachments: vec![
                DaemonTaskFlowAttachment {
                    id: "22222222-2222-4222-8222-222222222222".into(),
                    filename: "../escape.md".into(),
                    content_type: None,
                    size_bytes: Some(7),
                },
                DaemonTaskFlowAttachment {
                    id: "44444444-4444-4444-8444-444444444444".into(),
                    filename: String::new(),
                    content_type: None,
                    size_bytes: Some(0),
                },
            ],
            ..Default::default()
        },
    ]);
    let (claim, _) = map_claim(
        &target(),
        task,
        Instant::now(),
        CLAIM_TTL,
        Negotiated::default(),
    )
    .unwrap();
    let listed: Vec<(&str, &str, Option<u64>)> = claim
        .inputs
        .iter()
        .map(|input| (input.id.as_str(), input.name.as_str(), input.bytes))
        .collect();
    assert_eq!(
        listed,
        [
            ("11111111-1111-4111-8111-111111111111", "a.md", None),
            (
                "22222222-2222-4222-8222-222222222222",
                "../escape.md",
                Some(7)
            ),
            ("44444444-4444-4444-8444-444444444444", "", Some(0)),
        ]
    );
}

/// E2: a file is written under the server's name, or under its attachment id when that
/// name is not one usable path component.
#[test]
fn input_file_name_falls_back_to_the_attachment_id() {
    let input = |name: &str| InputFile {
        id: INPUT_ID.into(),
        name: name.into(),
        bytes: None,
    };
    assert_eq!(input_file_name(&input("设计说明.md")), "设计说明.md");
    assert_eq!(
        input_file_name(&input("report (final).txt")),
        "report (final).txt"
    );
    for unusable in [
        "",
        "  ",
        "../escape.md",
        "a/b.md",
        "a\\b.md",
        "C:report.md",
        "trailing.",
        "nul\u{0}",
    ] {
        assert_eq!(input_file_name(&input(unusable)), INPUT_ID, "{unusable:?}");
    }
}

#[test]
fn free_output_claim_ignores_conflicting_schema_in_both_claims() {
    let mut task = daemon_task();
    let flow = task.flow.as_mut().unwrap();
    flow.require_output = Some(true);
    flow.output_schema = Some(json!([{"key": "summary", "type": "text", "required": true}]));
    let (claim, stored) = map_claim(
        &target(),
        task,
        Instant::now(),
        CLAIM_TTL,
        Negotiated::default(),
    )
    .unwrap();
    assert!(claim.node_rules.require_output);
    assert_eq!(claim.output_schema.as_deref(), Some(&b"[]"[..]));
    assert_eq!(stored.schema, claim.output_schema);
}

#[test]
fn claim_mapping_serializes_explicit_output_schema() {
    let schema = json!([{"key": "summary", "type": "text", "required": true}]);
    let mut task = daemon_task();
    let flow = task.flow.as_mut().unwrap();
    flow.output_schema = Some(schema.clone());
    flow.output_note = Some(false);
    let (claim, stored) = map_claim(
        &target(),
        task,
        Instant::now(),
        CLAIM_TTL,
        Negotiated::default(),
    )
    .unwrap();
    let expected = serde_json::to_vec(&schema).unwrap();
    assert!(!claim.node_rules.output_note);
    assert_eq!(stored.node_rules, claim.node_rules);
    assert_eq!(claim.output_schema.as_deref(), Some(expected.as_slice()));
    assert_eq!(stored.schema.as_deref(), Some(expected.as_slice()));
}

/// The claim says what the node allows: a node with a single round cannot conclude "fail",
/// and a node may require a written result (2026-12-26 reference: rounds_max, require_output).
#[test]
fn claim_mapping_takes_the_node_rules_from_the_claim() {
    let rules = |rounds_max: Option<u32>, require_output: Option<bool>| {
        let mut task = daemon_task();
        let flow = task.flow.as_mut().unwrap();
        flow.rounds_max = rounds_max;
        flow.require_output = require_output;
        map_claim(
            &target(),
            task,
            Instant::now(),
            CLAIM_TTL,
            Negotiated::default(),
        )
        .unwrap()
        .0
        .node_rules
    };
    assert_eq!(
        rules(Some(1), None),
        NodeRules {
            can_fail: false,
            require_output: false,
            output_note: true,
            attachment_list: false,
        }
    );
    assert_eq!(
        rules(Some(5), Some(true)),
        NodeRules {
            can_fail: true,
            require_output: true,
            output_note: true,
            attachment_list: false,
        }
    );
    // The server defaults to a single round. Only an explicit zero means unlimited.
    assert!(rules(Some(0), None).can_fail);
    assert!(!rules(None, None).can_fail);
}

#[test]
fn claim_mapping_rejects_incomplete_or_mismatched_tasks() {
    let mut task = daemon_task();
    task.id = Some("other-task".into());
    assert_eq!(rejected(task), ClaimRejection::IdentityMismatch);

    let mut task = daemon_task();
    task.id = None;
    assert_eq!(rejected(task), ClaimRejection::IdentityMismatch);

    let mut task = daemon_task();
    task.runtime_id = Some("other-runtime".into());
    assert_eq!(rejected(task), ClaimRejection::RuntimeMismatch);

    let mut task = daemon_task();
    task.workspace_id = Some("other-ws".into());
    assert_eq!(rejected(task), ClaimRejection::WorkspaceMismatch);

    let mut task = daemon_task();
    task.agent_id = None;
    assert_eq!(rejected(task), ClaimRejection::MissingAgent);

    let mut task = daemon_task();
    task.agent_id = Some("  ".into());
    assert_eq!(rejected(task), ClaimRejection::MissingAgent);

    let mut task = daemon_task();
    task.issue_id = None;
    assert_eq!(rejected(task), ClaimRejection::MissingIssue);

    let mut task = daemon_task();
    task.auth_token = None;
    assert_eq!(rejected(task), ClaimRejection::MissingToken);

    let mut task = daemon_task();
    task.auth_token = Some(String::new());
    assert_eq!(rejected(task), ClaimRejection::MissingToken);

    let mut task = daemon_task();
    task.flow = None;
    assert_eq!(rejected(task), ClaimRejection::MissingFlow);

    let mut task = daemon_task();
    task.flow.as_mut().unwrap().run = None;
    assert_eq!(rejected(task), ClaimRejection::MissingFlowRun);

    let mut task = daemon_task();
    task.flow.as_mut().unwrap().run.as_mut().unwrap().id = Some(" ".into());
    assert_eq!(rejected(task), ClaimRejection::MissingFlowRun);

    let mut task = daemon_task();
    task.flow.as_mut().unwrap().node = None;
    assert_eq!(rejected(task), ClaimRejection::MissingFlowNode);

    let mut task = daemon_task();
    task.flow.as_mut().unwrap().node.as_mut().unwrap().id = None;
    assert_eq!(rejected(task), ClaimRejection::MissingFlowNode);

    let mut task = daemon_task();
    task.flow_round = None;
    task.flow.as_mut().unwrap().round = Some(0);
    assert_eq!(rejected(task), ClaimRejection::InvalidRound);

    let mut task = daemon_task();
    task.flow_round = Some(0);
    task.flow.as_mut().unwrap().round = None;
    assert_eq!(rejected(task), ClaimRejection::InvalidRound);

    let mut task = daemon_task();
    task.flow_round = None;
    task.flow.as_mut().unwrap().round = None;
    assert_eq!(rejected(task), ClaimRejection::InvalidRound);

    // Successfully mapped task returns None only for valid input.
    assert!(
        map_claim(
            &target(),
            daemon_task(),
            Instant::now(),
            CLAIM_TTL,
            Negotiated::default()
        )
        .is_ok()
    );
}

// ---- submission mapping ----

#[test]
fn submission_mapping_serializes_pass_fields_and_empty_output() {
    let mut fields = DeliveryFields::new();
    fields.insert("count".into(), FieldValue::Number(Number::from(7)));
    fields.insert("text".into(), FieldValue::Text("hello".into()));
    fields.insert(
        "file".into(),
        FieldValue::File("00000000-0000-4000-8000-000000000001".into()),
    );
    fields.insert(
        "link".into(),
        FieldValue::Text("https://example.invalid/ref".into()),
    );
    let pass = Delivery::Pass {
        fields: fields.clone(),
        note: Some("done".into()),
    };
    let SubmissionBody::Complete(body) = map_submission(&pass).unwrap() else {
        panic!("pass must map to flow complete");
    };
    assert_eq!(
        serde_json::to_value(&body).unwrap(),
        json!({
            "fields": {
                "count": 7,
                "text": "hello",
                "file": "00000000-0000-4000-8000-000000000001",
                "link": "https://example.invalid/ref"
            },
            "note": "done"
        })
    );
    assert_eq!(fields_to_json(&fields).len(), 4);

    let empty = Delivery::Pass {
        fields: DeliveryFields::new(),
        note: None,
    };
    let SubmissionBody::Complete(body) = map_submission(&empty).unwrap() else {
        panic!("empty pass must map to flow complete");
    };
    assert_eq!(serde_json::to_value(&body).unwrap(), json!({}));
}

#[test]
fn submission_mapping_serializes_fail_reason_bug_ids_and_refuses_defects() {
    let bug_a = Uuid::parse_str("00000000-0000-4000-8000-00000000000a").unwrap();
    let bug_b = Uuid::parse_str("00000000-0000-4000-8000-00000000000b").unwrap();
    let mut fields = DeliveryFields::new();
    fields.insert("summary".into(), FieldValue::Text("failed".into()));
    let fail = Delivery::Fail {
        fields,
        note: Some("try again".into()),
        reason: "missing result".into(),
        defects: vec![],
        bug_ids: vec![bug_b, bug_a],
    };
    let SubmissionBody::RoundFail(body) = map_submission(&fail).unwrap() else {
        panic!("fail must map to round conclusion");
    };
    let value = serde_json::to_value(&body).unwrap();
    assert_eq!(value["reason"], "missing result");
    assert_eq!(
        value["bug_ids"],
        json!([bug_b.to_string(), bug_a.to_string()])
    );
    assert_eq!(value["fields"], json!({"summary": "failed"}));
    assert_eq!(value["note"], "try again");

    let with_defects = Delivery::Fail {
        fields: DeliveryFields::new(),
        note: None,
        reason: "missing result".into(),
        defects: vec![NewDefect {
            title: "defect".into(),
            severity: DefectSeverity::Major,
            found_stage: FoundStage::Dev,
            description: None,
        }],
        bug_ids: vec![],
    };
    assert!(map_submission(&with_defects).is_none());

    let empty = Delivery::Fail {
        fields: DeliveryFields::new(),
        note: None,
        reason: "missing result".into(),
        defects: vec![],
        bug_ids: vec![],
    };
    let SubmissionBody::RoundFail(body) = map_submission(&empty).unwrap() else {
        panic!("empty fail must map to round conclusion");
    };
    assert_eq!(
        serde_json::to_value(&body).unwrap(),
        json!({"reason": "missing result", "bug_ids": []})
    );
}

#[test]
fn blocked_submission_maps_all_categories() {
    let upstream = Delivery::Blocked {
        category: BlockCategory::Upstream,
        reason: "waiting upstream".into(),
    };
    let SubmissionBody::Blocked(body) = map_submission(&upstream).unwrap() else {
        panic!("blocked must map to issue status update");
    };
    assert_eq!(
        serde_json::to_value(&body).unwrap(),
        json!({
            "status": "blocked",
            "block_category": "upstream",
            "block_reason": "waiting upstream"
        })
    );

    let issue_id = Uuid::parse_str("00000000-0000-4000-8000-0000000000cc").unwrap();
    let issue = Delivery::Blocked {
        category: BlockCategory::Issue(issue_id),
        reason: "blocked by issue".into(),
    };
    let SubmissionBody::Blocked(body) = map_submission(&issue).unwrap() else {
        panic!("blocked must map to issue status update");
    };
    assert_eq!(
        serde_json::to_value(&body).unwrap(),
        json!({
            "status": "blocked",
            "block_category": "issue",
            "block_reason": "blocked by issue",
            "block_issue_id": issue_id.to_string()
        })
    );

    let other = Delivery::Blocked {
        category: BlockCategory::Other,
        reason: "other reason".into(),
    };
    let SubmissionBody::Blocked(body) = map_submission(&other).unwrap() else {
        panic!("blocked must map to issue status update");
    };
    assert_eq!(
        serde_json::to_value(&body).unwrap(),
        json!({
            "status": "blocked",
            "block_category": "other",
            "block_reason": "other reason"
        })
    );
}

/// Every conclusion names the claimed node (2026-12-25 reference 3.5).
#[test]
fn submission_body_names_the_claimed_node_in_every_form() {
    let pass = Delivery::Pass {
        fields: DeliveryFields::new(),
        note: None,
    };
    let mut body = map_submission(&pass).unwrap();
    body.set_node_id("node-1");
    assert_eq!(body.node_id(), "node-1");

    let fail = Delivery::Fail {
        fields: DeliveryFields::new(),
        note: None,
        reason: "reason".into(),
        defects: vec![],
        bug_ids: vec![],
    };
    let mut body = map_submission(&fail).unwrap();
    body.set_node_id("node-1");
    assert_eq!(body.node_id(), "node-1");

    let blocked = Delivery::Blocked {
        category: BlockCategory::Other,
        reason: "reason".into(),
    };
    let mut body = map_submission(&blocked).unwrap();
    body.set_node_id("node-1");
    assert_eq!(body.node_id(), "node-1");
}

/// E1: a pass and a fail carry the attachment list that binds their files; a block never does.
#[test]
fn submission_body_carries_the_attachment_list_for_pass_and_fail_only() {
    let ids = vec![
        "11111111-1111-4111-8111-111111111111".to_owned(),
        "22222222-2222-4222-8222-222222222222".to_owned(),
    ];
    let pass = Delivery::Pass {
        fields: DeliveryFields::new(),
        note: None,
    };
    // Without a list the key is not sent at all.
    let SubmissionBody::Complete(body) = map_submission(&pass).unwrap() else {
        panic!("pass must map to flow complete");
    };
    assert_eq!(serde_json::to_value(&body).unwrap(), json!({}));
    let mut body = map_submission(&pass).unwrap();
    body.set_attachment_ids(ids.clone());
    let SubmissionBody::Complete(body) = body else {
        panic!("pass must map to flow complete");
    };
    assert_eq!(
        serde_json::to_value(&body).unwrap(),
        json!({"attachment_ids": ids})
    );

    let fail = Delivery::Fail {
        fields: DeliveryFields::new(),
        note: None,
        reason: "reason".into(),
        defects: vec![],
        bug_ids: vec![],
    };
    let mut body = map_submission(&fail).unwrap();
    body.set_attachment_ids(ids.clone());
    let SubmissionBody::RoundFail(body) = body else {
        panic!("fail must map to round conclusion");
    };
    assert_eq!(
        serde_json::to_value(&body).unwrap(),
        json!({"reason": "reason", "bug_ids": [], "attachment_ids": ids})
    );

    let blocked = Delivery::Blocked {
        category: BlockCategory::Other,
        reason: "reason".into(),
    };
    let mut body = map_submission(&blocked).unwrap();
    body.set_attachment_ids(ids);
    let SubmissionBody::Blocked(body) = body else {
        panic!("blocked must map to issue status update");
    };
    assert!(
        serde_json::to_value(&body)
            .unwrap()
            .get("attachment_ids")
            .is_none()
    );
}

/// T2: the task status says whether the server still holds the task for this runtime.
#[test]
fn task_live_ends_on_a_terminal_status_or_an_unknown_task() {
    assert_eq!(task_live_from_status(Some("running")), Some(true));
    for other in [
        "queued",
        "dispatched",
        "waiting_local_directory",
        "deferred",
    ] {
        assert_eq!(task_live_from_status(Some(other)), None, "{other}");
    }
    for terminal in ["completed", "failed", "cancelled"] {
        assert_eq!(
            task_live_from_status(Some(terminal)),
            Some(false),
            "{terminal}"
        );
    }
    // 404: the server no longer knows the task, so it cannot hold it for this runtime.
    assert_eq!(task_live_from_status(None), Some(false));
}

#[test]
fn free_output_readback_uses_claim_rules_or_unambiguous_wire_shape() {
    let read = |rules, output| {
        let detail =
            serde_json::from_value(json!({"flow":{"nodes":[{"id":"n", "output":output}]}}))
                .unwrap();
        node_state_from_issue(&detail, rules, "n")
    };
    let free = Some(NodeRules {
        require_output: true,
        ..Default::default()
    });
    let structured = Some(NodeRules::default());
    let note = json!({"note":"optional"});
    assert_eq!(read(free, note.clone()), None);
    assert_eq!(read(structured, json!({"text":"free"})), None);
    for rules in [structured, None] {
        assert_eq!(
            read(rules, note.clone()).unwrap().note.as_deref(),
            Some("optional")
        );
    }
    assert_eq!(
        read(None, json!({"text":"free"})).unwrap().note.as_deref(),
        Some("free")
    );
    assert_eq!(read(None, json!({"text":"free", "note":"ambiguous"})), None);
}

/// T4: the claimed node is found by its id or by its key and reported as the issue lists it.
#[test]
fn node_state_is_read_from_the_issue_by_node_id_or_key() {
    let done = DaemonIssueNode {
        id: Some("n1".into()),
        key: Some("dev".into()),
        state: "done".into(),
        round: Some(3),
        conclusion: Some("passed".into()),
        task: Some(DaemonIssueNodeTask {
            id: Some("remote-task".into()),
            status: Some("completed".into()),
        }),
        output: Some(DaemonIssueNodeOutput {
            attachments: Some(vec![DaemonIssueAttachment {
                id: Some(INPUT_ID.into()),
                ..Default::default()
            }]),
            fields: Some(json!({"report": INPUT_ID})),
            note: Some("done".into()),
            text: None,
        }),
    };
    let waiting = DaemonIssueNode {
        id: Some("n2".into()),
        key: None,
        state: "pending".into(),
        ..Default::default()
    };
    let mut detail = DaemonIssueDetail::default();
    detail.flow = Some(DaemonIssueFlow {
        nodes: vec![done, waiting],
        ..Default::default()
    });
    let expected = NodeState {
        task_id: Some("remote-task".into()),
        attachment_ids: Some(vec![INPUT_ID.into()]),
        state: "done".into(),
        round: Some(3),
        conclusion: Some("passed".into()),
        fields: Some(json!({"report": INPUT_ID})),
        note: Some("done".into()),
    };
    assert_eq!(
        node_state_from_issue(&detail, None, "n1"),
        Some(expected.clone())
    );
    assert_eq!(node_state_from_issue(&detail, None, "dev"), Some(expected));
    // A round still waiting for its executor has a state and nothing else.
    let pending = node_state_from_issue(&detail, None, "n2").unwrap();
    assert_eq!(pending.state, "pending");
    assert_eq!(pending.task_id, None);
    assert_eq!(pending.attachment_ids, None);
    assert_eq!(
        (
            pending.round,
            pending.conclusion,
            pending.fields,
            pending.note
        ),
        (None, None, None, None)
    );
    // A node the issue does not list, or an issue outside any workflow.
    assert_eq!(node_state_from_issue(&detail, None, "unknown"), None);
    assert_eq!(node_state_from_issue(&detail, None, "n"), None);
    assert_eq!(
        node_state_from_issue(&DaemonIssueDetail::default(), None, "dev"),
        None
    );
}

#[test]
fn run_notice_is_scoped_to_the_registered_uuids_and_registration() {
    let app = tauri::test::mock_app();
    let (shared, registration_id) = manage_shared(&app);
    let gateway = HttpGateway::new(app.handle().clone());
    let target = target();
    let task = delivery_task(&target);
    let owner = &task.owner;
    let now = Instant::now();
    let (claim, mut stored) = map_claim(
        &target,
        daemon_task(),
        now,
        CLAIM_TTL,
        Negotiated::default(),
    )
    .unwrap();
    stored.registration_id = registration_id.clone();
    assert!(apply_registration(&mut stored, &target, &task));
    gateway
        .claims
        .lock()
        .unwrap()
        .insert(TokenKey::from_target(&target), stored, now);
    // Registered is not necessarily started: cancellation polling begins only
    // once the prepare lease has ended on a confirmed start.
    assert!(gateway.started_claims().is_empty());
    gateway
        .claims
        .lock()
        .unwrap()
        .stop_lease(&TokenKey::from_target(&target));
    gateway.abandon_unstarted(&target, &registration_id);
    assert!(gateway.started_claims() == [target.clone()]);
    let lookup = |project, task, run| gateway.registered_task(project, task, run);
    assert!(lookup(&owner.project_id, &owner.task_uuid, &owner.run_uuid).as_ref() == Some(&target));
    assert!(lookup("different", &owner.task_uuid, &owner.run_uuid).is_none());
    assert!(lookup(&owner.project_id, "different", &owner.run_uuid).is_none());
    assert!(lookup(&owner.project_id, &owner.task_uuid, "different").is_none());
    assert_eq!(gateway.node_rules(&target), Some(claim.node_rules));
    shared.lock().unwrap().set_runtime_id_with_capabilities(
        "ws",
        "runtime",
        vec![RUNTIME_TASK_DELIVERY_V1.into()],
    );
    assert!(lookup(&owner.project_id, &owner.task_uuid, &owner.run_uuid).is_none());
    assert!(!gateway.holds_claim(&target));
    assert!(gateway.started_claims().is_empty());
}

#[test]
fn started_claims_excludes_expired_and_forgotten_targets() {
    let app = tauri::test::mock_app();
    let (_shared, registration_id) = manage_shared(&app);
    let gateway = HttpGateway::new(app.handle().clone());
    let target = target();
    let now = Instant::now();
    for expired in [true, false] {
        let (_, mut stored) = map_claim(
            &target,
            daemon_task(),
            now,
            CLAIM_TTL,
            Negotiated::default(),
        )
        .unwrap();
        stored.registration_id = registration_id.clone();
        assert!(apply_registration(
            &mut stored,
            &target,
            &delivery_task(&target)
        ));
        if expired {
            stored.expires_at = now;
        }
        let key = TokenKey::from_target(&target);
        let mut table = gateway.claims.lock().unwrap();
        table.insert(key.clone(), stored, now);
        table.stop_lease(&key);
        drop(table);
        assert_eq!(gateway.started_claims().is_empty(), expired);
        gateway.forget_claim(&target);
        assert!(gateway.started_claims().is_empty());
    }
}

#[test]
fn send_refuses_unknown_claim_and_unsubmitted_defects_without_network() {
    let app = tauri::test::mock_app();
    let (shared, registration_id) = manage_shared(&app);
    let gateway = HttpGateway::new(app.handle().clone());
    let target = target();
    let task = delivery_task(&target);
    let pass = Delivery::Pass {
        fields: DeliveryFields::new(),
        note: None,
    };

    // No claim for this target.
    assert_eq!(
        gateway.send(&target, request_with(&task, &pass)),
        SubmissionReply::Rejected
    );

    let now = Instant::now();
    let key = TokenKey::from_target(&target);
    let (_, stored) = map_claim(
        &target,
        daemon_task(),
        now,
        CLAIM_TTL,
        Negotiated::default(),
    )
    .unwrap();
    gateway
        .claims
        .lock()
        .unwrap()
        .insert(key.clone(), stored, now);
    // Claimed but not registered: live and send must refuse. Send still drops
    // the claim when its pre-send started_task_matches check fails.
    assert!(!gateway.live(&target, &task, Some(b"[]")));
    assert_eq!(
        gateway.send(&target, request_with(&task, &pass)),
        SubmissionReply::Rejected
    );
    assert!(gateway.claims.lock().unwrap().get(&key, now).is_none());

    let (_, mut stored) = map_claim(
        &target,
        daemon_task(),
        now,
        CLAIM_TTL,
        Negotiated::default(),
    )
    .unwrap();
    assert!(apply_registration(&mut stored, &target, &task));
    stored.registration_id = registration_id.clone();
    gateway
        .claims
        .lock()
        .unwrap()
        .insert(key.clone(), stored, now);

    // Defects still present locally: refuse and never send; the in-memory
    // claim stays for a same-process manual continuation.
    let defects = Delivery::Fail {
        fields: DeliveryFields::new(),
        note: None,
        reason: "missing result".into(),
        defects: vec![NewDefect {
            title: "defect".into(),
            severity: DefectSeverity::Major,
            found_stage: FoundStage::Dev,
            description: None,
        }],
        bug_ids: vec![],
    };
    let reply = gateway.send(&target, request_with(&task, &defects));
    assert_eq!(reply, SubmissionReply::Rejected);
    assert!(gateway.claims.lock().unwrap().get(&key, now).is_some());

    // Send path without a PAT client fails closed and keeps the claim for a
    // same-process manual continuation.
    let now = Instant::now();
    let (_, mut stored) = map_claim(
        &target,
        daemon_task(),
        now,
        CLAIM_TTL,
        Negotiated::default(),
    )
    .unwrap();
    assert!(apply_registration(&mut stored, &target, &task));
    stored.registration_id = registration_id.clone();
    gateway
        .claims
        .lock()
        .unwrap()
        .insert(key.clone(), stored, now);
    assert_eq!(
        gateway.send(&target, request_with(&task, &pass)),
        SubmissionReply::Rejected
    );
    assert!(gateway.claims.lock().unwrap().get(&key, now).is_some());

    // Replacing the registration instance (same runtime_id) invalidates the
    // retained in-memory claim; failed use clears the stale entry.
    shared.lock().unwrap().set_runtime_id_with_capabilities(
        "ws",
        "runtime",
        vec![RUNTIME_TASK_DELIVERY_V1.to_string()],
    );
    assert_ne!(
        shared.lock().unwrap().runtime_ids["ws"].registration_id,
        registration_id
    );
    assert!(!gateway.live(&target, &task, Some(b"[]")));
    assert_eq!(
        gateway.send(&target, request_with(&task, &pass)),
        SubmissionReply::Rejected
    );
    assert!(gateway.claims.lock().unwrap().get(&key, now).is_none());
}

#[test]
fn claims_are_retained_after_every_non_accepted_send_reply() {
    assert!(!retain_claim_after_send(SubmissionReply::Accepted));
    assert!(retain_claim_after_send(SubmissionReply::Rejected));
    assert!(retain_claim_after_send(
        SubmissionReply::ConclusionRejected {
            http: 422,
            server_code: Some("invalid_attachment_id"),
        }
    ));
    assert!(retain_claim_after_send(SubmissionReply::Unknown));
}

#[test]
fn write_outcomes_map_to_submission_replies() {
    assert_eq!(
        submission_reply(DaemonWriteOutcome::Accepted),
        SubmissionReply::Accepted
    );
    assert_eq!(
        submission_reply(DaemonWriteOutcome::Rejected),
        SubmissionReply::Rejected
    );
    assert_eq!(
        submission_reply(DaemonWriteOutcome::Unknown),
        SubmissionReply::Unknown
    );
    assert_eq!(
        submission_reply(DaemonWriteOutcome::LockTimeout),
        SubmissionReply::Rejected
    );
    assert_eq!(
        submission_reply(DaemonWriteOutcome::AnchorMismatch),
        SubmissionReply::Rejected
    );
}

// ---- stored claim/task matching ----

#[test]
fn stored_task_matching_and_registration_reject_identity_mismatches() {
    let target = target();
    let now = Instant::now();
    let (_, mut stored) = map_claim(
        &target,
        daemon_task(),
        now,
        CLAIM_TTL,
        Negotiated::default(),
    )
    .unwrap();
    let task = delivery_task(&target);
    assert!(!started_task_matches(&stored, &target, &task));
    assert!(apply_registration(&mut stored, &target, &task));
    assert!(started_task_matches(&stored, &target, &task));
    // Exact re-registration is idempotent.
    assert!(apply_registration(&mut stored, &target, &task));

    let mut mismatched = task.clone();
    mismatched.owner.issue_id = Some("other-issue".into());
    assert!(!started_task_matches(&stored, &target, &mismatched));
    mismatched.owner.issue_id = None;
    assert!(!started_task_matches(&stored, &target, &mismatched));

    let mut project = task.clone();
    project.owner.project_id = "other-project".into();
    assert!(!started_task_matches(&stored, &target, &project));

    let mut task_uuid = task.clone();
    task_uuid.owner.task_uuid = "other-task-uuid".into();
    assert!(!started_task_matches(&stored, &target, &task_uuid));

    let mut run_uuid = task.clone();
    run_uuid.owner.run_uuid = "other-run-uuid".into();
    assert!(!started_task_matches(&stored, &target, &run_uuid));

    let mut flow = task.clone();
    flow.flow_round += 1;
    assert!(!started_task_matches(&stored, &target, &flow));

    let other_target = target_with("other-ws", "runtime", 0, "remote-task");
    assert!(!started_task_matches(&stored, &other_target, &task));

    // An already registered mapping cannot be overwritten by another project.
    assert!(!apply_registration(&mut stored, &target, &project));
    assert_eq!(stored.registered.as_ref().unwrap().project_id, "project");

    // Incomplete local mapping is rejected.
    let mut blank = task.clone();
    blank.owner.run_uuid = " ".into();
    assert!(!apply_registration(&mut stored, &target, &blank));
}

#[test]
fn live_requires_matching_task_and_raw_schema_and_drops_expired_claims() {
    let app = tauri::test::mock_app();
    let (shared, registration_id) = manage_shared(&app);
    let gateway = HttpGateway::new(app.handle().clone());
    let target = target();
    let task = delivery_task(&target);
    let key = TokenKey::from_target(&target);
    let now = Instant::now();

    let (_, mut stored) = map_claim(
        &target,
        daemon_task(),
        now,
        CLAIM_TTL,
        Negotiated::default(),
    )
    .unwrap();
    assert!(apply_registration(&mut stored, &target, &task));
    stored.registration_id = registration_id.clone();
    gateway
        .claims
        .lock()
        .unwrap()
        .insert(key.clone(), stored, now);
    assert!(gateway.live(&target, &task, Some(b"[]")));
    assert!(!gateway.live(&target, &task, None));
    assert!(!gateway.live(&target, &task, Some(b"[1]")));
    let mut wrong_issue = task.clone();
    wrong_issue.owner.issue_id = Some("other-issue".into());
    assert!(!gateway.live(&target, &wrong_issue, Some(b"[]")));

    let explicit = json!({"type": "object"});
    let mut explicit_task = daemon_task();
    explicit_task.flow.as_mut().unwrap().output_schema = Some(explicit.clone());
    let (_, mut stored) = map_claim(
        &target,
        explicit_task,
        now,
        CLAIM_TTL,
        Negotiated::default(),
    )
    .unwrap();
    assert!(apply_registration(&mut stored, &target, &task));
    stored.registration_id = registration_id.clone();
    gateway
        .claims
        .lock()
        .unwrap()
        .insert(key.clone(), stored, now);
    let schema = serde_json::to_vec(&explicit).unwrap();
    assert!(gateway.live(&target, &task, Some(&schema)));
    assert!(!gateway.live(&target, &task, Some(b"[]")));

    let (_, mut expired) = map_claim(
        &target,
        daemon_task(),
        now,
        Duration::ZERO,
        Negotiated::default(),
    )
    .unwrap();
    assert!(apply_registration(&mut expired, &target, &task));
    expired.registration_id = registration_id.clone();
    gateway
        .claims
        .lock()
        .unwrap()
        .insert(key.clone(), expired, now);
    assert!(!gateway.live(&target, &task, Some(b"[]")));
    assert_eq!(gateway.claims.lock().unwrap().len(), 0);

    assert!(!gateway.live(
        &target_with("ws", "runtime", 1, "remote-task"),
        &task,
        Some(b"[]")
    ));

    let (_, mut stored) = map_claim(
        &target,
        daemon_task(),
        now,
        CLAIM_TTL,
        Negotiated::default(),
    )
    .unwrap();
    assert!(apply_registration(&mut stored, &target, &task));
    stored.registration_id = registration_id;
    gateway
        .claims
        .lock()
        .unwrap()
        .insert(key.clone(), stored, now);
    assert!(gateway.live(&target, &task, Some(b"[]")));
    shared.lock().unwrap().set_runtime_id_with_capabilities(
        "ws",
        "runtime",
        vec![RUNTIME_TASK_DELIVERY_V1.to_string()],
    );
    assert!(
        !gateway.live(&target, &task, Some(b"[]")),
        "a replacement registration instance invalidates the retained claim"
    );
}

#[test]
fn start_fails_closed_without_registered_claim_or_pat_client() {
    let app = tauri::test::mock_app();
    let (_, registration_id) = manage_shared(&app);
    let gateway = HttpGateway::new(app.handle().clone());
    let target = target();
    let task = delivery_task(&target);
    assert!(!gateway.start(&target, &task));

    let now = Instant::now();
    let key = TokenKey::from_target(&target);
    let (_, stored) = map_claim(
        &target,
        daemon_task(),
        now,
        CLAIM_TTL,
        Negotiated::default(),
    )
    .unwrap();
    gateway
        .claims
        .lock()
        .unwrap()
        .insert(key.clone(), stored, now);
    // Claimed but not registered yet.
    assert!(!gateway.start(&target, &task));
    let mut wrong_issue = task.clone();
    wrong_issue.owner.issue_id = Some("other-issue".into());
    assert!(!gateway.start(&target, &wrong_issue));
    assert!(gateway.claims.lock().unwrap().get(&key, now).is_none());

    let (_, mut stored) = map_claim(
        &target,
        daemon_task(),
        now,
        CLAIM_TTL,
        Negotiated::default(),
    )
    .unwrap();
    assert!(apply_registration(&mut stored, &target, &task));
    stored.registration_id = registration_id;
    gateway
        .claims
        .lock()
        .unwrap()
        .insert(key.clone(), stored, now);
    // Registered claim without a DesktopState PAT client fails closed without
    // touching the network and drops the local claim.
    assert!(!gateway.start(&target, &task));
    assert!(gateway.claims.lock().unwrap().get(&key, now).is_none());
}

#[test]
fn start_convergence_handles_confirmed_dispatched_and_unknown_statuses() {
    for outcome in [DaemonWriteOutcome::Rejected, DaemonWriteOutcome::Unknown] {
        assert_eq!(
            start_action(outcome, Ok(Some("running"))),
            StartAction::Confirmed
        );
        assert_eq!(
            start_action(outcome, Ok(Some("dispatched"))),
            StartAction::Release
        );
        assert_eq!(
            start_action(outcome, Ok(Some("completed"))),
            StartAction::Fail
        );
        assert_eq!(start_action(outcome, Ok(Some("failed"))), StartAction::Fail);
        assert_eq!(start_action(outcome, Ok(None)), StartAction::Fail);
        // Unknown status must never trigger a remote release.
        assert_eq!(start_action(outcome, Err(())), StartAction::Fail);
    }
    assert_eq!(
        start_action(DaemonWriteOutcome::Accepted, Err(())),
        StartAction::Confirmed
    );
}

// ---- local readiness / capability gates ----

#[test]
fn http_gateway_ready_fails_closed_without_desktop_config() {
    let app = tauri::test::mock_app();
    let shared = shared_state();
    shared.lock().unwrap().set_runtime_id_with_capabilities(
        "ws",
        "runtime",
        vec![RUNTIME_TASK_DELIVERY_V1.to_string()],
    );
    app.manage(shared);
    let gateway = HttpGateway::new(app.handle().clone());
    assert!(gateway.ready(&target()).is_err());
    assert!(gateway.claim_queued(&target(), Some("reg")).is_err());
}

#[test]
fn registration_execution_enabled_checks_id_and_capability() {
    let enabled = RuntimeRegistration {
        runtime_id: "runtime".into(),
        registration_id: "reg".into(),
        enabled_capabilities: vec![RUNTIME_TASK_DELIVERY_V1.to_string()],
    };
    assert!(registration_execution_enabled(Some(&enabled), "reg"));
    assert!(!registration_execution_enabled(Some(&enabled), "other"));
    assert!(!registration_execution_enabled(None, "reg"));
    let disabled = RuntimeRegistration {
        runtime_id: "runtime".into(),
        registration_id: "reg".into(),
        enabled_capabilities: vec![],
    };
    assert!(!registration_execution_enabled(Some(&disabled), "reg"));
}

/// E0: what a claim may require follows the capabilities the server echoed for the
/// registration instance. Anything not echoed, or echoed for another instance, is unsupported.
#[test]
fn negotiated_capabilities_come_from_the_registration_instance() {
    let registration = |enabled: &[&str]| RuntimeRegistration {
        runtime_id: "runtime".into(),
        registration_id: "reg".into(),
        enabled_capabilities: enabled.iter().map(|key| key.to_string()).collect(),
    };
    assert_eq!(Negotiated::of(&registration(&[])), Negotiated::default());
    assert_eq!(
        Negotiated::of(&registration(&[RUNTIME_TASK_DELIVERY_V1])),
        Negotiated::default()
    );
    let auto = registration(&[RUNTIME_TASK_DELIVERY_V1, "runtime-flow-auto-execute-v1"]);
    assert!(!Negotiated::of(&auto).file_delivery);
    let files = registration(&[RUNTIME_TASK_DELIVERY_V1, "runtime-flow-file-delivery-v1"]);
    assert!(Negotiated::of(&files).file_delivery);
}

#[test]
fn execution_enabled_requires_installed_gateway_matching_registration_and_capability() {
    let app = tauri::test::mock_app();
    let shared = shared_state();
    app.manage(shared.clone());
    shared.lock().unwrap().set_runtime_id_with_capabilities(
        "ws",
        "runtime",
        vec![RUNTIME_TASK_DELIVERY_V1.to_string()],
    );
    let registration_id = shared.lock().unwrap().runtime_ids["ws"]
        .registration_id
        .clone();

    // Without an installed Gateway the capability alone is insufficient.
    assert!(!execution_enabled(app.handle(), "ws", &registration_id));

    app.manage::<Arc<dyn Gateway>>(Arc::new(DummyGateway));
    assert!(execution_enabled(app.handle(), "ws", &registration_id));
    assert!(!execution_enabled(app.handle(), "ws", "other-registration"));
    assert!(!execution_enabled(
        app.handle(),
        "other-ws",
        &registration_id
    ));

    // Replacement registration without the enabled capability is refused.
    shared.lock().unwrap().set_runtime_id("ws", "runtime");
    let no_capability = shared.lock().unwrap().runtime_ids["ws"]
        .registration_id
        .clone();
    assert!(!execution_enabled(app.handle(), "ws", &no_capability));
    assert!(!execution_enabled(app.handle(), "ws", &registration_id));

    // Lock contention fails closed, then recovers once the lock is released.
    shared.lock().unwrap().set_runtime_id_with_capabilities(
        "ws",
        "runtime",
        vec![RUNTIME_TASK_DELIVERY_V1.to_string()],
    );
    let current = shared.lock().unwrap().runtime_ids["ws"]
        .registration_id
        .clone();
    let guard = shared.lock().unwrap();
    assert!(!execution_enabled(app.handle(), "ws", &current));
    drop(guard);
    assert!(execution_enabled(app.handle(), "ws", &current));
}

// ---- resource verification / upload / defect creation ----

struct PanicReader;

impl Read for PanicReader {
    fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
        panic!("upload must not read local bytes when the claim or client is invalid");
    }
}

fn verify_with(
    gateway: &HttpGateway<tauri::test::MockRuntime>,
    target: &Target,
    task: &DeliveryTask,
    references: &BTreeSet<ResourceRef>,
) -> Result<VerificationEvidence, VerificationError> {
    gateway.verify(
        target,
        VerificationRequest {
            task,
            revision: 3,
            references,
        },
    )
}

#[test]
fn verification_decision_resolves_attachments_open_defects_and_blocking_issues() {
    let attachment = Uuid::parse_str("11111111-1111-4111-8111-111111111111").unwrap();
    let defect = Uuid::parse_str("22222222-2222-4222-8222-222222222222").unwrap();
    let blocking = Uuid::parse_str("33333333-3333-4333-8333-333333333333").unwrap();
    let references = BTreeSet::from([
        ResourceRef::Attachment(attachment),
        ResourceRef::Defect(defect),
        ResourceRef::BlockingIssue(blocking),
    ]);
    let attachments = BTreeSet::from([attachment]);
    let open_defects = BTreeSet::from([defect]);
    let blocking_issues = BTreeMap::from([(blocking, true)]);

    // All present: bindings follow reference order and belong to the task issue.
    let bindings = evaluate_verification(
        &references,
        "issue-1",
        &attachments,
        &open_defects,
        &blocking_issues,
    )
    .ok()
    .expect("all references verified");
    let expected = [
        ResourceRef::Attachment(attachment),
        ResourceRef::Defect(defect),
        ResourceRef::BlockingIssue(blocking),
    ];
    assert_eq!(bindings.len(), expected.len());
    for (binding, reference) in bindings.iter().zip(expected) {
        assert_eq!(binding.reference, reference);
        assert_eq!(binding.issue_id, "issue-1");
    }

    // Empty references produce no bindings without consulting any surface.
    assert!(
        evaluate_verification(
            &BTreeSet::new(),
            "issue-1",
            &BTreeSet::new(),
            &BTreeSet::new(),
            &BTreeMap::new(),
        )
        .ok()
        .expect("empty references verified")
        .is_empty()
    );

    // Missing attachment, missing/closed defect and missing blocking issue all
    // fail as Unverified.
    assert_eq!(
        evaluate_verification(
            &references,
            "issue-1",
            &BTreeSet::new(),
            &open_defects,
            &blocking_issues,
        )
        .err(),
        Some(VerificationError::Unverified)
    );
    assert_eq!(
        evaluate_verification(
            &references,
            "issue-1",
            &attachments,
            &BTreeSet::new(),
            &blocking_issues,
        )
        .err(),
        Some(VerificationError::Unverified)
    );
    assert_eq!(
        evaluate_verification(
            &references,
            "issue-1",
            &attachments,
            &open_defects,
            &BTreeMap::from([(blocking, false)]),
        )
        .err(),
        Some(VerificationError::Unverified)
    );
    assert_eq!(
        evaluate_verification(
            &references,
            "issue-1",
            &attachments,
            &open_defects,
            &BTreeMap::new(),
        )
        .err(),
        Some(VerificationError::Unverified)
    );
}

#[test]
fn daemon_issue_resources_are_normalized_and_filtered() {
    let attachment = Uuid::parse_str("11111111-1111-4111-8111-111111111111").unwrap();
    let attachments = vec![
        DaemonIssueAttachment {
            id: Some(attachment.to_string().to_uppercase()),
            filename: Some("report.pdf".into()),
            content_type: Some("application/pdf".into()),
        },
        DaemonIssueAttachment {
            id: Some(String::new()),
            filename: None,
            content_type: None,
        },
        DaemonIssueAttachment {
            id: Some("not-a-uuid".into()),
            filename: None,
            content_type: None,
        },
        DaemonIssueAttachment {
            id: None,
            filename: None,
            content_type: None,
        },
    ];
    assert_eq!(attachment_ids(&attachments), BTreeSet::from([attachment]));

    let open = Uuid::parse_str("22222222-2222-4222-8222-222222222221").unwrap();
    let in_progress = Uuid::parse_str("22222222-2222-4222-8222-222222222222").unwrap();
    let done = Uuid::parse_str("22222222-2222-4222-8222-222222222223").unwrap();
    let cancelled = Uuid::parse_str("22222222-2222-4222-8222-222222222224").unwrap();
    let uncategorized = Uuid::parse_str("22222222-2222-4222-8222-222222222225").unwrap();
    let children = vec![
        DaemonIssueChild {
            id: Some(open.to_string()),
            status: Some("todo".into()),
            status_category: Some("todo".into()),
        },
        DaemonIssueChild {
            id: Some(in_progress.to_string()),
            status: Some("in_progress".into()),
            status_category: Some("in_progress".into()),
        },
        DaemonIssueChild {
            id: Some(done.to_string()),
            status: Some("done".into()),
            status_category: Some("done".into()),
        },
        DaemonIssueChild {
            id: Some(cancelled.to_string()),
            status: Some("cancelled".into()),
            status_category: Some("cancelled".into()),
        },
        DaemonIssueChild {
            id: Some(uncategorized.to_string()),
            status: Some("custom".into()),
            status_category: None,
        },
        DaemonIssueChild {
            id: Some("not-a-uuid".into()),
            status: Some("todo".into()),
            status_category: Some("todo".into()),
        },
        DaemonIssueChild {
            id: None,
            status: None,
            status_category: Some("todo".into()),
        },
    ];
    assert_eq!(
        open_defect_ids(&children),
        BTreeSet::from([open, in_progress])
    );
}

#[test]
fn defect_severity_and_found_stage_map_to_contract_literals() {
    for (severity, wire) in [
        (DefectSeverity::Blocker, "blocker"),
        (DefectSeverity::Critical, "critical"),
        (DefectSeverity::Major, "major"),
        (DefectSeverity::Minor, "minor"),
        (DefectSeverity::Trivial, "trivial"),
    ] {
        assert_eq!(severity_wire(severity), wire);
    }
    for (stage, wire) in [
        (FoundStage::Dev, "dev"),
        (FoundStage::Test, "test"),
        (FoundStage::Regression, "regression"),
        (FoundStage::Production, "production"),
    ] {
        assert_eq!(found_stage_wire(stage), wire);
    }

    let defect = NewDefect {
        title: "示例缺陷".into(),
        severity: DefectSeverity::Critical,
        found_stage: FoundStage::Regression,
        description: None,
    };
    let body = create_bug_body("issue-1", &defect, &[]);
    assert_eq!(body.kind, "bug");
    assert_eq!(body.title, "示例缺陷");
    assert_eq!(body.description, None);
    assert_eq!(body.severity, "critical");
    assert_eq!(body.found_stage, "regression");
    assert_eq!(body.parent_issue_id, "issue-1");
    assert!(body.attachment_ids.is_empty());
    assert!(body.allow_duplicate);
}

/// F6: the defect's own text, then one line per evidence file with its persistent link.
#[test]
fn defect_body_carries_the_description_and_its_evidence() {
    const ID: &str = "33333333-3333-3333-3333-333333333333";
    const OTHER: &str = "44444444-4444-4444-8444-444444444444";
    const LINK: &str = "https://multica.example.invalid/api/attachments/33333333-3333-3333-3333-333333333333/download";
    let defect = |description: Option<&str>| NewDefect {
        title: "broken link".into(),
        severity: DefectSeverity::Major,
        found_stage: FoundStage::Test,
        description: description.map(str::to_owned),
    };
    let evidence = |name: &'static str, id: &'static str, url: Option<&'static str>| EvidenceRef {
        name,
        attachment_id: id,
        markdown_url: url,
    };
    let body = |defect: &NewDefect, evidence: &[EvidenceRef<'_>]| {
        serde_json::to_value(create_bug_body("issue-1", defect, evidence)).unwrap()
    };

    // Neither text nor evidence: the key is not sent at all. Blank text counts as none.
    for blank in [None, Some("  \n")] {
        let wire = body(&defect(blank), &[]);
        assert!(wire.get("description").is_none(), "{wire}");
    }
    // Only evidence: the list follows its heading; a file without a link ends at its id.
    assert_eq!(
        body(
            &defect(None),
            &[
                evidence("report.pdf", ID, Some(LINK)),
                evidence("shots.png", OTHER, None),
            ]
        )["description"],
        json!(format!(
            "证据：\n- `report.pdf`（附件 `{ID}`） {LINK}\n- `shots.png`（附件 `{OTHER}`）"
        ))
    );
    // Both: the defect's text, a blank line, then the list.
    let full = body(
        &defect(Some("点击后 404")),
        &[evidence("report.pdf", ID, Some(LINK))],
    );
    assert_eq!(
        full["description"],
        json!(format!(
            "点击后 404\n\n证据：\n- `report.pdf`（附件 `{ID}`） {LINK}"
        ))
    );
    // The references are text the server does not check: the attachments stay on the
    // task issue and are not re-bound to the defect.
    assert_eq!(full["parent_issue_id"], "issue-1");
    assert_eq!(full["allow_duplicate"], true);
    assert!(full.get("attachment_ids").is_none(), "{full}");
    assert!(
        create_bug_body(
            "issue-1",
            &defect(None),
            &[evidence("report.pdf", ID, Some(LINK))]
        )
        .attachment_ids
        .is_empty()
    );
}

/// F5: the snapshot an accepted conclusion answered with is compared with the claimed
/// node, by id or by key, and the claimed round. The result only reports.
#[test]
fn conclusion_check_compares_the_snapshot_with_the_claimed_node_and_round() {
    // One node as the issue detail lists it (2026-12-27 reply, F5 sample).
    let node = |id: &str, key: &str, round: u64, state: &str, conclusion: &str, status: &str| {
        json!({
            "id": id,
            "key": key,
            "name": "开发",
            "round": round,
            "state": state,
            "conclusion": conclusion,
            "task": {"id": "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa", "status": status, "live": false},
            "output": {
                "fields": {"report": "33333333-3333-3333-3333-333333333333"},
                "note": "...",
                "text": "..."
            }
        })
    };
    let snapshot = |node: serde_json::Value| {
        json!({"id": "22222222-2222-4222-8222-222222222222", "status": "in_progress", "flow": {
            "revision": 7,
            "run": {"id": "77777777-7777-4777-8777-777777777777", "seq": 1, "status": "running"},
            "nodes": [
                node,
                {"id": "n2", "key": "test", "round": 1, "state": "dispatched",
                 "task": {"id": "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb", "status": "queued", "live": true}}
            ]
        }})
        .to_string()
    };
    let check = |snapshot: Option<String>, claimed: &str, round: u32, conclusion: Conclusion| {
        check_conclusion(
            snapshot.as_deref().map(str::as_bytes),
            &DeliveryTask {
                flow_node_id: claimed.into(),
                flow_round: round,
                ..delivery_task(&target())
            },
            conclusion,
            &[],
        )
    };

    // A pass is consistent once the node is done at the claimed round and its task ended.
    let passed = snapshot(node("n1", "dev", 1, "done", "passed", "completed"));
    assert_eq!(
        check(Some(passed.clone()), "dev", 1, Conclusion::Pass),
        ConclusionCheck::Consistent
    );
    // The claimed id is the node id or its definition key.
    assert_eq!(
        check(Some(passed), "n1", 1, Conclusion::Pass),
        ConclusionCheck::Consistent
    );
    // Anything else is a mismatch, named by the first expectation that failed.
    for (snapshot, reason) in [
        (
            snapshot(node("n1", "dev", 1, "running", "", "running")),
            "node_state",
        ),
        (
            snapshot(node("n1", "dev", 1, "done", "passed", "running")),
            "task_not_completed",
        ),
        (
            snapshot(node("n1", "dev", 2, "done", "passed", "completed")),
            "round_changed",
        ),
    ] {
        assert_eq!(
            check(Some(snapshot), "dev", 1, Conclusion::Pass),
            ConclusionCheck::Mismatch(reason)
        );
    }
    // A fail is consistent once the node moved past the claimed round, or is recorded
    // as failed; it still needs the task to have ended.
    assert_eq!(
        check(
            Some(snapshot(node(
                "n1",
                "dev",
                2,
                "pending",
                "pending",
                "completed"
            ))),
            "dev",
            1,
            Conclusion::Fail
        ),
        ConclusionCheck::Consistent
    );
    assert_eq!(
        check(
            Some(snapshot(node(
                "n1",
                "dev",
                1,
                "done",
                "failed",
                "completed"
            ))),
            "dev",
            1,
            Conclusion::Fail
        ),
        ConclusionCheck::Consistent
    );
    assert_eq!(
        check(
            Some(snapshot(node(
                "n1",
                "dev",
                1,
                "done",
                "passed",
                "completed"
            ))),
            "dev",
            1,
            Conclusion::Fail
        ),
        ConclusionCheck::Mismatch("node_state")
    );
    assert_eq!(
        check(
            Some(snapshot(node(
                "n1", "dev", 2, "pending", "pending", "queued"
            ))),
            "dev",
            1,
            Conclusion::Fail
        ),
        ConclusionCheck::Mismatch("task_not_completed")
    );
    // A node the snapshot does not list, and a body that is missing or unreadable,
    // leave nothing to compare.
    assert_eq!(
        check(
            Some(snapshot(node(
                "n1",
                "dev",
                1,
                "done",
                "passed",
                "completed"
            ))),
            "unknown",
            1,
            Conclusion::Pass
        ),
        ConclusionCheck::Unverified("node_not_found")
    );
    assert_eq!(
        check(None, "dev", 1, Conclusion::Pass),
        ConclusionCheck::Unverified("no_snapshot")
    );
    assert_eq!(
        check(Some("{}".to_owned()), "dev", 1, Conclusion::Pass),
        ConclusionCheck::Unverified("no_nodes")
    );
    assert_eq!(
        check(Some("not json".to_owned()), "dev", 1, Conclusion::Pass),
        ConclusionCheck::Unverified("unreadable_snapshot")
    );
    for snapshot in [
        snapshot(node("n1", "dev", 1, "done", "passed", "completed")),
        "not json".to_owned(),
    ] {
        let checked = check(Some(snapshot), "dev", 1, Conclusion::Pass);
        assert_eq!(
            checked.is_consistent(),
            checked == ConclusionCheck::Consistent
        );
        assert_eq!(
            checked.reason().is_some(),
            checked != ConclusionCheck::Consistent
        );
    }
}

#[test]
fn upload_and_defect_reply_ids_must_be_uuids() {
    const LINK: &str = "https://multica.example.invalid/api/attachments/44444444-4444-4444-8444-444444444444/download";
    let id = Uuid::parse_str("44444444-4444-4444-8444-444444444444").unwrap();
    let uploaded = |raw: &str, url: Option<&str>| {
        UploadFileOutcome::Confirmed(UploadedAttachment {
            id: raw.to_owned(),
            markdown_url: url.map(str::to_owned),
            download_url: None,
        })
    };
    // The id must be a UUID whatever the links say; a valid link never rescues a bad id.
    assert_eq!(
        parse_upload_reply(uploaded(&id.to_string(), Some(LINK))),
        ResourceReply::Confirmed((id, Some(LINK.to_owned())))
    );
    assert_eq!(
        parse_upload_reply(uploaded(&id.to_string(), None)),
        ResourceReply::Confirmed((id, None))
    );
    assert_eq!(
        parse_upload_reply(uploaded("", Some(LINK))),
        ResourceReply::Unknown
    );
    assert_eq!(
        parse_upload_reply(uploaded("not-a-uuid", None)),
        ResourceReply::Unknown
    );
    assert_eq!(
        parse_upload_reply(UploadFileOutcome::Rejected),
        ResourceReply::Rejected
    );
    assert_eq!(
        parse_upload_reply(UploadFileOutcome::Unknown),
        ResourceReply::Unknown
    );

    assert_eq!(
        parse_defect_reply(CreateBugOutcome::Created(id.to_string())),
        ResourceReply::Confirmed(id)
    );
    assert_eq!(
        parse_defect_reply(CreateBugOutcome::Created("not-a-uuid".into())),
        ResourceReply::Unknown
    );
    assert_eq!(
        parse_defect_reply(CreateBugOutcome::Duplicate("existing".into())),
        ResourceReply::Rejected
    );
    assert_eq!(
        parse_defect_reply(CreateBugOutcome::Rejected),
        ResourceReply::Rejected
    );
    assert_eq!(
        parse_defect_reply(CreateBugOutcome::Unknown),
        ResourceReply::Unknown
    );
}

#[test]
fn send_preserves_409_without_reviving_a_forgotten_claim() {
    use crate::multica::client::tests::mock_http_responses;
    use std::sync::OnceLock;
    let Some(home) = super::isolated_home() else {
        return;
    };
    // The fixture constructs the body after receiving the first POST. Revoke
    // synchronously, before returning the 409, without a timing-based race.
    type ClaimOwner = (Arc<HttpGateway<tauri::test::MockRuntime>>, Target);
    struct CancelBeforeReply(Arc<OnceLock<ClaimOwner>>);
    impl AsRef<str> for CancelBeforeReply {
        fn as_ref(&self) -> &str {
            let (gateway, target) = self.0.get().unwrap();
            gateway.forget_claim(target);
            r#"{"error":"另一个操作正在处理这张任务的流程,请稍后重试"}"#
        }
    }
    let owner = Arc::new(OnceLock::new());
    let (base, server) = mock_http_responses(vec![(409, CancelBeforeReply(owner.clone()))]);
    let adapter = super::offline_adapter(&home);
    let (app, _, target) = super::configured_desktop(home, adapter, base);
    let gateway = Arc::new(HttpGateway::new(app.handle().clone()));
    assert!(owner.set((gateway.clone(), target.clone())).is_ok());
    let task = delivery_task(&target);
    let now = Instant::now();
    let (_, mut stored) = map_claim(
        &target,
        daemon_task(),
        now,
        CLAIM_TTL,
        Negotiated::default(),
    )
    .unwrap();
    stored.registration_id = app
        .state::<super::SharedMulticaState>()
        .lock()
        .unwrap()
        .runtime_ids["ws"]
        .registration_id
        .clone();
    assert!(apply_registration(&mut stored, &target, &task));
    gateway
        .claims
        .lock()
        .unwrap()
        .insert(TokenKey::from_target(&target), stored, now);
    let pass = Delivery::Pass {
        fields: DeliveryFields::new(),
        note: None,
    };
    assert_eq!(
        gateway.send(&target, request_with(&task, &pass)),
        SubmissionReply::ConclusionRejected {
            http: 409,
            server_code: None
        }
    );
    assert_eq!(server.join().unwrap().len(), 1);
    assert!(!gateway.holds_claim(&target));
}

#[test]
fn registration_lock_contention_keeps_claim_and_refuses_before_any_write() {
    let app = tauri::test::mock_app();
    let (shared, registration_id) = manage_shared(&app);
    let gateway = HttpGateway::new(app.handle().clone());
    let target = target();
    let task = delivery_task(&target);
    let key = TokenKey::from_target(&target);
    let now = Instant::now();
    let (_, mut stored) = map_claim(
        &target,
        daemon_task(),
        now,
        CLAIM_TTL,
        Negotiated::default(),
    )
    .unwrap();
    assert!(apply_registration(&mut stored, &target, &task));
    stored.registration_id = registration_id;
    gateway
        .claims
        .lock()
        .unwrap()
        .insert(key.clone(), stored, now);
    let pass = Delivery::Pass {
        fields: DeliveryFields::new(),
        note: None,
    };
    let defect = NewDefect {
        title: "bug".into(),
        severity: DefectSeverity::Minor,
        found_stage: FoundStage::Dev,
        description: None,
    };

    let guard = shared.lock().unwrap();
    assert!(!gateway.live(&target, &task, Some(b"[]")));
    assert_eq!(
        gateway.send(&target, request_with(&task, &pass)),
        SubmissionReply::Rejected
    );
    assert!(matches!(
        verify_with(&gateway, &target, &task, &BTreeSet::new()),
        Err(VerificationError::Unavailable)
    ));
    let mut reader = PanicReader;
    assert!(matches!(
        gateway.upload(
            &target,
            UploadRequest {
                task: &task,
                revision: 1,
                operation_id: Uuid::new_v4(),
                field: "report",
                name: "report.pdf",
                bytes: 4,
                reader: &mut reader,
            },
        ),
        UploadReply::Rejected
    ));
    assert!(matches!(
        gateway.create_defect(
            &target,
            CreateDefectRequest {
                task: &task,
                revision: 1,
                operation_id: Uuid::new_v4(),
                ordinal: 0,
                defect: &defect,
                evidence: &[],
            },
        ),
        CreateDefectReply::Rejected
    ));
    assert!(!gateway.start(&target, &task));
    assert!(
        gateway.claims.lock().unwrap().get(&key, now).is_some(),
        "transient lock contention must not discard the claim"
    );
    drop(guard);
    assert!(gateway.live(&target, &task, Some(b"[]")));
    assert!(gateway.claims.lock().unwrap().get(&key, now).is_some());
}

#[test]
fn gateway_resource_operations_fail_closed_without_registered_claim_or_pat() {
    let app = tauri::test::mock_app();
    let (_, registration_id) = manage_shared(&app);
    let gateway = HttpGateway::new(app.handle().clone());
    let target = target();
    let task = delivery_task(&target);
    let references = BTreeSet::from([ResourceRef::Attachment(
        Uuid::parse_str("55555555-5555-4555-8555-555555555555").unwrap(),
    )]);
    let defect = NewDefect {
        title: "bug".into(),
        severity: DefectSeverity::Minor,
        found_stage: FoundStage::Dev,
        description: None,
    };

    let assert_defaults = |label: &str, task: &DeliveryTask| {
        assert!(
            matches!(
                verify_with(&gateway, &target, task, &references),
                Err(VerificationError::Unavailable)
            ),
            "{label}: verify must be unavailable"
        );
        let mut reader = PanicReader;
        assert!(
            matches!(
                gateway.upload(
                    &target,
                    UploadRequest {
                        task,
                        revision: 1,
                        operation_id: Uuid::new_v4(),
                        field: "report",
                        name: "report.pdf",
                        bytes: 4,
                        reader: &mut reader,
                    },
                ),
                UploadReply::Rejected
            ),
            "{label}: upload must reject without reading"
        );
        assert!(
            matches!(
                gateway.create_defect(
                    &target,
                    CreateDefectRequest {
                        task,
                        revision: 1,
                        operation_id: Uuid::new_v4(),
                        ordinal: 0,
                        defect: &defect,
                        evidence: &[],
                    },
                ),
                CreateDefectReply::Rejected
            ),
            "{label}: create_defect must reject"
        );
    };

    let now = Instant::now();
    let key = TokenKey::from_target(&target);

    // No claim for this target.
    assert_defaults("missing claim", &task);

    // Claimed but never registered.
    let (_, stored) = map_claim(
        &target,
        daemon_task(),
        now,
        CLAIM_TTL,
        Negotiated::default(),
    )
    .unwrap();
    gateway
        .claims
        .lock()
        .unwrap()
        .insert(key.clone(), stored, now);
    assert_defaults("unregistered claim", &task);

    // Registered claim, but the task no longer matches the claim identity.
    let mut stored = gateway.claims.lock().unwrap().remove(&key).unwrap();
    assert!(apply_registration(&mut stored, &target, &task));
    stored.registration_id = registration_id;
    gateway
        .claims
        .lock()
        .unwrap()
        .insert(key.clone(), stored, now);
    let mut other_task = task.clone();
    other_task.owner.issue_id = Some("other-issue".into());
    assert_defaults("mismatched task", &other_task);

    // Registered matching claim, but no DesktopState PAT client is configured:
    // still fail closed without reading local bytes or touching the network.
    assert_defaults("missing pat client", &task);

    // Matching task but expired claim.
    gateway.claims.lock().unwrap().remove(&key);
    let (_, mut expired) = map_claim(
        &target,
        daemon_task(),
        now,
        Duration::ZERO,
        Negotiated::default(),
    )
    .unwrap();
    assert!(apply_registration(&mut expired, &target, &task));
    gateway
        .claims
        .lock()
        .unwrap()
        .insert(key.clone(), expired, now);
    assert_defaults("expired claim", &task);
}
