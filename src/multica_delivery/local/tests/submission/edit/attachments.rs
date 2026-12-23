use super::super::*;
use super::{edit_cmd, manual_record};
use ResourceRef::Attachment;
use SubmissionState::{Accepted, Ready, Rejected};
use SubmissionStep::Conclusion;
use creation::{assert_receipts, mixed_conclusion, mixed_refs, resume};
use references::evidence;
use serde_json::json;
use std::collections::BTreeSet;
use uuid::Uuid;

const SCHEMA: &[u8] = br#"[{"key":"z","type":"file"},{"key":"a","type":"file"}]"#;
const A: &[u8] = b"producer bytes";
const Z: &[u8] = b"last\0file";

fn reason(value: &str) -> RevisionChanges {
    RevisionChanges {
        reason: Some(value.into()),
        ..Default::default()
    }
}

fn upload(request: UploadRequest<'_>, expected: &[u8], id: Uuid) -> UploadReply {
    let mut bytes = Vec::new();
    request.reader.read_to_end(&mut bytes).unwrap();
    assert_eq!(request.bytes, expected.len() as u64);
    assert_eq!(bytes, expected);
    UploadReply::Confirmed(UploadConfirmation {
        task: request.task.clone(),
        revision: request.revision,
        operation_id: request.operation_id,
        field: request.field.into(),
        attachment_id: id,
    })
}

// Each publication has a new material offer and a different z payload. Only a's
// field, display name, length and contents survive the ordinary replacement.
fn publish_pair(
    store: &DeliveryStore,
    task: &DeliveryTask,
    previous: u64,
    attempt: u32,
    z: &[u8],
) -> (SubmissionAuthority, u64) {
    let f = DirectFixture::new(&task.owner, "prompt-1", attempt);
    let set = offer(store, task);
    let result = json!({"conclusion":"fail", "reason":"mismatch", "fields":{
        "a":{"material_id":set.files.attachments[0].field}, "z":{"file":"last.bin"}
    }});
    let turn = store
        .begin(task, Some(SCHEMA), f.source.clone(), unedited(previous))
        .unwrap()
        .with_materials(set)
        .unwrap();
    fs::write(turn.path().join("files/last.bin"), z).unwrap();
    write_result(&turn, result.to_string().as_bytes());
    let revision = store.promote(turn, &f.finish()).unwrap();
    (authority(task, &f, Some(SCHEMA)), revision)
}

// All ledger and snapshot assertions below use a single-task database.
fn assert_uploads(store: &DeliveryStore, expected: &[(&str, u64, Uuid)]) {
    let actual = store
        .connection()
        .unwrap()
        .prepare("SELECT field, revision, attachment_id FROM delivery_uploads ORDER BY field")
        .unwrap()
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, u64>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(
        actual,
        expected
            .iter()
            .map(|&(field, revision, id)| (field.to_owned(), revision, id.to_string()))
            .collect::<Vec<_>>()
    );
}

fn replacement(
    store: &DeliveryStore,
    task: &DeliveryTask,
) -> (SubmissionAuthority, u64, u64, Uuid) {
    let (first, origin) = publish_pair(store, task, 0, 0, b"old z");
    let a = Uuid::new_v4();
    let rejected = store
        .submit(
            command(task, unedited(origin), Automatic),
            || Some(first.clone()),
            never_verify,
            |request| match request.field {
                "a" => upload(request, A, a),
                "z" => UploadReply::Rejected,
                _ => unreachable!(),
            },
            never_create,
            never_send,
        )
        .unwrap();
    assert_eq!(rejected.state, Rejected);
    assert_eq!(rejected.step, SubmissionStep::Upload { field: "z".into() });
    let (live, revision) = publish_pair(store, task, origin, 1, Z);
    assert!(origin + 1 < revision);
    let published = record(store, task);
    assert!(!published.manual_only);
    assert_eq!(published.edit_generation, 0);
    assert_eq!(published.submission, None);
    assert_uploads(store, &[("a", origin, a)]);
    (live, revision, origin, a)
}

fn verify(
    request: VerificationRequest<'_>,
    task: &DeliveryTask,
    revision: u64,
    refs: &[ResourceRef],
) -> Result<VerificationEvidence, VerificationError> {
    assert_eq!((request.task, request.revision), (task, revision));
    assert_eq!(
        request.references,
        &BTreeSet::from_iter(refs.iter().copied())
    );
    Ok(evidence(task, revision, refs))
}

