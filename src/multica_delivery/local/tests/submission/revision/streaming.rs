use super::*;
use rusqlite::hooks::Action;
use std::io::{self, Write};
use std::time::Instant;

const SCHEMA: &[u8] = br#"[{"key":"report","type":"file","required":true},
    {"key":"empty","type":"file","required":true}]"#;

// A sparse payload plus an empty material at the aggregate limit. Both producer
// directories and the material offer are gone by the time editing starts.
fn publish_limit(store: &DeliveryStore, task: &DeliveryTask) -> (SubmissionAuthority, Submission) {
    let producer = material_turn(store, task, &["empty.txt"]);
    fs::write(producer.output.path().join("files/empty.txt"), []).unwrap();
    let set = Arc::new(store.freeze_materials(producer).unwrap());
    let body = json!({"conclusion":"fail", "reason":"incomplete", "fields":{
        "report":{"file":"report.bin"}, "empty":{"material_id":set.files.attachments[0].field}
    }});
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let turn = store
        .begin(task, Some(SCHEMA), f.source.clone(), unedited(0))
        .unwrap()
        .with_materials(set)
        .unwrap();
    let mut file = File::create(turn.path().join("files/report.bin")).unwrap();
    file.write_all(b"R").unwrap();
    file.set_len(files::MAX_ATTACHMENT_BYTES).unwrap();
    drop(file);
    write_result(&turn, body.to_string().as_bytes());
    let revision = store.promote(turn, &f.finish()).unwrap();
    let live = authority(task, &f, Some(SCHEMA));
    let mut uploads = Vec::new();
    let op = store
        .submit(
            command(task, unedited(revision), Explicit),
            || Some(live.clone()),
            never_verify,
            |request| {
                let count = io::copy(&mut *request.reader, &mut io::sink()).unwrap();
                assert_eq!(count, request.bytes);
                uploads.push((request.name.to_owned(), count));
                UploadReply::Confirmed(UploadConfirmation {
                    task: task.clone(),
                    revision,
                    operation_id: request.operation_id,
                    field: request.field.into(),
                    attachment_id: Uuid::new_v4(),
                })
            },
            never_create,
            |_| SubmissionReply::Rejected,
        )
        .unwrap();
    assert_eq!(
        uploads,
        [
            ("empty.txt".to_owned(), 0),
            ("report.bin".to_owned(), files::MAX_ATTACHMENT_BYTES)
        ]
    );
    assert_eq!((op.state, &op.step), (Rejected, &Conclusion));
    (live, op)
}

#[test]
fn revision_at_the_aggregate_limit_allows_an_independent_writer_before_cutover() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let (live, op) = publish_limit(&store, &task);
    let view = store
        .review_revision(edit(&task, &op), || Some(live.clone()))
        .unwrap();
    assert_eq!(view.attachments.len(), 2);
    let bytes: u64 = view.attachments.iter().map(|entry| entry.bytes).sum();
    assert_eq!(bytes, files::MAX_ATTACHMENT_BYTES);
    let old = snapshot(&store, &task);
    assert!(old.join(files::EXECUTION_LOCK).is_file());
    let mut other = task.clone();
    other.remote_task_id.push_str("-independent");
    let (other_live, rev) = publish(&peer, &other, None, PAIR);
    let claim = || Some(other_live.clone());
    let approval = peer.review_defects(&other, rev, claim).unwrap().ticket;

    // Signal the first reservation, without waiting inside its transaction. Gate the
    // *next* BEGIN so even a fast copy cannot publish before the peer is checked.
    let (reserved, start) = mpsc::sync_channel(1);
    let armed = Arc::new(AtomicBool::new(false));
    let (cutover, release) = atomic::gate_next_begin(&store, Arc::clone(&armed));
    store
        .connection()
        .unwrap()
        .update_hook(Some(move |action, _: &str, table: &str, _: i64| {
            if action == Action::SQLITE_INSERT
                && table == "delivery_resources"
                && !armed.swap(true, Ordering::SeqCst)
            {
                let _ = reserved.try_send(());
            }
        }));
    let (next, elapsed, writer, before_gate, candidate) = std::thread::scope(|scope| {
        let save = scope.spawn(|| {
            let time = Instant::now();
            let next = store
                .save_revision(&view.ticket, correction("corrected"), || Some(live.clone()))
                .unwrap();
            (next, time.elapsed())
        });
        start
            .recv_timeout(WATCHDOG)
            .expect("no candidate reservation");
        let time = Instant::now();
        let confirmed = peer.confirm_defects(&approval, claim).unwrap();
        let writer = time.elapsed();
        let before_gate = match cutover.try_recv() {
            Err(mpsc::TryRecvError::Empty) => {
                cutover
                    .recv_timeout(Duration::from_secs(60))
                    .expect("copy did not reach publication");
                true
            }
            Ok(()) => false,
            Err(error) => panic!("gate disconnected: {error}"),
        };
        assert_eq!(
            peer.review_defects(&other, rev, claim).unwrap().ticket,
            confirmed
        );
        assert_eq!(record(&peer, &task).submission.as_ref(), Some(&op));
        // The old quota is still charged and the full independent copy already
        // exists before the next writer, not inside the publication transaction.
        let (id, reserved_bytes, used): (String, u64, u64) = peer.connection().unwrap().query_row(
            "SELECT id, bytes, used FROM delivery_resources, quota WHERE kind='snapshot' AND task_key=?1",
            [store::key(&task.owner, &task.remote_task_id).unwrap()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        ).unwrap();
        assert_eq!((reserved_bytes, used), (bytes, bytes));
        let candidate = peer.root.join(files::managed_name(&id, false).unwrap());
        assert_ne!(old, candidate);
        assert!(!candidate.join(files::EXECUTION_LOCK).try_exists().unwrap());
        let mut sizes = fs::read_dir(&candidate)
            .unwrap()
            .map(|entry| entry.unwrap().metadata().unwrap().len())
            .collect::<Vec<_>>();
        sizes.sort_unstable();
        assert_eq!(sizes, [0, bytes]);
        release.send(()).unwrap();
        let (next, elapsed) = save.join().unwrap();
        (next, elapsed, writer, before_gate, candidate)
    });
    assert_eq!(next, op.revision + 1);
    assert_eq!(snapshot(&store, &task), candidate);
    assert_eq!(record(&store, &task).submission, None);
    let mut report = store
        .open_attachment(&task.owner, &task.remote_task_id, next, "report")
        .unwrap();
    let mut marker = [0];
    report.read_exact(&mut marker).unwrap();
    assert_eq!(&marker, b"R");
    assert_eq!(report.metadata().unwrap().len(), bytes);
    let empty = store
        .open_attachment(&task.owner, &task.remote_task_id, next, "empty")
        .unwrap();
    assert_eq!(empty.metadata().unwrap().len(), 0);
    eprintln!(
        "revision: files=2 bytes={bytes} save={elapsed:?} independent_writer={writer:?} committed_before_gate={before_gate} debug_assertions={}",
        cfg!(debug_assertions)
    );
}
