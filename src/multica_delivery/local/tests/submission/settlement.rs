//! Closing rows that may have written remotely. Nothing is replayed: the remote
//! decides between a late acceptance, a release and an ended task.

use std::collections::VecDeque;

use uuid::Uuid;

use super::*;
use crate::multica_delivery::local::settlement as closing;
use crate::multica_delivery::{DefectSeverity, FoundStage, NewDefect};

const UPLOAD: &str = "2a4c6e8f-1b3d-4f5a-9c7e-8d0b2f4a6c8e";
const BODY: &[u8] = b"frozen report";
const LINK: &str = "/api/attachments/2a4c6e8f-1b3d-4f5a-9c7e-8d0b2f4a6c8e";
const WINDOW: usize = closing::SETTLE_ATTEMPTS as usize;

/// A scripted remote: the status it reports, the node reads it answers in order
/// (an exhausted script reads as "cannot be read") and whether it confirms a release.
#[derive(Default)]
struct Fake {
    live: Option<bool>,
    after_window: Option<Option<bool>>,
    status_reads: usize,
    nodes: VecDeque<Option<Option<NodeState>>>,
    confirms: bool,
    reads: usize,
    waits: usize,
    released: Option<String>,
}

impl Fake {
    fn live(live: bool) -> Self {
        Self {
            live: Some(live),
            ..Self::default()
        }
    }

    /// Script the next node read: `None` is a node the Issue no longer lists.
    fn reading(mut self, node: Option<NodeState>) -> Self {
        self.nodes.push_back(Some(node));
        self
    }

    /// Node reads, waits, and whether a release was asked for.
    fn counts(&self) -> (usize, usize, bool) {
        (self.reads, self.waits, self.released.is_some())
    }
}

impl RemoteState for Fake {
    fn task_live(&mut self) -> Option<bool> {
        self.status_reads += 1;
        if self.status_reads == 1 {
            return self.live;
        }
        assert_eq!(self.reads, WINDOW);
        self.after_window.unwrap_or(self.live)
    }

    fn node(&mut self) -> Option<Option<NodeState>> {
        self.reads += 1;
        self.nodes.pop_front().unwrap_or(None)
    }

    fn wait(&mut self) {
        self.waits += 1;
    }

    fn release(&mut self, output: &str) -> bool {
        self.released = Some(output.to_owned());
        self.confirms
    }
}

/// A remote whose release lands after another writer changed the row.
struct Racing<'a> {
    store: &'a DeliveryStore,
    task: &'a DeliveryTask,
}

impl RemoteState for Racing<'_> {
    fn task_live(&mut self) -> Option<bool> {
        Some(true)
    }

    fn node(&mut self) -> Option<Option<NodeState>> {
        Some(Some(pending(1)))
    }

    fn wait(&mut self) {}

    fn release(&mut self, _output: &str) -> bool {
        use crate::multica_delivery::local::store;
        self.store
            .connection()
            .unwrap()
            .execute(
                "UPDATE submissions SET detail=?2 WHERE task_key=?1",
                [
                    store::key(&self.task.owner, &self.task.remote_task_id).unwrap(),
                    store::encode(&Stop::Interrupted).unwrap(),
                ],
            )
            .unwrap();
        true
    }
}

fn pending(round: u32) -> NodeState {
    NodeState {
        state: "running".into(),
        task_id: Some("remote-1".into()),
        round: Some(round),
        ..NodeState::default()
    }
}

fn done(round: u32) -> NodeState {
    NodeState {
        state: "done".into(),
        conclusion: Some("passed".into()),
        fields: Some(serde_json::json!({"report": UPLOAD})),
        ..pending(round)
    }
}

/// A row the server definitively refused at its conclusion, with nothing written.
fn refused(store: &DeliveryStore, task: &DeliveryTask, revision: u64) -> Submission {
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let auth = authority(task, &f, None);
    store
        .submit(
            task,
            revision,
            || Some(auth.clone()),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| SubmissionReply::Rejected,
        )
        .unwrap()
}

/// A row whose conclusion's answer was lost after its file was uploaded.
fn unknown_report(store: &DeliveryStore, task: &DeliveryTask) -> (DirectFixture, u64) {
    submit_report(store, task, SubmissionReply::Unknown)
}

fn submit_report(
    store: &DeliveryStore,
    task: &DeliveryTask,
    reply: SubmissionReply,
) -> (DirectFixture, u64) {
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let turn = store
        .begin(task, Some(REPORT_SCHEMA), f.source.clone(), 0)
        .unwrap();
    fs::write(turn.path().join("files/report.bin"), BODY).unwrap();
    write_result(
        &turn,
        br#"{"conclusion":"pass","fields":{"report":{"file":"report.bin"}}}"#,
    );
    let revision = store.promote(turn, &f.finish()).unwrap();
    let auth = authority(task, &f, Some(REPORT_SCHEMA));
    let submission = store
        .submit(
            task,
            revision,
            || Some(auth.clone()),
            |_| unreachable!(),
            |request| receive_upload_at(request, Uuid::parse_str(UPLOAD).unwrap(), Some(LINK)),
            |_| unreachable!(),
            |_| reply,
        )
        .unwrap();
    if reply == SubmissionReply::Unknown {
        assert_eq!(submission.state, SubmissionState::Unknown);
    }
    (f, revision)
}