fn correct_refusal(store: &DeliveryStore, live: &SubmissionAuthority, op: &Submission) -> u64 {
    assert_eq!((op.state, &op.step), (Rejected, &Conclusion));
    let claim = || Some(live.clone());
    let review = store
        .review_revision(
            RevisionCommand {
                task: &live.task,
                expected_revision: op.revision,
                operation_id: op.operation_id,
            },
            claim,
        )
        .unwrap();
    let next = store
        .save_revision(&review.ticket, reason("corrected"), claim)
        .unwrap();
    assert_eq!(next, op.revision + 1);
    next
}

#[test]
fn discarded_edit_uploads_both_pending_fields_and_sends_once_in_the_same_submission() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish_pair(&store, &task, 0, 0, Z);
    let claim = || Some(live.clone());
    let view = store
        .take_over_edit(edit_cmd(&task, revision, 0), claim)
        .unwrap();
    assert_eq!(store.discard_edit(&view.ticket, claim).unwrap(), 2);
    let original = manual_record(&store, &live, revision, 2);
    let [a, z] = [Uuid::new_v4(), Uuid::new_v4()];
    let receipts = [("a", revision, a), ("z", revision, z)];
    let mut uploads = Vec::new();
    let mut conclusion = None;
    let accepted = store
        .submit(
            command(&task, original.version(), Explicit),
            claim,
            never_verify,
            |request| {
                let i = uploads.len();
                let (field, name, contents) = [("a", "report.html", A), ("z", "last.bin", Z)][i];
                assert_eq!((request.task, request.revision), (&task, revision));
                assert_eq!((request.field, request.name), (field, name));
                assert_uploads(&store, &receipts[..i]);
                uploads.push(request.operation_id);
                upload(request, contents, receipts[i].2)
            },
            never_create,
            |request| {
                assert_eq!((request.task, request.revision), (&task, revision));
                assert_uploads(&store, &receipts);
                assert_eq!(
                    request.delivery,
                    &Delivery::Fail {
                        fields: [
                            ("a".into(), FieldValue::Text(a.to_string())),
                            ("z".into(), FieldValue::Text(z.to_string())),
                        ]
                        .into(),
                        reason: "mismatch".into(),
                        note: None,
                        defects: vec![],
                        bug_ids: vec![],
                    }
                );
                conclusion = Some(request.operation_id);
                SubmissionReply::Accepted
            },
        )
        .unwrap();
    assert_eq!((accepted.state, &accepted.step), (Accepted, &Conclusion));
    assert_eq!(uploads, [accepted.operation_id; 2]);
    assert_eq!(conclusion, Some(accepted.operation_id));
    assert_eq!(observe(&store, &live, original.version()), accepted);
    assert_uploads(&store, &receipts);
    assert_eq!(record(&store, &task).draft, original.draft);
}

fn mixed_ready(
    paths: &GoldBandPaths,
    task: &DeliveryTask,
) -> (SubmissionAuthority, Submission, u64, [Uuid; 2]) {
    let store = DeliveryStore::open(paths).unwrap();
    let (live, revision, origin, a) = replacement(&store, task);
    let claim = || Some(live.clone());
    let view = store
        .take_over_edit(edit_cmd(task, revision, 0), claim)
        .unwrap();
    assert!(view.record.manual_only && view.record.is_editing());
    let edited = store
        .save_edit(&view.ticket, reason("edited"), claim)
        .unwrap();
    assert_eq!(edited, revision + 1);
    drop(store);

    let store = DeliveryStore::open(paths).unwrap();
    let saved = manual_record(&store, &live, edited, 2);
    assert_eq!(
        saved.draft.as_ref().unwrap().fields(),
        view.record.draft.as_ref().unwrap().fields()
    );
    assert_uploads(&store, &[("a", origin, a)]);
    let z = Uuid::new_v4();
    let valid = Cell::new(true);
    let verified = Cell::new(false);
    let mut sent = None;
    let ready = store
        .submit(
            command(task, saved.version(), Explicit),
            || valid.get().then(|| live.clone()),
            |request| {
                verified.set(true);
                verify(request, task, edited, &[Attachment(a)])
            },
            |request| {
                assert!(verified.get());
                assert_eq!((request.task, request.revision), (task, edited));
                assert_eq!((request.field, request.name), ("z", "last.bin"));
                assert_eq!(sent.replace(request.operation_id), None);
                let reply = upload(request, Z, z);
                valid.set(false);
                reply
            },
            never_create,
            never_send,
        )
        .unwrap();
    assert_eq!(sent, Some(ready.operation_id));
    assert_eq!((ready.state, ready.revision), (Ready, edited));
    assert_eq!(ready.step, SubmissionStep::Upload { field: "z".into() });
    assert_uploads(&store, &[("a", origin, a), ("z", edited, z)]);
    assert_eq!(record(&store, task).draft, saved.draft);
    (live, ready, origin, [a, z])
}

