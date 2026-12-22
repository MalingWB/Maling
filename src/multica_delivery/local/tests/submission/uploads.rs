use super::*;
use crate::multica_delivery::MAX_LOCAL_ATTACHMENTS;
use references::evidence;
use serde_json::json;
use std::io::{self, Write};
use std::time::Instant;
use uuid::Uuid;

mod migration;
mod ready;
mod recovery;

const REPORT: &[u8] = br#"{"conclusion":"pass","fields":{"report":{"file":"report.html"}}}"#;
const PAIR_SCHEMA: &[u8] = br#"[
    {"key":"z","type":"file"}, {"key":"a","type":"file"},
    {"key":"existing","type":"file"}, {"key":"link","type":"file"}
]"#;

fn publish_report(
    store: &DeliveryStore,
    task: &DeliveryTask,
    previous: u64,
    attempt: u32,
    bytes: &[u8],
) -> (SubmissionAuthority, u64) {
    let f = DirectFixture::new(&task.owner, "prompt-1", attempt);
    let turn = store
        .begin(
            task,
            Some(REPORT_SCHEMA),
            f.source.clone(),
            unedited(previous),
        )
        .unwrap();
    fs::write(turn.path().join("files/report.html"), bytes).unwrap();
    write_result(&turn, REPORT);
    let revision = store.promote(turn, &f.finish()).unwrap();
    (authority(task, &f, Some(REPORT_SCHEMA)), revision)
}

fn publish_pair(
    store: &DeliveryStore,
    task: &DeliveryTask,
    mixed: bool,
) -> (SubmissionAuthority, u64) {
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let set = offer(store, task);
    let mut result = json!({"conclusion":"fail", "reason":"mismatch", "note":"compare",
        "fields":{"z":{"file":"last.bin"}, "a":{"material_id":set.files.attachments[0].field}}});
    if mixed {
        result["fields"]["existing"] = json!(ID);
        result["fields"]["link"] = json!("https://example.test/report");
        result["bug_ids"] = json!([ID]);
    }
    let turn = store
        .begin(task, Some(PAIR_SCHEMA), f.source.clone(), unedited(0))
        .unwrap()
        .with_materials(set)
        .unwrap();
    fs::write(turn.path().join("files/last.bin"), b"last\0file").unwrap();
    write_result(&turn, result.to_string().as_bytes());
    let revision = store.promote(turn, &f.finish()).unwrap();
    (authority(task, &f, Some(PAIR_SCHEMA)), revision)
}

fn confirmation(request: &UploadRequest<'_>, attachment_id: Uuid) -> UploadConfirmation {
    UploadConfirmation {
        task: request.task.clone(),
        revision: request.revision,
        operation_id: request.operation_id,
        field: request.field.to_owned(),
        attachment_id,
    }
}

fn consume(request: UploadRequest<'_>, expected: &[u8], id: Uuid) -> UploadReply {
    assert_eq!(request.bytes, expected.len() as u64);
    let mut bytes = vec![0; expected.len()];
    request.reader.read_exact(&mut bytes).unwrap();
    assert_eq!(bytes, expected);
    assert_eq!(request.reader.read(&mut [0]).unwrap(), 0);
    UploadReply::Confirmed(confirmation(&request, id))
}

fn upload_step(field: &str) -> SubmissionStep {
    SubmissionStep::Upload {
        field: field.to_owned(),
    }
}

fn receipts(store: &DeliveryStore) -> usize {
    store
        .connection()
        .unwrap()
        .query_row("SELECT COUNT(*) FROM delivery_uploads", [], |r| r.get(0))
        .unwrap()
}

// Only single-task fixtures call this. Enumerate the published snapshot, not a producer directory.
fn blobs(store: &DeliveryStore) -> Vec<PathBuf> {
    let id: String = store
        .connection()
        .unwrap()
        .query_row("SELECT snapshot_id FROM deliveries", [], |r| r.get(0))
        .unwrap();
    fs::read_dir(store.root.join(format!("snapshot-{id}")))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect()
}