#[test]
fn conclusion_rejection_after_upload_never_releases_or_replays() {
    for (http, server_code) in [
        (400, None),
        (422, Some("invalid_attachment_id")),
        (409, None),
    ] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let reply = SubmissionReply::ConclusionRejected { http, server_code };
        let (_, revision) = submit_report(&store, &task, reply);
        let before = record(&store, &task);
        assert_eq!(before.created.0.len(), 1);
        assert!(!before.replaceable());
        assert_eq!(before.submission.state, SubmissionState::Failed);
        assert_eq!(
            before.submission.detail,
            Some(Stop::SendRejected {
                http: Some(http),
                server_code: server_code.map(str::to_owned),
            })
        );
        let mut fake = Fake::live(http != 409);
        let result = store.settle_incomplete(&task, revision, &mut fake).unwrap();
        assert_eq!(fake.counts(), (0, 0, false));
        if http == 409 {
            assert_eq!(fake.status_reads, 1);
            let (closed, settlement) = result.unwrap();
            assert_eq!(settlement, Settlement::RemoteEnded);
            assert_eq!(closed.detail, Some(Stop::RemoteEnded));
            assert_eq!(record(&store, &task).submission, closed);
        } else {
            assert_eq!(fake.status_reads, 0);
            assert!(result.is_none());
            assert_eq!(record(&store, &task), before);
        }
    }
}

fn snapshot_dir(store: &DeliveryStore, saved: &DeliveryRecord) -> std::path::PathBuf {
    store.root.join(
        files::managed_name(
            saved.snapshot_id.as_deref().unwrap(),
            files::Managed::Snapshot,
        )
        .unwrap(),
    )
}

/// Neither a second send nor a later turn may bypass the non-replayable slot.
#[test]
fn non_replayable_rows_refuse_resend_and_new_turns() {
    let proposal: &[u8] = br#"{"conclusion":"fail","reason":"mismatch","defects":[{"title":"one","severity":"minor","found_stage":"test"}]}"#;
    let report: &[u8] = br#"{"conclusion":"pass","fields":{"report":{"file":"report.bin"}}}"#;
    let defect = Uuid::parse_str(FIXED).unwrap();
    for (name, schema, result, uploads, creates, reply, closed) in [
        (
            "lost answer",
            None,
            PASS,
            false,
            false,
            SubmissionReply::Unknown,
            None,
        ),
        (
            "conclusion conflict",
            None,
            PASS,
            false,
            false,
            SubmissionReply::ConclusionRejected {
                http: 409,
                server_code: None,
            },
            None,
        ),
        (
            "uploaded file",
            Some(REPORT_SCHEMA),
            report,
            true,
            false,
            SubmissionReply::Rejected,
            None,
        ),
        (
            "created defect",
            None,
            proposal,
            false,
            true,
            SubmissionReply::Rejected,
            None,
        ),
        (
            "released",
            None,
            PASS,
            false,
            false,
            SubmissionReply::Unknown,
            Some(Stop::Released),
        ),
        (
            "ended remotely",
            None,
            PASS,
            false,
            false,
            SubmissionReply::Rejected,
            Some(Stop::RemoteEnded),
        ),
    ] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let f = DirectFixture::new(&task.owner, "prompt-1", 0);
        let turn = store.begin(&task, schema, f.source.clone(), 0).unwrap();
        if uploads {
            fs::write(turn.path().join("files/report.bin"), BODY).unwrap();
        }
        write_result(&turn, result);
        let revision = store.promote(turn, &f.finish()).unwrap();
        let auth = authority(&task, &f, schema);
        let submission = store
            .submit(
                &task,
                revision,
                || Some(auth.clone()),
                |_| unreachable!(),
                |request| receive_upload(request, Uuid::parse_str(UPLOAD).unwrap()),
                |request| confirmed_defect(&request, defect),
                |_| reply,
            )
            .unwrap();
        assert_eq!(
            submission.state,
            if reply == SubmissionReply::Unknown {
                SubmissionState::Unknown
            } else {
                SubmissionState::Failed
            },
            "{name}"
        );
        if let Some(stop) = &closed {
            use crate::multica_delivery::local::store;
            store
                .connection()
                .unwrap()
                .execute(
                    "UPDATE submissions SET detail=?2 WHERE task_key=?1",
                    [
                        store::key(&task.owner, &task.remote_task_id).unwrap(),
                        store::encode(stop).unwrap(),
                    ],
                )
                .unwrap();
        }
        let before = record(&store, &task);
        assert_eq!(
            before.created.0.len(),
            usize::from(uploads) + usize::from(creates),
            "{name}"
        );
        if uploads || creates {
            // A definitive rejection is not a lost reply even if the output matches.
            let mut node = done(1);
            if creates {
                node.conclusion = Some("failed".into());
                node.fields = None;
            }
            let mut fake = Fake::live(true).reading(Some(node));
            assert_eq!(
                store.settle_incomplete(&task, revision, &mut fake).unwrap(),
                Some((submission.clone(), Settlement::Unconfirmed)),
                "{name}"
            );
            assert_eq!(fake.counts(), (1, 0, false));
        }

        assert!(
            matches!(
                store.submit(
                    &task,
                    revision,
                    || Some(auth.clone()),
                    |_| unreachable!("{name}: verify"),
                    |_| unreachable!("{name}: upload"),
                    |_| unreachable!("{name}: create"),
                    |_| unreachable!("{name}: send"),
                ),
                Err(StoreError::NotResubmittable)
            ),
            "{name}"
        );
        let next = DirectFixture::new(&task.owner, "prompt-2", 0);
        assert!(!before.replaceable());
        assert!(
            matches!(
                store.begin(&task, schema, next.source, revision),
                Err(StoreError::NotResubmittable)
            ),
            "{name}"
        );
        // A lost authority is still reported as such, and nothing moved.
        assert!(
            matches!(
                store.submit(
                    &task,
                    revision,
                    || None,
                    |_| unreachable!(),
                    |_| unreachable!(),
                    |_| unreachable!(),
                    |_| unreachable!(),
                ),
                Err(StoreError::InvalidClaim)
            ),
            "{name}"
        );
        assert_eq!(record(&store, &task), before, "{name}");
        let page = store
            .pending_submissions(|| Some(scope(&task)), PendingCategory::Attention, None)
            .unwrap();
        assert_eq!(page.items.is_empty(), closed.is_some(), "{name}");
        if closed.is_some() {
            assert!(
                matches!(
                    store.acknowledge(&task, revision),
                    Err(StoreError::Conflict)
                ),
                "{name}"
            );
        } else {
            store.acknowledge(&task, revision).unwrap();
            assert!(
                record(&store, &task)
                    .submission
                    .manually_checked_at
                    .is_some()
            );
        }
    }
}