#[test]
fn changing_the_current_upload_during_ready_verification_cannot_advance_the_edited_draft() {
    let (_tmp, paths, task) = setup();
    let (live, ready, origin, [a, z]) = mixed_ready(&paths, &task);
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let claim = || Some(live.clone());
    let other = Uuid::new_v4();
    let result = store.resume_ready(
        resume(&task, &ready),
        claim,
        |request| {
            let original = verify(request, &task, ready.revision, &[Attachment(a), Attachment(z)])?;
            assert_eq!(peer.connection().unwrap().execute(
                "UPDATE delivery_uploads SET attachment_id=?1 WHERE field='z' AND revision=?2 AND attachment_id=?3",
                params![other.to_string(), ready.revision, z.to_string()],
            ).unwrap(), 1);
            Ok(original)
        },
        never_upload,
        never_create,
        never_send,
    );
    assert!(matches!(result, Err(StoreError::Corrupt)), "{result:?}");
    assert_uploads(&peer, &[("a", origin, a), ("z", ready.revision, other)]);
    assert_eq!(record(&peer, &task).submission.as_ref(), Some(&ready));

    // The same replacement now predates preflight; even verification must not run.
    let retry = peer.resume_ready(
        resume(&task, &ready),
        claim,
        never_verify,
        never_upload,
        never_create,
        never_send,
    );
    assert!(matches!(retry, Err(StoreError::Corrupt)), "{retry:?}");
    assert_eq!(record(&store, &task).submission, Some(ready));
}

#[test]
fn editing_preserves_the_old_upload_and_promotes_only_the_new_ready_receipt_after_refusal() {
    let (_tmp, paths, task) = setup();
    let (live, ready, origin, [a, z]) = mixed_ready(&paths, &task);
    let edited = ready.revision;
    let claim = || Some(live.clone());
    let receipts = [("a", origin, a), ("z", edited, z)];
    let verified = Cell::new(false);
    let store = DeliveryStore::open(&paths).unwrap();
    let saved = record(&store, &task);
    assert_eq!(observe(&store, &live, saved.version()), ready);
    let refs = [Attachment(a), Attachment(z)];
    let resolved = |reason: &str| Delivery::Fail {
        fields: [
            ("a".into(), FieldValue::Text(a.to_string())),
            ("z".into(), FieldValue::Text(z.to_string())),
        ]
        .into(),
        reason: reason.into(),
        note: None,
        defects: vec![],
        bug_ids: vec![],
    };
    let rejected = store
        .resume_ready(
            resume(&task, &ready),
            claim,
            |request| {
                verified.set(true);
                verify(request, &task, edited, &refs)
            },
            never_upload,
            never_create,
            |request| {
                assert!(verified.get());
                assert_eq!(request.operation_id, ready.operation_id);
                assert_eq!(request.delivery, &resolved("edited"));
                SubmissionReply::Rejected
            },
        )
        .unwrap();
    assert_eq!(rejected.operation_id, ready.operation_id);
    let next = correct_refusal(&store, &live, &rejected);
    let corrected = record(&store, &task);
    assert!(corrected.manual_only && !corrected.is_editing());
    assert!(corrected.edit_generation >= saved.edit_generation);
    assert_eq!(
        corrected.draft.as_ref().unwrap().fields(),
        saved.draft.as_ref().unwrap().fields()
    );
    verified.set(false);
    let accepted = store
        .submit(
            command(&task, corrected.version(), Explicit),
            claim,
            |request| {
                verified.set(true);
                verify(request, &task, next, &refs)
            },
            never_upload,
            never_create,
            |request| {
                assert!(verified.get());
                assert_eq!(request.delivery, &resolved("corrected"));
                SubmissionReply::Accepted
            },
        )
        .unwrap();
    assert_eq!(accepted.state, Accepted);
    assert_ne!(accepted.operation_id, ready.operation_id);
    assert_uploads(&store, &receipts);
}