pub(super) fn assert_report_uploaded(
    store: &DeliveryStore,
    live: &SubmissionAuthority,
    revision: u64,
    expected: &[u8],
) {
    let task = &live.task;
    let original = record(store, task).draft.unwrap();
    assert!(matches!(
        &original.fields().unwrap()["report"],
        FieldValue::File(_) | FieldValue::Material(_)
    ));
    let id = Uuid::new_v4();
    let uploaded = Cell::new(None);
    let mut sent = None;
    let op = store
        .submit(
            command(task, unedited(revision), Automatic),
            || Some(live.clone()),
            never_verify,
            |request| {
                assert_eq!((request.task, request.revision), (task, revision));
                assert_eq!((request.field, request.name), ("report", "report.html"));
                assert_eq!(uploaded.replace(Some(request.operation_id)), None);
                consume(request, expected, id)
            },
            never_create,
            |request| {
                assert_eq!(uploaded.get(), Some(request.operation_id));
                assert_eq!((request.task, request.revision), (task, revision));
                assert_eq!(
                    request.delivery,
                    &Delivery::Pass {
                        fields: [("report".to_owned(), FieldValue::Text(id.to_string()))].into(),
                        note: None,
                    }
                );
                sent = Some(request.operation_id);
                SubmissionReply::Accepted
            },
        )
        .unwrap();
    assert_eq!(sent, Some(op.operation_id));
    assert_eq!(op.step, SubmissionStep::Conclusion);
    assert_eq!(op.state, SubmissionState::Accepted);
    assert_eq!(receipts(store), 1);
    assert_eq!(record(store, task).draft, Some(original));
    assert_eq!(observe(store, live, unedited(revision)), op);
}

#[test]
fn mixed_fail_verifies_once_then_uploads_in_field_order_before_one_conclusion() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish_pair(&store, &task, true);
    let original = record(&store, &task).draft.unwrap();
    let id = Uuid::parse_str(ID).unwrap();
    let required = [ResourceRef::Attachment(id), ResourceRef::Defect(id)];
    let failed = store.submit(
        command(&task, unedited(revision), Automatic),
        || Some(live.clone()),
        |_| Ok(evidence(&task, revision, &required[..1])),
        never_upload,
        never_create,
        never_send,
    );
    assert!(matches!(
        failed,
        Err(StoreError::Verification(VerificationError::Unverified))
    ));
    assert!(!has_operation(&store));
    assert_eq!(receipts(&store), 0);

    let ids = [Uuid::new_v4(), Uuid::new_v4()];
    let mut expected = original.clone();
    let Delivery::Fail { fields, .. } = &mut expected else {
        panic!("expected fail")
    };
    for (field, id) in ["a", "z"].into_iter().zip(ids) {
        *fields.get_mut(field).unwrap() = FieldValue::Text(id.to_string());
    }
    let verified = Cell::new(false);
    let chain = Cell::new(None);
    let mut uploaded = 0;
    let mut sent = None;
    let op = store
        .submit(
            command(&task, unedited(revision), Automatic),
            || Some(live.clone()),
            |request| {
                assert_eq!(
                    request.references,
                    &std::collections::BTreeSet::from(required)
                );
                assert!(!has_operation(&peer));
                verified.set(true);
                Ok(evidence(&task, revision, &required))
            },
            |request| {
                assert!(verified.get());
                let (field, name, bytes) = [
                    ("a", "report.html", b"producer bytes".as_slice()),
                    ("z", "last.bin", b"last\0file".as_slice()),
                ][uploaded];
                assert_eq!((request.task, request.revision), (&task, revision));
                assert_eq!((request.field, request.name), (field, name));
                assert_eq!(receipts(&peer), uploaded);
                let prior = chain.replace(Some(request.operation_id));
                if uploaded != 0 {
                    assert_eq!(prior, Some(request.operation_id));
                }
                let intent = observe(&peer, &live, unedited(revision));
                assert_eq!(intent.operation_id, request.operation_id);
                assert_eq!(intent.mode, Automatic);
                assert_eq!(intent.state, SubmissionState::Intent);
                assert_eq!(intent.step, upload_step(field));
                let retry = DirectFixture::new(&task.owner, "prompt-1", 1);
                assert!(matches!(
                    peer.begin(&task, Some(PAIR_SCHEMA), retry.source, unedited(revision)),
                    Err(StoreError::Conflict)
                ));
                let id = ids[uploaded];
                uploaded += 1;
                consume(request, bytes, id)
            },
            never_create,
            |request| {
                assert_eq!(chain.get(), Some(request.operation_id));
                assert_eq!(receipts(&peer), 2);
                let detail = record(&peer, &task);
                assert_eq!(detail.draft.as_ref(), Some(&original));
                let intent = detail.submission.unwrap();
                assert_eq!(intent.operation_id, request.operation_id);
                assert_eq!(intent.step, SubmissionStep::Conclusion);
                assert_eq!(intent.state, SubmissionState::Intent);
                assert_eq!(request.delivery, &expected);
                sent = Some(request.operation_id);
                SubmissionReply::Accepted
            },
        )
        .unwrap();
    assert_eq!(uploaded, 2);
    assert_eq!(sent, Some(op.operation_id));
    assert_eq!(op.step, SubmissionStep::Conclusion);
    assert_eq!(op.state, SubmissionState::Accepted);
    drop((store, peer));
    assert_accepted_after_reopen(&paths, &live, &original, &op);
}