/// Rows the settlement leaves alone: one still resubmittable, one held by a running
/// submission, or a claim and revision that are no longer current. A task status
/// that cannot be read confirms nothing and writes nothing.
#[test]
fn settle_leaves_resubmittable_sending_and_unreadable_rows_alone() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let revision = publish(&store, &task, &f, None, 0, PASS);
    let auth = authority(&task, &f, None);
    let mut fake = Fake::live(false);
    assert!(
        store
            .settle_incomplete(&task, revision, &mut fake)
            .unwrap()
            .is_none()
    );
    assert_eq!(fake.counts(), (0, 0, false));

    // A definite refusal with nothing written stays with the user...
    refused(&store, &task, revision);
    assert!(
        store
            .settle_incomplete(&task, revision, &mut Fake::live(false))
            .unwrap()
            .is_none()
    );
    // ...until the remote ends the task, which closes it where it stopped.
    let ended = store.mark_remote_ended(&task, revision).unwrap();
    assert_eq!(ended.state, SubmissionState::Failed);
    assert_eq!(ended.step, Some(SubmissionStep::Conclusion));
    assert_eq!(ended.detail, Some(Stop::RemoteEnded));
    assert_eq!(record(&store, &task).submission, ended);
    assert!(
        store
            .settle_incomplete(&task, revision, &mut Fake::live(false))
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        store.submit(
            &task,
            revision,
            || Some(auth.clone()),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| unreachable!(),
        ),
        Err(StoreError::NotResubmittable)
    ));

    // A lost answer cannot be settled against an unreadable remote: nothing is written.
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (_, revision) = unknown_report(&store, &task);
    let before = record(&store, &task);
    let mut fake = Fake::default();
    assert_eq!(
        store.settle_incomplete(&task, revision, &mut fake).unwrap(),
        Some((before.submission.clone(), Settlement::Unconfirmed))
    );
    assert_eq!(fake.counts(), (0, 0, false));
    assert_eq!(record(&store, &task), before);

    // A stale revision or a lost claim is the caller's error, not a settlement.
    assert!(matches!(
        store.settle_incomplete(&task, revision + 1, &mut Fake::live(false)),
        Err(StoreError::Conflict)
    ));
    let mut foreign = task.clone();
    foreign.flow_round += 1;
    assert!(matches!(
        store.settle_incomplete(&foreign, revision, &mut Fake::live(false)),
        Err(StoreError::InvalidClaim)
    ));
    assert_eq!(record(&store, &task), before);

    // A submission in flight holds its row.
    store
        .connection()
        .unwrap()
        .execute("UPDATE submissions SET state='sending'", [])
        .unwrap();
    assert!(
        store
            .settle_incomplete(&task, revision, &mut Fake::live(false))
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        store.mark_remote_ended(&task, revision),
        Err(StoreError::Conflict)
    ));
    assert_eq!(
        record(&store, &task).submission.state,
        SubmissionState::Sending
    );
}