fn proof(store: &DeliveryStore) -> Option<Vec<u8>> {
    store
        .connection()
        .unwrap()
        .query_row("SELECT revision_proof FROM deliveries", [], |r| r.get(0))
        .unwrap()
}

// This is an exact manifest match with a well-formed UUID. Only its purported
// provenance is impossible: the published revision has no operation at all.
fn insert_z(store: &DeliveryStore, revision: u64) {
    assert_eq!(store.connection().unwrap().execute(
        "INSERT INTO delivery_uploads(task_key,field,name,bytes,digest,revision,attachment_id)
         SELECT task_key,'z','last.bin',?1,?2,?3,?4 FROM deliveries",
        params![Z.len(), blake3::hash(Z).as_bytes(), revision, Uuid::new_v4().to_string()],
    ).unwrap(), 1);
}

#[test]
fn a_current_upload_without_an_operation_cannot_seed_the_first_takeover() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision, _, _) = replacement(&store, &task);
    insert_z(&store, revision);
    assert!(matches!(
        store.take_over_edit(edit_cmd(&task, revision, 0), || Some(live.clone())),
        Err(StoreError::Corrupt)
    ));
    let after = record(&store, &task);
    assert!(!after.manual_only);
    assert_eq!(after.edit_generation, 0);
    assert_eq!(proof(&store), None);
    assert!(!has_operation(&store));
}

const CHANGE_ORIGIN: &str = "UPDATE delivery_uploads SET revision=revision+1 WHERE field='a'";

#[test]
fn neither_retake_save_nor_submission_can_rebase_a_changed_receipt_set() {
    for fault in [
        "DELETE FROM delivery_uploads WHERE field='a'",
        "UPDATE delivery_uploads SET attachment_id='72442c29-31a0-4c86-8952-7a3a9ae73070' WHERE field='a'",
        CHANGE_ORIGIN,
        "current z",
        "backdated z",
    ] {
        for saved in [false, true] {
            let (_tmp, paths, task) = setup();
            let store = DeliveryStore::open(&paths).unwrap();
            let (live, revision, origin, _) = replacement(&store, &task);
            let claim = || Some(live.clone());
            let view = store
                .take_over_edit(edit_cmd(&task, revision, 0), claim)
                .unwrap();
            if saved {
                store
                    .save_edit(&view.ticket, reason("edited"), claim)
                    .unwrap();
            }
            let before = record(&store, &task);
            let baseline = proof(&store).unwrap();
            match fault {
                "current z" => insert_z(&store, before.revision),
                "backdated z" => insert_z(&store, origin),
                sql => inject_fault(&store, sql),
            }
            drop(store);
            let store = DeliveryStore::open(&paths).unwrap();
            let cmd = edit_cmd(&task, before.revision, before.edit_generation);
            if saved {
                let result = store.submit(
                    command(&task, before.version(), Explicit),
                    claim,
                    never_verify,
                    never_upload,
                    never_create,
                    never_send,
                );
                assert!(
                    matches!(result, Err(StoreError::Corrupt)),
                    "{fault}: {result:?}"
                );
                assert!(
                    matches!(store.take_over_edit(cmd, claim), Err(StoreError::Corrupt)),
                    "{fault}"
                );
            } else {
                assert!(
                    matches!(store.retake_edit(cmd, claim), Err(StoreError::Corrupt)),
                    "{fault}"
                );
                let result = store.save_edit(&view.ticket, reason("changed"), claim);
                assert!(
                    matches!(result, Err(StoreError::Corrupt)),
                    "{fault}: {result:?}"
                );
            }
            let after = record(&store, &task);
            assert_eq!(after.revision, before.revision);
            assert_eq!(after.edit_generation, before.edit_generation);
            assert_eq!(after.draft, before.draft);
            assert_eq!(proof(&store), Some(baseline));
            assert!(!has_operation(&store));
        }
    }
}

