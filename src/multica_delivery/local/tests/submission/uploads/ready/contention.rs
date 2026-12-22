use super::*;
use crate::process::{ManagedProcessGroup, background_command};

#[test]
fn only_one_store_can_continue_while_an_independent_task_still_progresses() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let (live, ready, ids) = pause_pair(&store, &task, Automatic, "a");
    let mut other = task.clone();
    other.remote_task_id.push_str("-independent");
    let (second, last, other_ids) = pause_pair(&peer, &other, Explicit, "z");
    let (mut uploaded, mut sent) = (None, None);
    let winner = std::thread::scope(|scope| {
        let (store, live, ready) = (&store, &live, &ready);
        store.resume_ready(
            resume(&task, ready),
            || Some(live.clone()),
            |_| {
                // Hold the first call at verification, outside the connection and the writer.
                let (tx, rx) = mpsc::channel();
                scope.spawn(move || {
                    assert_eq!(record(store, &live.task).submission.as_ref(), Some(ready));
                    let error = denied(&peer, resume(&live.task, ready), Some(live));
                    assert!(matches!(error, StoreError::Conflict), "{error:?}");
                    let done = peer
                        .resume_ready(
                            resume(&other, &last),
                            || Some(second.clone()),
                            |_| Ok(evidence(&other, last.revision, &required(&other_ids))),
                            never_upload,
                            never_create,
                            |request| {
                                assert_eq!(
                                    (request.task, request.operation_id),
                                    (&other, last.operation_id)
                                );
                                SubmissionReply::Accepted
                            },
                        )
                        .unwrap();
                    assert_eq!(done, accepted(&last));
                    assert_eq!(record(&peer, &other).submission, Some(done));
                    let _ = tx.send(());
                });
                rx.recv_timeout(WATCHDOG)
                    .expect("verification blocked a competing store");
                Ok(evidence(&task, ready.revision, &required(&ids[..1])))
            },
            |request| {
                assert_eq!(request.field, "z");
                assert_eq!(uploaded.replace(request.operation_id), None);
                consume(request, b"last\0file", ids[1])
            },
            never_create,
            |request| {
                sent = Some(request.operation_id);
                SubmissionReply::Accepted
            },
        )
    })
    .unwrap();
    assert_eq!(
        (uploaded, sent),
        (Some(ready.operation_id), Some(ready.operation_id))
    );
    assert_eq!(winner, accepted(&ready));
    assert_eq!(record(&store, &task).submission, Some(winner));
}

#[test]
fn original_submit_excludes_continuation_until_its_process_dies_at_ready() {
    const CHILD: &str = "GOLD_BAND_READY_CHILD_ROOT";
    const SIGNAL: &str = "holding-ready";
    let id = Uuid::parse_str(ID).unwrap();
    if let Some(root) = std::env::var_os(CHILD) {
        assert!(std::env::args().any(|arg| arg == "--exact"));
        let root = PathBuf::from(root);
        let (task, revision): (DeliveryTask, u64) =
            serde_json::from_slice(&fs::read(root.join("task.json")).unwrap()).unwrap();
        let (paths, _) = setup_in(&root);
        let store = DeliveryStore::open(&paths).unwrap();
        let observer = DeliveryStore::open(&paths).unwrap();
        let source = DirectFixture::new(&task.owner, "prompt-1", 0);
        let live = authority(&task, &source, Some(REPORT_SCHEMA));
        let result = store.submit(
            command(&task, unedited(revision), Automatic),
            || {
                if let Some(op) = record(&observer, &task).submission
                    && op.state == Ready
                {
                    assert_eq!(op.step, upload_step("report"));
                    File::create_new(root.join(SIGNAL)).unwrap();
                    // The parent holds the pipe open until it kills only this isolated test process.
                    io::stdin().read_exact(&mut [0]).unwrap();
                    panic!("child unexpectedly released")
                }
                Some(live.clone())
            },
            never_verify,
            |request| consume(request, b"published", id),
            never_create,
            never_send,
        );
        panic!("child left submit before the interruption: {result:?}");
    }

    let (tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish_report(&store, &task, 0, 0, b"published");
    fs::write(
        tmp.path().join("task.json"),
        serde_json::to_vec(&(&task, revision)).unwrap(),
    )
    .unwrap();
    let mut command = background_command(std::env::current_exe().unwrap());
    command
        .arg("--exact")
        .arg(std::thread::current().name().unwrap())
        .arg("--nocapture")
        .env(CHILD, tmp.path())
        .stdin(std::process::Stdio::piped());
    let ready = std::thread::scope(|scope| {
        // Keep the child guard inside the scope: even on timeout it releases the lock before join.
        let mut child = ManagedProcessGroup::spawn(&mut command).unwrap();
        let _pipe = child.take_stdin().unwrap();
        let deadline = Instant::now() + WATCHDOG;
        while !tmp.path().join(SIGNAL).try_exists().unwrap() {
            assert!(Instant::now() < deadline, "child did not reach Ready");
            assert_eq!(child.wait_timeout(Duration::from_millis(20)).unwrap(), None);
        }
        let ready = record(&store, &task).submission.unwrap();
        assert_eq!(
            (ready.state, ready.mode, ready.revision),
            (Ready, Automatic, revision)
        );
        assert_eq!(ready.step, upload_step("report"));
        assert_eq!(receipts(&store), 1);
        let (tx, rx) = mpsc::channel();
        let (peer, claim, checkpoint) = (&store, &live, ready.clone());
        scope.spawn(move || {
            let _ = tx.send(denied(peer, resume(&claim.task, &checkpoint), Some(claim)));
        });
        let error = rx
            .recv_timeout(WATCHDOG)
            .expect("continuation waited for active submit");
        assert!(matches!(error, StoreError::Conflict), "{error:?}");
        assert_eq!(child.try_wait().unwrap(), None);
        child.force_kill().unwrap();
        ready
    });
    drop(store);
    let reopened = DeliveryStore::open(&paths).unwrap();
    assert_eq!(record(&reopened, &task).submission.as_ref(), Some(&ready));
    let mut sent = None;
    let completed = reopened
        .resume_ready(
            resume(&task, &ready),
            || Some(live.clone()),
            |_| Ok(evidence(&task, revision, &[ResourceRef::Attachment(id)])),
            never_upload,
            never_create,
            |request| {
                assert_eq!(
                    request.delivery.fields().unwrap()["report"],
                    FieldValue::Text(id.to_string())
                );
                sent = Some(request.operation_id);
                SubmissionReply::Accepted
            },
        )
        .unwrap();
    assert_eq!(sent, Some(ready.operation_id));
    assert_eq!(completed, accepted(&ready));
    assert_eq!(receipts(&reopened), 1);
}