#[test]
fn every_manifest_entry_and_the_last_blob_are_preflighted_before_the_first_upload() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish_pair(&store, &task, false);
    let original = record(&store, &task).draft.unwrap();
    let raw: Vec<u8> = store
        .connection()
        .unwrap()
        .query_row("SELECT attachments FROM deliveries", [], |r| r.get(0))
        .unwrap();
    // Preserve the canonical serialization so each mutation tests the intended invariant.
    let manifest: Vec<files::Attachment> = serde_json::from_slice(&raw).unwrap();
    assert_eq!(serde_json::to_vec(&manifest).unwrap(), raw);
    assert_eq!(manifest.len(), 2);
    assert_eq!(manifest[1].field, "z");
    let replace = |data: &[u8]| {
        assert_eq!(
            store
                .connection()
                .unwrap()
                .execute("UPDATE deliveries SET attachments=?1", [data])
                .unwrap(),
            1
        );
    };
    let denied = || {
        let error = assert_denied(&store, &task, unedited(revision), Some(&live));
        assert!(
            matches!(error, StoreError::Corrupt | StoreError::File(_)),
            "{error:?}"
        );
        assert_eq!(receipts(&store), 0);
    };
    // Fault injection after promotion. Every case leaves the first valid file available.
    for damage in ["missing", "extra", "duplicate", "name", "length", "digest"] {
        let mut damaged = manifest.clone();
        match damage {
            "missing" => {
                damaged.pop();
            }
            "extra" => {
                let mut extra = damaged[1].clone();
                extra.field = "unused".into();
                damaged.push(extra);
            }
            "duplicate" => damaged[1].field = "a".into(),
            "name" => damaged[1].name = "different.bin".into(),
            "length" => damaged[1].bytes += 1,
            "digest" => damaged[1].digest[0] ^= 1,
            _ => unreachable!(),
        }
        replace(&serde_json::to_vec(&damaged).unwrap());
        denied();
    }
    replace(&raw);
    let last = blobs(&store)
        .into_iter()
        .find(|p| fs::read(p).unwrap() == b"last\0file")
        .unwrap();
    fs::write(last, b"lost\0file").unwrap(); // same length, wrong digest
    denied();
    assert_eq!(record(&store, &task).draft, Some(original));
}