/// A task the remote already ended is closed as ended: the row keeps where it
/// stopped, its facts and its files, and is never submitted again.
#[test]
fn settle_closes_a_task_the_remote_ended() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (f, revision) = unknown_report(&store, &task);
    let auth = authority(&task, &f, Some(REPORT_SCHEMA));
    let before = record(&store, &task);
    let snapshot = snapshot_dir(&store, &before);
    assert_eq!(used_quota(&store), BODY.len() as u64);
    let mut fake = Fake::live(false);
    let (closed, settlement) = store
        .settle_incomplete(&task, revision, &mut fake)
        .unwrap()
        .unwrap();
    assert_eq!(settlement, Settlement::RemoteEnded);
    assert_eq!(closed.state, SubmissionState::Unknown);
    assert_eq!(closed.step, Some(SubmissionStep::Conclusion));
    assert_eq!(closed.detail, Some(Stop::RemoteEnded));
    // Even an ended task gets a read-only check for a lost conclusion reply.
    assert_eq!(fake.counts(), (1, 0, false));
    let after = record(&store, &task);
    assert_eq!(after.submission, closed);
    assert_eq!(after.created, before.created);
    assert_eq!(after.snapshot_id, before.snapshot_id);
    assert!(snapshot.is_dir());
    assert_eq!(used_quota(&store), BODY.len() as u64);
    assert!(
        store
            .settle_incomplete(&task, revision, &mut Fake::live(false))
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        store.submit(
            &task,
            revision,
            || Some(auth.clone()),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| unreachable!(),
        ),
        Err(StoreError::NotResubmittable)
    ));
}

#[test]
fn settle_accepts_an_ended_tasks_matching_conclusion_without_writing_remotely() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (_, revision) = unknown_report(&store, &task);
    let mut fake = Fake::live(false).reading(Some(done(1)));
    let (closed, settlement) = store
        .settle_incomplete(&task, revision, &mut fake)
        .unwrap()
        .unwrap();
    assert_eq!(settlement, Settlement::AcceptedLate);
    assert_eq!(closed.state, SubmissionState::Accepted);
    assert_eq!(fake.counts(), (1, 0, false));
    assert_eq!(used_quota(&store), 0);
}

/// A file field counts only as the ID of its upload. A new round never proves a fail.
#[test]
fn landed_requires_the_claimed_round_and_this_conclusion() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    unknown_report(&store, &task);
    let report = record(&store, &task);
    assert!(closing::landed(&done(1), &report, 1));
    let mut wire_pass = done(1);
    wire_pass.conclusion = None;
    assert!(closing::landed(&wire_pass, &report, 1));
    wire_pass.conclusion = Some("failed".into());
    assert!(!closing::landed(&wire_pass, &report, 1));
    // Blank and absent notes are the same note.
    assert!(closing::landed(
        &NodeState {
            note: Some("  ".into()),
            ..done(1)
        },
        &report,
        1
    ));
    for other in [
        NodeState {
            round: Some(2),
            ..done(1)
        },
        NodeState {
            round: None,
            ..done(1)
        },
        NodeState {
            state: "running".into(),
            ..done(1)
        },
        NodeState {
            fields: Some(serde_json::json!({"report": FIXED})),
            ..done(1)
        },
        NodeState {
            fields: Some(serde_json::json!({"report": "report.bin"})),
            ..done(1)
        },
        NodeState {
            fields: Some(serde_json::json!({})),
            ..done(1)
        },
        NodeState {
            fields: Some(serde_json::json!({"report": UPLOAD, "extra": 1})),
            ..done(1)
        },
        NodeState {
            fields: None,
            ..done(1)
        },
        NodeState {
            note: Some("extra".into()),
            ..done(1)
        },
    ] {
        assert!(!closing::landed(&other, &report, 1), "{other:?}");
    }
    // Two fields naming the same file share the first slot and its single upload.
    let mut shared = report.clone();
    let Some(Delivery::Pass { fields, .. }) = &mut shared.draft else {
        unreachable!()
    };
    fields.insert("second".into(), FieldValue::File("report.bin".into()));
    let both = NodeState {
        fields: Some(serde_json::json!({"report": UPLOAD, "second": UPLOAD})),
        ..done(1)
    };
    assert!(closing::landed(&both, &shared, 1));
    assert!(!closing::landed(&done(1), &shared, 1));
    // The claimed round is the one the task was claimed for.
    assert!(!closing::landed(&done(1), &report, 2));
    // A conclusion whose file never uploaded cannot be the node's.
    let mut unsent = record(&store, &task);
    unsent.created.0.clear();
    assert!(!closing::landed(&done(1), &unsent, 1));

    for detail in [Stop::Interrupted, GENERIC_REJECTION] {
        let mut not_sent = report.clone();
        not_sent.submission.detail = Some(detail);
        assert!(!closing::landed(&done(1), &not_sent, 1));
    }
    assert!(!closing::landed(
        &done(1),
        &DeliveryRecord {
            draft: None,
            ..report
        },
        1
    ));
}

