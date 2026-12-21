use std::path::Path;

use rusqlite::{Connection, StatementStatus};

use super::*;
use crate::multica_delivery::local::{SubmissionMode, SubmissionStep, tests::setup};

fn sample(root: &Path, field: String, data: &[u8]) -> PreparedUpload {
    let path = root.join(&field);
    std::fs::write(&path, data).unwrap();
    let file = File::open(path).unwrap();
    PreparedUpload {
        attachment: files::Attachment {
            field,
            name: "report.bin".into(),
            bytes: data.len() as u64,
            digest: *blake3::hash(data).as_bytes(),
        },
        stamp: files::Stamp::get(&file).unwrap(),
        file,
    }
}

fn check_lookup(db: &Connection, key: &[u8], uploads: &[PreparedUpload]) -> i32 {
    let entries = || uploads.iter().map(|upload| &upload.attachment);
    let sql = match_sql(uploads.len());
    let mut explain = db.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
    let plan = match_rows(&mut explain, key, entries())
        .unwrap()
        .mapped(|row| row.get::<_, String>(3))
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    // Only the bounded VALUES source may be scanned, never T's history.
    assert!(
        plan.iter()
            .any(|step| step.starts_with("SEARCH u USING PRIMARY KEY")
                && step.contains("task_key=? AND field=? AND name=? AND bytes=? AND digest=?"))
            && !plan.iter().any(|step| step.starts_with("SCAN u")),
        "{plan:?}"
    );
    let mut stmt = db.prepare(&sql).unwrap();
    assert!(stmt.readonly());
    let mut rows = match_rows(&mut stmt, key, entries()).unwrap();
    let mut found = 0;
    while let Some(row) = rows.next().unwrap() {
        assert_eq!(row.get::<_, u64>(2).unwrap(), 1);
        found += 1;
    }
    drop(rows);
    assert_eq!(found, uploads.len());
    assert_eq!(stmt.get_status(StatementStatus::Run), 1);
    assert_eq!(stmt.get_status(StatementStatus::Sort), 0);
    assert_eq!(stmt.get_status(StatementStatus::FullscanStep), 0);
    let steps = stmt.get_status(StatementStatus::VmStep);
    eprintln!("{plan:?} matched={found} vm_steps={steps}");
    steps
}

#[test]
fn single_and_full_batches_use_complete_primary_keys_independent_of_history() {
    let root = tempfile::tempdir().unwrap();
    let mut db = Connection::open_in_memory().unwrap();
    let tx = db.transaction().unwrap();
    create_table(&tx).unwrap();
    let key = b"task".as_slice();
    let uploads: Vec<_> = (0..MAX_LOCAL_ATTACHMENTS)
        .map(|n| sample(root.path(), format!("field-{n}"), &[0; 4]))
        .collect();
    for upload in &uploads {
        upload.confirm(&tx, key, 1, Uuid::new_v4()).unwrap();
        upload.confirm(&tx, b"other", 2, Uuid::new_v4()).unwrap();
    }
    let single = check_lookup(&tx, key, &uploads[..1]);
    let full = check_lookup(&tx, key, &uploads);
    // Match the first four key components, varying only the digest.
    let mut history = sample(root.path(), "past".into(), &[0; 4]);
    history.attachment.field = uploads[0].field().to_owned();
    for n in 1..=5_000_u32 {
        history.attachment.digest = *blake3::hash(&n.to_le_bytes()).as_bytes();
        history
            .confirm(&tx, key, 1 + u64::from(n), Uuid::new_v4())
            .unwrap();
    }
    assert_eq!(check_lookup(&tx, key, &uploads[..1]), single);
    assert_eq!(check_lookup(&tx, key, &uploads), full);
}

#[test]
fn manifest_lookups_need_no_payload_and_preserve_the_original_receipt() {
    let mut db = Connection::open_in_memory().unwrap();
    let tx = db.transaction().unwrap();
    let key = b"task".as_slice();
    // Even without the table, an empty review needs no query.
    assert!(matched_receipts(&tx, key, 3, &[]).unwrap().is_empty());
    create_table(&tx).unwrap();
    let root = tempfile::tempdir().unwrap();
    let mut batch = Batch {
        files: vec![
            sample(root.path(), "a".into(), b""),
            sample(root.path(), "b".into(), b""),
        ],
        snapshot: Some(Snapshot {
            id: Uuid::new_v4().to_string(),
            binding: blake3::hash(b"manifest"),
        }),
        ..Batch::default()
    };
    let id = Uuid::new_v4();
    batch.files[0].confirm(&tx, key, 2, id).unwrap();
    batch.files[1]
        .confirm(&tx, b"other", 1, Uuid::new_v4())
        .unwrap();
    batch.confirmed = receipts(&tx, key, 3, batch.attachments()).unwrap();
    let entries: Vec<_> = batch.attachments().cloned().collect();
    assert_eq!(entries.len(), 2);
    batch.recheck(&tx, key, 3).unwrap();
    assert_eq!(batch.first_pending().unwrap().field(), "b");
    assert_eq!(batch.take_pending().len(), 1);
    root.close().unwrap();

    let matched = matched_receipts(&tx, key, 3, &entries).unwrap();
    assert!(matched == batch.confirmed);
    assert_eq!(matched.len(), 1);
    assert_eq!((matched["a"].id, matched["a"].revision), (id, 2));
    assert!(matches!(
        matched_receipts(&tx, key, 1, &entries),
        Err(StoreError::Corrupt)
    ));
    assert!(matches!(
        matched_receipts(
            &tx,
            key,
            3,
            &vec![entries[0].clone(); MAX_LOCAL_ATTACHMENTS + 1]
        ),
        Err(StoreError::Corrupt)
    ));
    tx.execute(
        "UPDATE delivery_uploads SET attachment_id=?1 WHERE task_key=?2",
        params![Uuid::nil().to_string(), key],
    )
    .unwrap();
    assert!(matches!(
        matched_receipts(&tx, key, 3, &entries),
        Err(StoreError::Corrupt)
    ));
}

#[test]
fn a_matching_reply_cannot_certify_different_stream_bytes_or_a_different_step() {
    let (root, _, task) = setup();
    let mut file = sample(root.path(), "report".into(), b"sent");
    let mut op = Submission {
        operation_id: Uuid::new_v4(),
        revision: 2,
        mode: SubmissionMode::Explicit,
        step: SubmissionStep::Conclusion,
        state: SubmissionState::Intent,
    };
    assert!(matches!(
        file.send(&task, &op, |_| panic!("not an upload intent")),
        UploadOutcome::Unknown
    ));
    op.step = SubmissionStep::Upload {
        field: file.field().into(),
    };
    let confirm = |request: UploadRequest<'_>| {
        assert_eq!(
            io::copy(request.reader, &mut io::sink()).unwrap(),
            request.bytes
        );
        UploadReply::Confirmed(UploadConfirmation {
            task: request.task.clone(),
            revision: request.revision,
            operation_id: request.operation_id,
            field: request.field.into(),
            attachment_id: Uuid::new_v4(),
        })
    };
    // Keep the pinned handle and length identical; only a streaming hash can catch this.
    file.attachment.digest = *blake3::hash(b"else").as_bytes();
    assert!(matches!(
        file.send(&task, &op, confirm),
        UploadOutcome::Unknown
    ));
    let mut empty = sample(root.path(), "empty".into(), b"");
    op.step = SubmissionStep::Upload {
        field: empty.field().into(),
    };
    assert!(matches!(
        empty.send(&task, &op, confirm),
        UploadOutcome::Confirmed(_)
    ));
}