#[test]
fn the_first_writer_rechecks_historical_uploads_after_resource_verification() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let (live, revision, _, a) = replacement(&store, &task);
    let claim = || Some(live.clone());
    let view = store
        .take_over_edit(edit_cmd(&task, revision, 0), claim)
        .unwrap();
    let edited = store
        .save_edit(&view.ticket, reason("edited"), claim)
        .unwrap();
    let mut verified = false;
    let result = store.submit(
        command(
            &task,
            DeliveryVersion {
                revision: edited,
                edit_generation: 2,
            },
            Explicit,
        ),
        claim,
        |request| {
            verified = true;
            inject_fault(&peer, CHANGE_ORIGIN);
            verify(request, &task, edited, &[Attachment(a)])
        },
        never_upload,
        never_create,
        never_send,
    );
    assert!(verified);
    assert!(matches!(result, Err(StoreError::Corrupt)), "{result:?}");
    assert!(!has_operation(&store));
}

// Build a pre-takeover (v8) manual draft solely via creation and refusal APIs.
fn locked_manual(
    store: &DeliveryStore,
    task: &DeliveryTask,
) -> (SubmissionAuthority, u64, Uuid, [Uuid; 2]) {
    let report = Uuid::new_v4();
    let (live, ready, ids) = creation::ready::pause(store, task, Some(report), 2);
    let refs = mixed_refs(Some(report), &ids);
    let rejected = store
        .resume_ready(
            resume(task, &ready),
            || Some(live.clone()),
            |request| verify(request, task, ready.revision, &refs),
            never_upload,
            never_create,
            |_| SubmissionReply::Rejected,
        )
        .unwrap();
    let manual = correct_refusal(store, &live, &rejected);
    let before = record(store, task);
    assert!(before.manual_only);
    assert_eq!(before.edit_generation, 0);
    assert_eq!(before.submission, None);
    assert_uploads(store, &[("report", ready.revision, report)]);
    assert_receipts(store, task, ready.revision, &ids);
    (live, manual, report, ids)
}

#[test]
fn taking_over_a_v8_manual_revision_keeps_the_created_defects_and_report_locked() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, manual, report, ids) = locked_manual(&store, &task);
    let claim = || Some(live.clone());
    let view = store
        .take_over_edit(edit_cmd(&task, manual, 0), claim)
        .unwrap();
    assert_eq!(view.attachments[0].name, "report.bin");
    assert_eq!(view.locked_bug_ids, ids);
    let next = store
        .save_edit(&view.ticket, reason("edited"), claim)
        .unwrap();
    drop(store);
    let store = DeliveryStore::open(&paths).unwrap();
    let refs = mixed_refs(Some(report), &ids);
    let mut expected = mixed_conclusion(report, &ids);
    let Delivery::Fail { reason, .. } = &mut expected else {
        unreachable!()
    };
    *reason = "edited".into();
    let verified = Cell::new(false);
    let op = store
        .submit(
            command(
                &task,
                DeliveryVersion {
                    revision: next,
                    edit_generation: 2,
                },
                Explicit,
            ),
            claim,
            |request| {
                verified.set(true);
                verify(request, &task, next, &refs)
            },
            never_upload,
            never_create,
            |request| {
                assert!(verified.get());
                assert_eq!(request.delivery, &expected);
                SubmissionReply::Accepted
            },
        )
        .unwrap();
    assert_eq!(op.state, Accepted);
    assert_uploads(&store, &[("report", manual - 1, report)]);
    assert_receipts(&store, &task, manual - 1, &ids);
    assert_receipts(&store, &task, next, &[]);
}

#[test]
fn the_first_takeover_must_validate_not_replace_the_v8_proof_and_its_locked_resources() {
    for fault in [
        "UPDATE deliveries SET revision_proof=zeroblob(32)",
        "DELETE FROM delivery_uploads WHERE field='report'",
        "DELETE FROM delivery_defects WHERE ordinal=0",
    ] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let (live, manual, _, _) = locked_manual(&store, &task);
        let before = record(&store, &task);
        inject_fault(&store, fault);
        let damaged = proof(&store).unwrap();
        let result = store.take_over_edit(edit_cmd(&task, manual, 0), || Some(live.clone()));
        assert!(matches!(result, Err(StoreError::Corrupt)), "{fault}");
        assert_eq!(proof(&store), Some(damaged));
        let after = record(&store, &task);
        assert_eq!((after.revision, after.edit_generation), (manual, 0));
        assert!(after.manual_only);
        assert_eq!(after.draft, before.draft);
        assert!(!has_operation(&store));
    }
}