#[test]
fn settle_fail_requires_its_own_round_fields_and_note() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let result = serde_json::json!({
        "conclusion":"fail", "reason":"mismatch", "note":"compare",
        "fields":{"report":EXISTING}
    });
    let revision = publish(
        &store,
        &task,
        &f,
        Some(REPORT_SCHEMA),
        0,
        &serde_json::to_vec(&result).unwrap(),
    );
    store
        .submit(
            &task,
            revision,
            || Some(authority(&task, &f, Some(REPORT_SCHEMA))),
            allow_all("issue-1"),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| SubmissionReply::Unknown,
        )
        .unwrap();
    let fail = record(&store, &task);
    let held = |round: Option<u32>, conclusion: Option<&str>| NodeState {
        round,
        conclusion: conclusion.map(str::to_owned),
        fields: Some(serde_json::json!({"report":EXISTING})),
        note: Some("compare".into()),
        ..done(1)
    };
    let matched = held(Some(1), Some("failed"));
    for node in [
        held(Some(2), None),
        held(Some(2), Some("passed")),
        held(Some(2), Some("failed")),
        held(Some(1), None),
        held(Some(1), Some("passed")),
        held(None, Some("failed")),
        held(Some(0), Some("failed")),
        NodeState {
            note: None,
            ..matched.clone()
        },
        NodeState {
            fields: None,
            ..matched.clone()
        },
        NodeState {
            task_id: Some("other".into()),
            ..matched.clone()
        },
    ] {
        let mut fake = Fake::live(true).reading(Some(node.clone()));
        assert_eq!(
            store.settle_incomplete(&task, revision, &mut fake).unwrap(),
            Some((fail.submission.clone(), Settlement::Unconfirmed)),
            "{node:?}"
        );
        assert_eq!(fake.counts(), (1, 0, false));
    }
    let mut fake = Fake::live(true)
        .reading(Some(pending(1)))
        .reading(Some(matched));
    let (_, outcome) = store
        .settle_incomplete(&task, revision, &mut fake)
        .unwrap()
        .unwrap();
    assert_eq!(outcome, Settlement::AcceptedLate);
    assert_eq!(fake.counts(), (2, 1, false));
}

#[test]
fn settle_blocked_never_infers_acceptance_from_done() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let revision = publish(
        &store,
        &task,
        &f,
        None,
        0,
        br#"{"conclusion":"blocked","category":"upstream","reason":"waiting"}"#,
    );
    let submission = store
        .submit(
            &task,
            revision,
            || Some(authority(&task, &f, None)),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| SubmissionReply::Unknown,
        )
        .unwrap();
    let block = record(&store, &task);
    let bare = NodeState {
        state: "done".into(),
        ..pending(1)
    };
    let mut fake = Fake::live(true).reading(Some(bare.clone()));
    assert_eq!(
        store.settle_incomplete(&task, revision, &mut fake).unwrap(),
        Some((submission, Settlement::Unconfirmed))
    );
    assert_eq!(fake.counts(), (1, 0, false));
    assert!(!closing::landed(
        &NodeState {
            note: Some("x".into()),
            ..bare.clone()
        },
        &block,
        1
    ));
    assert!(!closing::landed(&pending(1), &block, 1));
}

#[test]
fn settle_requires_every_standalone_upload_to_be_bound_to_the_conclusion() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let turn = store
        .begin(&task, None, f.source.clone(), 0)
        .unwrap()
        .with_rules(NodeRules {
            attachment_list: true,
            ..Default::default()
        });
    for name in ["a.bin", "b.bin"] {
        fs::write(turn.path().join("files").join(name), BODY).unwrap();
    }
    write_result(
        &turn,
        br#"{"conclusion":"pass","files":[{"file":"a.bin"},{"file":"b.bin"}]}"#,
    );
    let revision = store.promote(turn, &f.finish()).unwrap();
    let submission = store
        .submit(
            &task,
            revision,
            || Some(authority(&task, &f, None)),
            |_| unreachable!(),
            |request| {
                let id = if request.name == "a.bin" {
                    UPLOAD
                } else {
                    FIXED
                };
                receive_upload(request, Uuid::parse_str(id).unwrap())
            },
            |_| unreachable!(),
            |request| {
                assert_eq!(request.attachment_ids, [UPLOAD, FIXED]);
                SubmissionReply::Unknown
            },
        )
        .unwrap();
    let bound = |attachment_ids| NodeState {
        fields: None,
        attachment_ids,
        ..done(1)
    };
    for ids in [
        None,
        Some(vec![]),
        Some(vec![UPLOAD.into()]),
        Some(vec![EXISTING.into(), FIXED.into()]),
    ] {
        let mut fake = Fake::live(true).reading(Some(bound(ids)));
        assert_eq!(
            store.settle_incomplete(&task, revision, &mut fake).unwrap(),
            Some((submission.clone(), Settlement::Unconfirmed))
        );
        assert_eq!(fake.counts(), (1, 0, false));
        assert_eq!(used_quota(&store), 2 * BODY.len() as u64);
    }
    // A mixed manifest must prove the field file was formally attached too. A
    // field containing an ID does not itself bind the upload to this round.
    let mut mixed = record(&store, &task);
    mixed.files = vec!["b.bin".into()];
    mixed.draft = Some(Delivery::Pass {
        fields: [("report".to_owned(), FieldValue::File("a.bin".into()))].into(),
        note: None,
    });
    let mut partial = done(1);
    partial.attachment_ids = Some(vec![FIXED.into()]);
    assert!(!closing::landed(&partial, &mixed, 1));
    partial.attachment_ids = Some(vec![FIXED.into(), UPLOAD.into()]);
    assert!(closing::landed(&partial, &mixed, 1));
    let mut fake = Fake::live(true).reading(Some(bound(Some(vec![FIXED.into(), UPLOAD.into()]))));
    let (_, outcome) = store
        .settle_incomplete(&task, revision, &mut fake)
        .unwrap()
        .unwrap();
    assert_eq!(outcome, Settlement::AcceptedLate);
    assert_eq!(used_quota(&store), 0);
}