#[test]
fn pre_send_stamp_change_is_not_sent_without_entering_transport() {
    let (tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish_report(&store, &task, 0, 0, b"published");
    let [blob]: [PathBuf; 1] = blobs(&store).try_into().unwrap();
    let link = tmp.path().join("additional-link");
    let (mut linked, mut uploaded, mut sent) = (None, None, None);
    let result = store.submit(
        command(&task, unedited(revision), Automatic),
        || {
            // Change the pinned file only after the first intent is visible to a peer.
            if linked.is_none()
                && let Some(op) = record(&peer, &task).submission
                && op.state == SubmissionState::Intent
                && op.step == upload_step("report")
            {
                fs::hard_link(&blob, &link).unwrap();
                linked = Some(op.operation_id);
            }
            Some(live.clone())
        },
        never_verify,
        |request| {
            uploaded = Some(request.operation_id);
            UploadReply::Unknown
        },
        never_create,
        |request| {
            sent = Some(request.operation_id);
            SubmissionReply::Accepted
        },
    );
    let operation_id = linked.expect("the first upload intent was not observed");
    fs::remove_file(link).unwrap();
    drop((store, peer));
    let reopened = DeliveryStore::open(&paths).unwrap();
    let persisted = record(&reopened, &task).submission;
    let observed = observe(&reopened, &live, unedited(revision));
    let expected = Submission {
        operation_id,
        revision,
        mode: Automatic,
        step: upload_step("report"),
        state: SubmissionState::NotSent,
    };
    assert_eq!(
        (uploaded, sent, receipts(&reopened)),
        (None, None, 0),
        "{result:?}"
    );
    assert_eq!(
        result.unwrap(),
        expected,
        "persisted={persisted:?}, observed={observed:?}"
    );
    assert_eq!(persisted, Some(expected.clone()));
    assert_eq!(observed, expected);
}

#[cfg(windows)]
fn pinned_blobs(paths: &[PathBuf]) -> usize {
    // Production opens snapshot handles with FILE_SHARE_READ. Probe without writing or truncating.
    const ERROR_SHARING_VIOLATION: i32 = 32;
    paths
        .iter()
        .filter(|p| match fs::OpenOptions::new().write(true).open(p) {
            Ok(_) => false,
            Err(e) => {
                assert_eq!(e.raw_os_error(), Some(ERROR_SHARING_VIOLATION), "{e}");
                true
            }
        })
        .count()
}

#[test]
fn ten_streams_at_the_aggregate_limit_allow_an_unrelated_writer_during_transfer() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let fields: Vec<_> = (0..MAX_LOCAL_ATTACHMENTS)
        .map(|i| format!("file_{i:02}"))
        .collect();
    let schema = serde_json::to_vec(
        &fields
            .iter()
            .map(|key| json!({"key":key,"type":"file"}))
            .collect::<Vec<_>>(),
    )
    .unwrap();
    let turn = store
        .begin(&task, Some(&schema), f.source.clone(), unedited(0))
        .unwrap();
    let size = files::MAX_ATTACHMENT_BYTES / fields.len() as u64;
    let mut body = json!({"conclusion":"pass", "fields":{}});
    for (i, field) in fields.iter().enumerate() {
        let name = format!("{field}.bin");
        let mut file = File::create(turn.path().join("files").join(&name)).unwrap();
        file.write_all(&[i as u8]).unwrap();
        file.set_len(size).unwrap();
        body["fields"][field.as_str()] = json!({"file":name});
    }
    write_result(&turn, body.to_string().as_bytes());
    let revision = store.promote(turn, &f.finish()).unwrap();
    let live = authority(&task, &f, Some(&schema));
    let paths = blobs(&store);
    assert_eq!(paths.len(), fields.len());
    let ids: Vec<_> = fields.iter().map(|_| Uuid::new_v4()).collect();
    let (mut count, mut bytes, mut active, mut peak) = (0_usize, 0_u64, 0_usize, 0_usize);
    #[cfg(windows)]
    let mut peak_pinned = 0;
    let mut writer_time = None;
    let start = Instant::now();
    let op = std::thread::scope(|scope| {
        let store = &store;
        let task = &task;
        store.submit(
            command(task, unedited(revision), Automatic),
            || Some(live.clone()),
            never_verify,
            |request| {
                active += 1;
                peak = peak.max(active);
                #[cfg(windows)]
                {
                    peak_pinned = peak_pinned.max(pinned_blobs(&paths));
                }
                assert_eq!(request.field, fields[count]);
                assert_eq!(request.bytes, size);
                let mut marker = [0];
                request.reader.read_exact(&mut marker).unwrap();
                assert_eq!(marker[0], count as u8);
                if count == 0 {
                    let (tx, rx) = mpsc::channel();
                    scope.spawn(move || {
                        let _ = tx.send(record(store, task).submission);
                    });
                    let intent = rx
                        .recv_timeout(WATCHDOG)
                        .expect("upload held the connection")
                        .unwrap();
                    assert_eq!(intent.step, upload_step(request.field));
                    let mut other = task.clone();
                    other.remote_task_id.push_str("-other");
                    let write = Instant::now();
                    let (_, other_revision) = publish(&peer, &other, None, PASS);
                    writer_time = Some(write.elapsed());
                    assert_eq!(record(&peer, &other).revision, other_revision);
                }
                let n = 1 + io::copy(&mut *request.reader, &mut io::sink()).unwrap();
                assert_eq!(n, size);
                bytes += n;
                active -= 1;
                let id = ids[count];
                count += 1;
                UploadReply::Confirmed(confirmation(&request, id))
            },
            never_create,
            |request| {
                let values = request.delivery.fields().unwrap();
                assert_eq!(values.len(), fields.len());
                for (key, id) in fields.iter().zip(&ids) {
                    assert_eq!(values[key], FieldValue::Text(id.to_string()));
                }
                SubmissionReply::Accepted
            },
        )
    })
    .unwrap();
    let elapsed = start.elapsed();
    assert_eq!(
        (count, bytes),
        (MAX_LOCAL_ATTACHMENTS, files::MAX_ATTACHMENT_BYTES)
    );
    assert_eq!((active, peak), (0, 1));
    assert_eq!(op.step, SubmissionStep::Conclusion);
    assert_eq!(op.state, SubmissionState::Accepted);
    eprintln!(
        "streamed files={count} bytes={bytes} peak_active_readers={peak} writer={:?} elapsed={elapsed:?} debug_assertions={}",
        writer_time.unwrap(),
        cfg!(debug_assertions)
    );
    #[cfg(windows)]
    {
        eprintln!("peak_pinned_snapshot_files={peak_pinned}");
        assert_eq!(peak_pinned, MAX_LOCAL_ATTACHMENTS);
        assert_eq!(pinned_blobs(&paths), 0);
    }
}