fn snapshot(store: &DeliveryStore) -> PathBuf {
    let id: String = store
        .connection()
        .unwrap()
        .query_row("SELECT snapshot_id FROM deliveries", [], |r| r.get(0))
        .unwrap();
    store.root.join(files::managed_name(&id, false).unwrap())
}

#[test]
fn takeover_needs_only_metadata_but_failed_copy_quota_and_commit_keep_the_original_edit() {
    let (tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision, origin, a) = replacement(&store, &task);
    let claim = || Some(live.clone());
    let dir = snapshot(&store);
    let offline = tmp.path().join("offline");
    fs::rename(&dir, &offline).unwrap();
    let view = store
        .take_over_edit(edit_cmd(&task, revision, 0), claim)
        .unwrap();
    assert_eq!(
        view.attachments,
        [
            ReviewAttachment {
                field: "a".into(),
                name: "report.html".into(),
                bytes: A.len() as u64
            },
            ReviewAttachment {
                field: "z".into(),
                name: "last.bin".into(),
                bytes: Z.len() as u64
            },
        ]
    );
    fs::rename(&offline, &dir).unwrap();
    let baseline = proof(&store).unwrap();
    let bytes = (A.len() + Z.len()) as u64;
    let intact = |store: &DeliveryStore, used: u64| {
        let actual = record(store, &task);
        assert!(actual.manual_only && actual.is_editing());
        assert_eq!(
            (actual.revision, actual.edit_generation),
            (revision, view.ticket.generation())
        );
        assert_eq!(actual.source, view.record.source);
        assert_eq!(actual.draft, view.record.draft);
        assert_eq!(actual.submission, None);
        assert_eq!(proof(store).as_ref(), Some(&baseline));
        assert_eq!(snapshot(store), dir);
        assert_uploads(store, &[("a", origin, a)]);
        let facts: (u64, bool) = store
            .connection()
            .unwrap()
            .query_row(
                "SELECT used, EXISTS(SELECT 1 FROM delivery_resources) FROM quota",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(facts, (used, false));
        let dirs = fs::read_dir(&store.root)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|p| p.is_dir())
            .collect::<Vec<_>>();
        assert_eq!(dirs, [dir.clone()]);
    };
    let save = |store: &DeliveryStore| store.save_edit(&view.ticket, reason("edited"), claim);
    // Fail on the second blob, after copying the first into the candidate.
    let last = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| fs::read(path).unwrap() == Z)
        .unwrap();
    fs::write(&last, [b'!'; Z.len()]).unwrap();
    let result = save(&store);
    assert!(
        matches!(
            result,
            Err(
                StoreError::File(FileError::Changed | FileError::InvalidSnapshot)
                    | StoreError::Corrupt
            )
        ),
        "{result:?}"
    );
    fs::write(&last, Z).unwrap();
    intact(&store, bytes);

    let used = MAX_COMMITTED_BYTES - bytes + 1;
    inject_fault(&store, &format!("UPDATE quota SET used={used}"));
    let result = save(&store);
    assert!(matches!(result, Err(StoreError::Capacity)), "{result:?}");
    intact(&store, used);
    inject_fault(&store, &format!("UPDATE quota SET used={bytes}"));

    // Veto the publication, not the earlier reservation of temporary space.
    let veto = veto_next_commit(&store, false);
    let armed = Arc::clone(&veto);
    store
        .connection()
        .unwrap()
        .update_hook(Some(move |action, _: &str, table: &str, _: i64| {
            if action == rusqlite::hooks::Action::SQLITE_UPDATE && table == "deliveries" {
                armed.store(true, Ordering::SeqCst);
            }
        }));
    let result = save(&store);
    assert!(matches!(result, Err(StoreError::Sqlite(_))), "{result:?}");
    assert!(!veto.load(Ordering::SeqCst));
    intact(&store, bytes);
    drop(store);
    let store = DeliveryStore::open(&paths).unwrap();
    intact(&store, bytes);
    assert_eq!(save(&store).unwrap(), revision + 1);
    assert_ne!(snapshot(&store), dir);
    assert_uploads(&store, &[("a", origin, a)]);
}