#[test]
fn settle_cannot_accept_a_conclusion_never_sent_after_an_upload_or_defect_stop() {
    for upload in [true, false] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let f = DirectFixture::new(&task.owner, "prompt-1", 0);
        let turn = store
            .begin(&task, None, f.source.clone(), 0)
            .unwrap()
            .with_rules(NodeRules {
                attachment_list: true,
                ..Default::default()
            });
        if upload {
            fs::write(turn.path().join("files/a.bin"), BODY).unwrap();
            write_result(
                &turn,
                br#"{"conclusion":"pass","files":[{"file":"a.bin"}]}"#,
            );
        } else {
            write_result(&turn, br#"{"conclusion":"fail","reason":"mismatch","defects":[{"title":"one","severity":"minor","found_stage":"test"}]}"#);
        }
        let revision = store.promote(turn, &f.finish()).unwrap();
        let live = || Some(authority(&task, &f, None));
        let submission = store
            .submit(
                &task,
                revision,
                live,
                |_| unreachable!(),
                |_| UploadReply::Unknown,
                |_| CreateDefectReply::Unknown,
                |_| unreachable!(),
            )
            .unwrap();
        assert!(matches!(
            submission.detail,
            Some(Stop::UploadUnknown { .. } | Stop::CreateDefectUnknown { .. })
        ));
        let mut fake = Fake::live(true).reading(Some(NodeState {
            conclusion: Some(if upload { "passed" } else { "failed" }.into()),
            fields: None,
            ..done(1)
        }));
        assert_eq!(
            store.settle_incomplete(&task, revision, &mut fake).unwrap(),
            Some((submission, Settlement::Unconfirmed))
        );
        assert_eq!(fake.counts(), (1, 0, false));
    }
}

/// The node already holds this conclusion: the row closes as accepted, exactly as
/// if the reply had arrived, and gives up its local copy. A different task, round
/// or conclusion is no evidence for acceptance or release.
#[test]
fn settle_accepts_a_conclusion_the_node_already_holds() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (f, revision) = unknown_report(&store, &task);
    let auth = authority(&task, &f, Some(REPORT_SCHEMA));
    let before = record(&store, &task);
    let snapshot = snapshot_dir(&store, &before);
    assert!(snapshot.is_dir());
    let mut fake = Fake::live(true).reading(Some(done(1)));
    let (closed, settlement) = store
        .settle_incomplete(&task, revision, &mut fake)
        .unwrap()
        .unwrap();
    assert_eq!(settlement, Settlement::AcceptedLate);
    assert_eq!(closed.state, SubmissionState::Accepted);
    assert_eq!(closed.step, None);
    assert_eq!(closed.detail, None);
    // One read settled it; nothing waited or was released.
    assert_eq!(fake.counts(), (1, 0, false));
    let after = record(&store, &task);
    assert_eq!(after.submission, closed);
    assert_eq!(after.revision, revision);
    assert_eq!(after.draft, before.draft);
    assert_eq!(after.created, before.created);
    // The remote holds the file now: the local copy and its quota go, the metadata stays.
    assert_eq!(after.attachments, before.attachments);
    assert_eq!(after.snapshot_id, None);
    assert!(!snapshot.exists());
    assert_eq!(used_quota(&store), 0);
    assert!(
        store
            .settle_incomplete(&task, revision, &mut Fake::live(true))
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        store.submit(
            &task,
            revision,
            || Some(auth.clone()),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| unreachable!(),
        ),
        Err(StoreError::Conflict)
    ));

    // Output that is not this conclusion's never passes, whatever else the node says.
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (_, revision) = unknown_report(&store, &task);
    let before = record(&store, &task);
    for other in [
        done(2),
        NodeState {
            task_id: None,
            ..done(1)
        },
        NodeState {
            task_id: Some("another-task".into()),
            ..done(1)
        },
        // A pass need not spell out its conclusion (F5), but a missing state
        // cannot stand in for done even if the file IDs happen to match.
        NodeState {
            state: String::new(),
            conclusion: None,
            ..done(1)
        },
        NodeState {
            conclusion: Some("failed".into()),
            ..done(1)
        },
        NodeState {
            fields: Some(serde_json::json!({"report": FIXED})),
            ..done(1)
        },
    ] {
        let mut fake = Fake::live(true).reading(Some(other));
        assert_eq!(
            store.settle_incomplete(&task, revision, &mut fake).unwrap(),
            Some((before.submission.clone(), Settlement::Unconfirmed))
        );
        assert_eq!(fake.counts(), (1, 0, false));
        assert_eq!(record(&store, &task), before);
    }
}

