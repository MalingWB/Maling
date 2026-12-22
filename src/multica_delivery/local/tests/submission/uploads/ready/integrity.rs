use super::*;

#[track_caller]
fn assert_corrupt(store: &DeliveryStore, live: &SubmissionAuthority, op: &Submission) {
    let error = denied(store, resume(&live.task, op), Some(live));
    assert!(matches!(error, StoreError::Corrupt), "{error:?}");
    assert_eq!(record(store, &live.task).submission.as_ref(), Some(op));
}

#[test]
fn missing_or_changed_receipts_cannot_be_replaced_by_new_uploads() {
    for fault in [
        "DELETE FROM delivery_uploads WHERE field='a'",
        "DELETE FROM delivery_uploads WHERE field='z'",
        "UPDATE delivery_uploads SET digest=zeroblob(32) WHERE field='a'",
        "UPDATE delivery_uploads SET attachment_id='invalid' WHERE field='a'",
        "UPDATE delivery_uploads SET attachment_id='624af397-0536-482f-912b-7b617ac97bc8' WHERE field='z'",
        "UPDATE delivery_uploads SET revision=revision-1 WHERE field='z'",
        "UPDATE delivery_operations SET ready_proof=zeroblob(32)",
    ] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let (live, ready, _) = pause_pair(&store, &task, Explicit, "z");
        inject_fault(&store, fault);
        drop(store);
        let store = DeliveryStore::open(&paths).unwrap();
        assert_corrupt(&store, &live, &ready);
    }
}

#[test]
fn a_missing_non_file_or_identically_copied_execution_lock_does_not_confer_ownership() {
    let (tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, ready, _) = pause_pair(&store, &task, Automatic, "a");
    let snapshot: String = store
        .connection()
        .unwrap()
        .query_row("SELECT snapshot_id FROM deliveries", [], |row| row.get(0))
        .unwrap();
    let lock = store
        .root
        .join(format!("snapshot-{snapshot}"))
        .join(files::EXECUTION_LOCK);
    // Retain the original object throughout, so copying its bytes cannot reuse its file ID.
    let original = tmp.path().join("original-lock");
    fs::rename(&lock, &original).unwrap();
    assert_corrupt(&store, &live, &ready);
    assert!(!lock.try_exists().unwrap());
    fs::create_dir(&lock).unwrap();
    assert_corrupt(&store, &live, &ready);
    fs::remove_dir(&lock).unwrap();
    fs::copy(&original, &lock).unwrap();
    assert_eq!(fs::read(&lock).unwrap(), fs::read(&original).unwrap());
    assert_corrupt(&store, &live, &ready);
    assert_eq!(receipts(&store), 1);
}

#[test]
fn resume_rechecks_both_confirmed_and_pending_frozen_bytes() {
    for bytes in [b"producer bytes".as_slice(), b"last\0file".as_slice()] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let (live, ready, _) = pause_pair(&store, &task, Automatic, "a");
        let path = blobs(&store)
            .into_iter()
            .find(|p| !p.ends_with(files::EXECUTION_LOCK) && fs::read(p).unwrap() == bytes)
            .unwrap();
        fs::write(path, vec![0; bytes.len()]).unwrap();
        let error = denied(&store, resume(&task, &ready), Some(&live));
        assert!(
            matches!(
                error,
                StoreError::File(FileError::InvalidSnapshot) | StoreError::Corrupt
            ),
            "{error:?}"
        );
        assert_eq!(record(&store, &task).submission, Some(ready));
        assert_eq!(receipts(&store), 1);
    }
}

#[test]
fn a_later_reused_field_cannot_become_pending_if_its_old_receipt_disappears() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (first, revision) = publish_pair(&store, &task, false);
    let z = Uuid::new_v4();
    let rejected = store
        .submit(
            command(&task, unedited(revision), Automatic),
            || Some(first.clone()),
            never_verify,
            |request| match request.field {
                "a" => consume(request, b"producer bytes", Uuid::new_v4()),
                "z" => consume(request, b"last\0file", z),
                _ => unreachable!(),
            },
            never_create,
            |_| SubmissionReply::Rejected,
        )
        .unwrap();
    assert_eq!(
        (rejected.state, rejected.step),
        (Rejected, SubmissionStep::Conclusion)
    );

    // Only a changes. z sorts after the next checkpoint, but was already accounted for at preflight.
    let retry = DirectFixture::new(&task.owner, "prompt-1", 1);
    let turn = store
        .begin(
            &task,
            Some(PAIR_SCHEMA),
            retry.source.clone(),
            unedited(revision),
        )
        .unwrap();
    fs::write(turn.path().join("files/new.bin"), b"new").unwrap();
    fs::write(turn.path().join("files/last.bin"), b"last\0file").unwrap();
    write_result(
        &turn,
        br#"{"conclusion":"pass","fields":{"a":{"file":"new.bin"},"z":{"file":"last.bin"}}}"#,
    );
    let latest = store.promote(turn, &retry.finish()).unwrap();
    let live = authority(&task, &retry, Some(PAIR_SCHEMA));
    let valid = Cell::new(true);
    let a = Uuid::new_v4();
    let ready = store
        .submit(
            command(&task, unedited(latest), Explicit),
            || valid.get().then(|| live.clone()),
            |request| {
                let refs = [ResourceRef::Attachment(z)];
                assert_eq!(request.references, &BTreeSet::from(refs));
                Ok(evidence(&task, latest, &refs))
            },
            |request| {
                assert_eq!(request.field, "a");
                let reply = consume(request, b"new", a);
                valid.set(false);
                reply
            },
            never_create,
            never_send,
        )
        .unwrap();
    assert_eq!((ready.state, &ready.step), (Ready, &upload_step("a")));
    let peer = DeliveryStore::open(&paths).unwrap();
    let mut verified = false;
    let stale = store.resume_ready(
        resume(&task, &ready),
        || Some(live.clone()),
        |request| {
            let refs = [a, z].map(ResourceRef::Attachment);
            assert_eq!(request.references, &BTreeSet::from(refs));
            // Lose z after preflight. Neither admission under the writer nor a fresh
            // continuation after reopening may infer that z was never uploaded.
            inject_fault(&peer, "DELETE FROM delivery_uploads WHERE field='z'");
            verified = true;
            Ok(evidence(&task, latest, &refs))
        },
        never_upload,
        never_create,
        never_send,
    );
    assert!(verified);
    assert!(matches!(stale, Err(StoreError::Corrupt)), "{stale:?}");
    drop((peer, store));
    assert_corrupt(&DeliveryStore::open(&paths).unwrap(), &live, &ready);
}