#[test]
fn save_edit_freezes_an_independent_snapshot_at_the_aggregate_limit() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let turn = store
        .begin(&task, Some(REPORT_SCHEMA), f.source.clone(), unedited(0))
        .unwrap();
    let path = turn.path().join("files/report.html");
    fs::write(&path, b"R").unwrap();
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_len(files::MAX_ATTACHMENT_BYTES)
        .unwrap();
    write_result(
        &turn,
        br#"{"conclusion":"pass","fields":{"report":{"file":"report.html"}}}"#,
    );
    let revision = store.promote(turn, &f.finish()).unwrap();
    let live = authority(&task, &f, Some(REPORT_SCHEMA));
    let claim = || Some(live.clone());
    let old = snapshot(&store);
    let view = store
        .take_over_edit(edit_cmd(&task, revision, 0), claim)
        .unwrap();
    assert_eq!(view.attachments[0].bytes, files::MAX_ATTACHMENT_BYTES);
    let changes = RevisionChanges {
        note: RevisionNote::Set("reviewed".into()),
        ..Default::default()
    };
    let start = std::time::Instant::now();
    let next = store.save_edit(&view.ticket, changes, claim).unwrap();
    let elapsed = start.elapsed();
    assert_eq!(next, revision + 1);
    assert_ne!(snapshot(&store), old);
    let mut report = store
        .open_attachment(&task.owner, &task.remote_task_id, next, "report")
        .unwrap();
    assert_eq!(
        report.metadata().unwrap().len(),
        files::MAX_ATTACHMENT_BYTES
    );
    let mut marker = [0];
    report.read_exact(&mut marker).unwrap();
    assert_eq!(&marker, b"R");
    eprintln!(
        "save_edit: bytes={} save={elapsed:?} debug_assertions={}",
        files::MAX_ATTACHMENT_BYTES,
        cfg!(debug_assertions)
    );
}

#[test]
fn edit_and_save_freeze_failure_leaves_the_draft_and_its_approval_untouched() {
    type Facts = (u64, u64, i64, i64, i64, Option<Vec<u8>>);
    let (_tmp, paths, task) = setup();
    let key = store::key(&task.owner, &task.remote_task_id).unwrap();
    let facts = |store: &DeliveryStore| -> Facts {
        let key = key.as_slice();
        store
            .connection()
            .unwrap()
            .query_row(
                "SELECT revision, edit_generation, manual_only, confirmation_generation,
                        defects_confirmed, revision_proof
                 FROM deliveries WHERE task_key=?1",
                [&key],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                    ))
                },
            )
            .unwrap()
    };
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision, origin, a) = replacement(&store, &task);
    let claim = || Some(live.clone());
    let before = record(&store, &task);
    let facts_before = facts(&store);
    assert_eq!((facts_before.0, facts_before.1), (revision, 0));
    let dir = snapshot(&store);
    let baseline = proof(&store);

    // The read-only preview accepted the metadata; a frozen blob then changes.
    let last = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| fs::read(path).unwrap() == Z)
        .unwrap();
    fs::write(&last, [b'!'; Z.len()]).unwrap();
    let result = store.edit_and_save(edit_cmd(&task, revision, 0), reason("edited"), claim);
    assert!(
        matches!(
            result,
            Err(
                StoreError::File(FileError::Changed | FileError::InvalidSnapshot)
                    | StoreError::Corrupt
            )
        ),
        "{result:?}"
    );

    // A failed save is not a takeover: no occupation, no revoked approval,
    // no manual flag and no new generation, so the same identity can retry.
    assert_eq!(facts(&store), facts_before);
    let after = record(&store, &task);
    assert_eq!(after.draft, before.draft);
    assert_eq!(after.submission, None);
    assert_eq!(proof(&store), baseline);
    assert_eq!(snapshot(&store), dir);
    assert_uploads(&store, &[("a", origin, a)]);
    let dirs = fs::read_dir(&store.root)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_dir())
        .collect::<Vec<_>>();
    assert_eq!(dirs, [dir]);

    // Once the frozen file is intact again the identical request succeeds.
    fs::write(&last, Z).unwrap();
    let next = store
        .edit_and_save(edit_cmd(&task, revision, 0), reason("edited"), claim)
        .unwrap();
    let saved = record(&store, &task);
    assert_eq!(saved.revision, next);
    assert!(saved.manual_only && !saved.is_editing());
    assert_eq!(saved.edit_generation, 2);
}