/// The node does not hold the conclusion once the window closed: the task is
/// released with the summary and the row is closed as released, keeping where it
/// stopped, its facts and its files. A release the remote does not confirm, or an
/// Issue that cannot be read, writes nothing.
#[test]
fn settle_releases_after_the_window_or_stays_unconfirmed() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (f, revision) = unknown_report(&store, &task);
    let auth = authority(&task, &f, Some(REPORT_SCHEMA));
    let before = record(&store, &task);
    let snapshot = snapshot_dir(&store, &before);
    let unconfirmed = Some((before.submission.clone(), Settlement::Unconfirmed));

    // The Issue cannot be read: one read, no wait, no release, no write.
    let mut fake = Fake::live(true);
    assert_eq!(
        store.settle_incomplete(&task, revision, &mut fake).unwrap(),
        unconfirmed
    );
    assert_eq!(fake.counts(), (1, 0, false));
    assert_eq!(record(&store, &task), before);

    // Read, wait, read, wait, read: then one release, which the remote does not confirm.
    let mut fake = Fake::live(true);
    for _ in 0..WINDOW {
        fake = fake.reading(Some(pending(1)));
    }
    assert_eq!(
        store.settle_incomplete(&task, revision, &mut fake).unwrap(),
        unconfirmed
    );
    assert_eq!(fake.counts(), (WINDOW, WINDOW - 1, true));
    assert_eq!(record(&store, &task), before);

    // Losing the original running node at any read disallows a release.
    for other in [
        None,
        Some(pending(2)),
        Some(NodeState {
            round: None,
            ..pending(1)
        }),
        Some(NodeState {
            task_id: None,
            ..pending(1)
        }),
        Some(NodeState {
            task_id: Some("other".into()),
            ..pending(1)
        }),
        Some(NodeState {
            state: "waiting".into(),
            ..pending(1)
        }),
        Some(NodeState {
            state: "running".into(),
            ..done(1)
        }),
    ] {
        let mut fake = Fake::live(true)
            .reading(Some(pending(1)))
            .reading(other)
            .reading(Some(pending(1)));
        fake.confirms = true;
        assert_eq!(
            store.settle_incomplete(&task, revision, &mut fake).unwrap(),
            unconfirmed
        );
        assert_eq!(fake.counts(), (2, 1, false));
        assert_eq!(record(&store, &task), before);
    }
    let mut fake = Fake::live(true);
    for _ in 0..WINDOW {
        fake = fake.reading(Some(pending(1)));
    }
    fake.after_window = Some(None);
    assert_eq!(
        store.settle_incomplete(&task, revision, &mut fake).unwrap(),
        unconfirmed
    );
    assert_eq!(fake.counts(), (WINDOW, WINDOW - 1, false));
    assert_eq!(fake.status_reads, 2);
    assert_eq!(record(&store, &task), before);

    // Only a running task and a matching running node throughout allow one release.
    let mut fake = Fake::live(true);
    for _ in 0..WINDOW {
        fake = fake.reading(Some(pending(1)));
    }
    fake.confirms = true;
    let (closed, settlement) = store
        .settle_incomplete(&task, revision, &mut fake)
        .unwrap()
        .unwrap();
    assert_eq!(settlement, Settlement::Released);
    assert_eq!(fake.counts(), (WINDOW, WINDOW - 1, true));
    assert_eq!(closed.state, SubmissionState::Unknown);
    assert_eq!(closed.step, Some(SubmissionStep::Conclusion));
    assert_eq!(closed.detail, Some(Stop::Released));
    let after = record(&store, &task);
    assert_eq!(after.submission, closed);
    // Nothing was bound to the file, so its local copy and the facts stay.
    assert_eq!(after.created, before.created);
    assert_eq!(after.snapshot_id, before.snapshot_id);
    assert!(snapshot.is_dir());
    assert_eq!(used_quota(&store), BODY.len() as u64);
    // Closed means closed: no second settlement and no resubmission.
    let mut again = Fake::live(true);
    assert!(
        store
            .settle_incomplete(&task, revision, &mut again)
            .unwrap()
            .is_none()
    );
    assert_eq!(again.counts(), (0, 0, false));
    assert!(matches!(
        store.submit(
            &task,
            revision,
            || Some(auth.clone()),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| unreachable!(),
        ),
        Err(StoreError::NotResubmittable)
    ));
}

#[test]
fn settle_never_releases_a_task_that_ended_during_the_window() {
    for landed in [true, false] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let (_, revision) = unknown_report(&store, &task);
        let mut fake = Fake::live(true);
        for _ in 0..WINDOW {
            fake = fake.reading(Some(pending(1)));
        }
        fake.after_window = Some(Some(false));
        fake = fake.reading(landed.then(|| done(1)));
        let (_, settlement) = store
            .settle_incomplete(&task, revision, &mut fake)
            .unwrap()
            .unwrap();
        assert_eq!(
            settlement,
            if landed {
                Settlement::AcceptedLate
            } else {
                Settlement::RemoteEnded
            }
        );
        assert_eq!(fake.counts(), (WINDOW + 1, WINDOW - 1, false));
        assert_eq!(fake.status_reads, 2);
    }
}

/// A row that changed while the remote was read is not overwritten: the write is
/// fenced by the state and detail that were read.
#[test]
fn settle_does_not_overwrite_a_row_that_changed_meanwhile() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (_, revision) = unknown_report(&store, &task);
    let before = record(&store, &task);
    let mut racing = Racing {
        store: &store,
        task: &task,
    };
    assert!(matches!(
        store.settle_incomplete(&task, revision, &mut racing),
        Err(StoreError::Conflict)
    ));
    let after = record(&store, &task);
    // The other writer's fact stands; nothing else moved.
    assert_eq!(after.submission.detail, Some(Stop::Interrupted));
    assert_eq!(after.submission.state, before.submission.state);
    assert_eq!(after.created, before.created);
    assert_eq!(after.snapshot_id, before.snapshot_id);
}

/// The release carries what a person needs to check: the conclusion, where the
/// submission stopped and why, every uploaded file with its ID and link, every
/// created defect, the note and reason last, and the closing line. Free text yields
/// when the whole is cut to the limit; the facts and the closing line stay.
#[test]
fn release_summary_names_the_conclusion_what_was_created_and_where_it_stopped() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let defect = |title: &str| NewDefect {
        title: title.into(),
        severity: DefectSeverity::Major,
        found_stage: FoundStage::Test,
        description: None,
    };
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let turn = store
        .begin(&task, Some(REPORT_SCHEMA), f.source.clone(), 0)
        .unwrap();
    fs::write(turn.path().join("files/report.bin"), BODY).unwrap();
    let result = serde_json::json!({
        "conclusion": "fail",
        "reason": "金额不一致",
        "note": "复现稳定",
        "fields": {"report": {"file": "report.bin"}},
        "defects": [defect("退款差异"), defect("wrong currency")],
    });
    write_result(&turn, &result.to_string().into_bytes());
    let revision = store.promote(turn, &f.finish()).unwrap();
    let auth = authority(&task, &f, Some(REPORT_SCHEMA));
    let unknown = store
        .submit(
            &task,
            revision,
            || Some(auth.clone()),
            |_| unreachable!(),
            |request| receive_upload_at(request, Uuid::parse_str(UPLOAD).unwrap(), Some(LINK)),
            |request| match request.ordinal {
                0 => confirmed_defect(&request, Uuid::parse_str(FIXED).unwrap()),
                _ => CreateDefectReply::Unknown,
            },
            |_| unreachable!(),
        )
        .unwrap();
    assert_eq!(
        unknown.step,
        Some(SubmissionStep::CreateDefect { ordinal: 1 })
    );
    let summary = closing::release_summary(&record(&store, &task));
    assert_eq!(
        summary,
        format!(
            "码灵的本次提交未得到确认，已释放本任务，节点未由码灵记为结论。\n\
         结论：本轮不通过\n\
         停在：创建第 2 个缺陷\n\
         停因：delivery.create_defect_unknown\n\
         已上传附件：\n\
         - report.bin（附件 {UPLOAD}，{LINK}）\n\
         已创建缺陷：\n\
         - 退款差异（缺陷 {FIXED}）\n\
         备注：复现稳定\n\
         原因：金额不一致\n\
         请在 Multica 核实后处理。\n"
        )
    );

    // A long note yields to the limit; the facts before it and the closing line stay.
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    // An existing attachment makes verification necessary before the send.
    let long = "字".repeat(crate::multica_delivery::MAX_OUTPUT_CHARS / 2);
    let result = serde_json::json!({
        "conclusion": "pass", "note": long, "fields": {"report": EXISTING}
    });
    let revision = publish(
        &store,
        &task,
        &f,
        Some(REPORT_SCHEMA),
        0,
        &serde_json::to_vec(&result).unwrap(),
    );
    let auth = authority(&task, &f, Some(REPORT_SCHEMA));
    store
        .submit(
            &task,
            revision,
            || Some(auth.clone()),
            |_| Err(VerificationError::Unavailable),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| unreachable!(),
        )
        .unwrap_err();
    let summary = closing::release_summary(&record(&store, &task));
    assert!(
        summary.chars().count() <= 4000,
        "{}",
        summary.chars().count()
    );
    assert!(summary.starts_with(
        "码灵的本次提交未得到确认，已释放本任务，节点未由码灵记为结论。\n\
         结论：通过\n\
         停在：核验引用\n\
         停因：delivery.verification.unavailable\n\
         备注：字字字"
    ));
    assert!(summary.ends_with("请在 Multica 核实后处理。\n"));
    assert!(summary.matches('字').count() < long.chars().count());
    for absent in ["原因", "已上传附件", "已创建缺陷"] {
        assert!(
            !summary.contains(absent),
            "unexpected {absent:?} in:\n{summary}"
        );
    }

    // A block names its reason alone.
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let next = DirectFixture::new(&task.owner, "prompt-2", 0);
    publish(
        &store,
        &task,
        &next,
        None,
        0,
        r#"{"conclusion":"blocked","category":"upstream","reason":"等待上游"}"#.as_bytes(),
    );
    let summary = closing::release_summary(&record(&store, &task));
    assert_eq!(
        summary,
        "码灵的本次提交未得到确认，已释放本任务，节点未由码灵记为结论。\n\
         结论：受阻\n\
         停在：未知\n\
         停因：无\n\
         原因：等待上游\n\
         请在 Multica 核实后处理。\n"
    );
}
