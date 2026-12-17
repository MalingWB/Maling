use super::*;
use crate::state::tests::with_isolated_home;
use gold_band::acp::ownership::AttemptLease;
use gold_band::acp::prompt_queue::{QueuedPromptState, read_prompt_queue_snapshot};
use std::sync::mpsc;
use std::thread;
use tokio::sync::oneshot;

impl std::fmt::Debug for PendingQueueClaim {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("PendingQueueClaim")
            .field(&self.item().id)
            .finish()
    }
}

#[test]
fn resuming_auto_dispatch_retries_an_interrupted_unaccepted_turn_once() {
    use gold_band::acp::events::{self, AcpPromptSubmission};
    use gold_band::acp::prompt_queue::reconcile_idle_queue_under_lease;
    with_isolated_home(|paths| {
        let dir = paths.repo_root.join("resume-interrupted");
        let item = enqueue_prompt(&dir, "first".to_owned(), vec![]).unwrap();
        let next = enqueue_prompt(&dir, "next".to_owned(), vec![]).unwrap();
        let snapshot = acp_lifecycle_path(&dir);
        let mut submission = AcpPromptSubmission {
            turn_id: item.prompt_id.clone(),
            operation_id: "interrupted".into(),
            adapter_id: "fixture".into(),
            adapter_display_name: "test".into(),
            cwd: dir.to_string(),
            input: item.to_conversation_prompt_input(),
            attachment_paths: vec![],
            admitted_at: current_timestamp(),
        };
        let header = events::begin_session_turn(&snapshot, &submission).unwrap();
        let owner = events::AcpLifecycleOwner {
            turn_id: item.prompt_id.clone(),
            operation_id: submission.operation_id.clone(),
            revision: header.header().revision,
        };
        events::release_session_execution(&snapshot, &owner);
        let mut interrupted = read_prompt_queue_snapshot(&dir).unwrap();
        interrupted.items[0].state = QueuedPromptState::Dispatching;
        interrupted.revision += 1;
        gold_band::storage::write_json(
            &gold_band::acp::prompt_queue::queue_path(&dir),
            &interrupted,
        )
        .unwrap();
        {
            let lease = AttemptLease::try_maintenance(&dir).unwrap();
            events::reconcile_orphaned_session_turn_under_lease(&lease, &snapshot, &owner)
                .unwrap()
                .unwrap();
            let paused = read_prompt_queue_snapshot(&dir).unwrap();
            assert!(reconcile_idle_queue_under_lease(&lease, paused.revision).unwrap());
        }
        let paused = read_prompt_queue_snapshot(&dir).unwrap();
        assert!(paused.auto_dispatch_suspended);
        assert!(!idle_prompt_queue_kick_is_due(
            &paused,
            false,
            Some(RunStatus::Completed)
        ));
        resume_auto_dispatch(&dir).unwrap();
        let resumed = read_prompt_queue_snapshot(&dir).unwrap();
        assert!(idle_prompt_queue_kick_is_due(
            &resumed,
            false,
            Some(RunStatus::Completed)
        ));
        tauri::async_runtime::block_on(async {
            let dispatch = reserve_auto_dispatch(dir.clone(), resumed.revision)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(dispatch.item().id, item.id);
            submission.turn_id = dispatch.item().prompt_id.clone();
            submission.operation_id = "retry".into();
            let admitted = events::begin_session_turn(&snapshot, &submission).unwrap();
            assert!(
                admitted.started(),
                "resume returned the previous terminal admission"
            );
            assert_ne!(submission.turn_id, item.prompt_id);
            assert!(
                !events::begin_session_turn(&snapshot, &submission)
                    .unwrap()
                    .started()
            );
            events::release_session_execution(
                &snapshot,
                &events::AcpLifecycleOwner {
                    turn_id: submission.turn_id.clone(),
                    operation_id: submission.operation_id.clone(),
                    revision: admitted.header().revision,
                },
            );
            assert!(complete_accepted_prompt(&dir, &submission.turn_id).unwrap());
            dispatch.release().await;
            assert_eq!(read_prompt_queue_snapshot(&dir).unwrap().items, [next]);
        });
    });
}

#[test]
fn late_edit_release_cannot_revoke_the_next_handoff() {
    with_isolated_home(|paths| {
        let dir = paths.repo_root.join("edit-handoff");
        let item = enqueue_prompt(&dir, "editing".to_owned(), vec![]).unwrap();
        let (_, first) = read_queued_prompt(&dir, &item.id).unwrap();
        release_queued_prompt_edit(&dir, &item.id, first.revision).unwrap();
        let (_, second) = read_queued_prompt(&dir, &item.id).unwrap();
        assert_ne!(first.revision, second.revision);
        release_queued_prompt_edit(&dir, &item.id, first.revision).unwrap();
        assert_eq!(
            delete_queued_prompt(
                &dir,
                &item.id,
                QueuedPromptDeleteIntent::ConfirmEdit(first.revision)
            ),
            Err(PromptQueueError::RevisionConflict),
        );
        assert_eq!(read_prompt_queue_snapshot(&dir).unwrap(), second);
        assert!(AttemptLease::try_maintenance(&dir).is_err());
        let other = enqueue_prompt(&dir, "unrelated".to_owned(), vec![]).unwrap();
        let intent =
            serde_json::from_value(serde_json::json!({"confirmEdit": second.revision})).unwrap();
        let result = delete_queued_prompt(&dir, &item.id, intent).unwrap();
        assert_eq!(result.items, [other]);
        drop(AttemptLease::try_maintenance(&dir).unwrap());
    });
}

#[test]
fn cancelled_wait_during_claim_releases_the_undelivered_result() {
    use std::task::{Context, Waker};
    with_isolated_home(|paths| {
        let dir = paths.repo_root.join("cancel-in-flight");
        let queued = enqueue_prompt(&dir, "undelivered".to_owned(), vec![]).unwrap();
        let target = dir.clone();
        let release = dir.clone();
        let id = queued.id.clone();
        let (entered, blocked) = mpsc::channel();
        let (resume, gate) = mpsc::channel();
        let (released, done) = mpsc::channel();
        let mut future = Box::pin(reserve_immediate_dispatch(
            false,
            move || {
                let item = claim_queued_prompt(&target, &id)?;
                entered.send(()).unwrap();
                gate.recv_timeout(Duration::from_secs(5)).unwrap();
                Ok(item)
            },
            || async { unreachable!() },
            move |item| {
                settle_dispatching_prompt(&release, &item.prompt_id).unwrap();
                released.send(()).unwrap();
            },
        ));
        assert!(
            future
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending()
        );
        blocked.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(AttemptLease::try_maintenance(&dir).is_err());
        drop(future);
        resume.send(()).unwrap();
        done.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(read_prompt_queue_snapshot(&dir).unwrap().items, [queued]);
        drop(AttemptLease::try_maintenance(&dir).unwrap());
    });
}

#[test]
fn cancelling_execution_wait_keeps_dispatch_owned_until_the_provider_returns() {
    use gold_band::acp::events::{self, AcpPromptSubmission};
    use std::task::{Context, Waker};
    with_isolated_home(|paths| {
        let dir = paths.repo_root.join("cancel-during-execution");
        let queued = enqueue_prompt(&dir, "provider".to_owned(), vec![]).unwrap();
        let claimed = claim_queued_prompt(&dir, &queued.id).unwrap();
        let snapshot = acp_lifecycle_path(&dir);
        let submission = AcpPromptSubmission {
            turn_id: claimed.prompt_id.clone(),
            operation_id: "queue-submit".into(),
            adapter_id: "fixture".into(),
            adapter_display_name: "test".into(),
            cwd: dir.to_string(),
            input: claimed.to_conversation_prompt_input(),
            attachment_paths: vec![],
            admitted_at: current_timestamp(),
        };
        let admission = events::begin_session_turn(&snapshot, &submission).unwrap();
        assert!(admission.started());
        let AcpTurnExecutionClaim::Claimed(owner) = events::claim_session_turn_for_execution(
            &snapshot,
            &submission.turn_id,
            admission.header().revision,
            &submission.operation_id,
        )
        .unwrap() else {
            panic!("queued submission did not transfer to its executor");
        };
        assert_eq!(owner.turn_id, queued.prompt_id);
        let release = dir.clone();
        let (released, done) = mpsc::channel();
        let mut claim = PendingQueueClaim::new(claimed, move |item| {
            settle_dispatching_prompt(&release, &item.prompt_id).unwrap();
            released.send(()).unwrap();
        });
        let (started, ready) = mpsc::channel();
        let (resume, waiting) = mpsc::channel();
        let preflight = move || {
            started.send(()).unwrap();
            waiting.recv_timeout(Duration::from_secs(5)).unwrap();
            // The worker fails before entering the ACP client. Its async waiter
            // can no longer settle the failure or release the execution owner.
            Err::<(), _>(CommandErrorVm::new("test.preflight", serde_json::json!({})))
        };
        let mut pending = Box::pin(run_prompt_execution(
            Some(&mut claim),
            snapshot.clone(),
            owner,
            preflight,
        ));
        assert!(
            pending
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending()
        );
        ready.recv_timeout(Duration::from_secs(5)).unwrap();
        drop(pending);
        assert!(claim.0.is_none(), "the provider still owns the dispatch");
        drop(claim);
        assert!(AttemptLease::try_maintenance(&dir).is_err());
        assert_eq!(
            read_prompt_queue_snapshot(&dir).unwrap().items[0].state,
            QueuedPromptState::Dispatching
        );
        resume.send(()).unwrap();
        done.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(read_prompt_queue_snapshot(&dir).unwrap().items, [queued]);
        drop(AttemptLease::try_maintenance(&dir).expect("cancelled execution pinned its writer"));
        events::reconcile_orphaned_session_turn(&snapshot).unwrap();
        assert_eq!(
            events::read_lifecycle_header_snapshot(&snapshot)
                .unwrap()
                .unwrap()
                .live_turn_activity,
            events::AcpLiveTurnActivity::Idle
        );
    });
}

#[test]
fn late_queue_cleanup_does_not_consume_a_new_claim_for_the_same_prompt() {
    with_isolated_home(|paths| {
        let dir = paths.repo_root.join("reclaimed");
        let item = enqueue_prompt(&dir, "retry".to_string(), vec![]).unwrap();
        let revision = read_prompt_queue_snapshot(&dir).unwrap().revision;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let old = runtime
            .block_on(reserve_auto_dispatch(dir.clone(), revision))
            .unwrap()
            .unwrap();
        assert!(settle_dispatching_prompt(&dir, &item.prompt_id).unwrap());
        let new = claim_queued_prompt(&dir, &item.id).unwrap();
        assert_eq!(new.prompt_id, item.prompt_id);
        runtime.block_on(old.release());
        assert_eq!(
            read_prompt_queue_snapshot(&dir).unwrap().items,
            vec![(*new).clone()]
        );
        assert!(AttemptLease::try_maintenance(&dir).is_err());
        assert!(settle_dispatching_prompt(&dir, &item.prompt_id).unwrap());
        drop(AttemptLease::try_maintenance(&dir).unwrap());
    });
}

#[test]
fn auto_claim_and_terminal_reclaim_keep_revision_identity_and_release_ownership() {
    with_isolated_home(|paths| {
        let dir = paths.repo_root.join("auto");
        let queued = enqueue_prompt(&dir, "auto".to_owned(), vec![]).unwrap();
        let revision = read_prompt_queue_snapshot(&dir).unwrap().revision;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        runtime.block_on(async {
            assert!(
                reserve_auto_dispatch(dir.clone(), revision + 1)
                    .await
                    .unwrap()
                    .is_none()
            );
            assert_eq!(
                read_prompt_queue_snapshot(&dir).unwrap().items,
                [queued.clone()]
            );
            let claim = reserve_auto_dispatch(dir.clone(), revision)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(claim.item().prompt_id, queued.prompt_id);
            assert!(AttemptLease::try_maintenance(&dir).is_err());
            let replacement = reclaim_terminal_dispatch(dir.clone(), claim)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(replacement.item().id, queued.id);
            assert_ne!(replacement.item().prompt_id, queued.prompt_id);
            assert!(AttemptLease::try_maintenance(&dir).is_err());
            replacement.release().await;
        });
        let snapshot = read_prompt_queue_snapshot(&dir).unwrap();
        assert_eq!(snapshot.items.len(), 1);
        assert_eq!(snapshot.items[0].id, queued.id);
        assert_eq!(snapshot.items[0].state, QueuedPromptState::Queued);
        drop(AttemptLease::try_maintenance(&dir).unwrap());
    });
}

#[test]
fn immediate_claim_leaves_the_async_worker_free_to_advance_other_tasks() {
    with_isolated_home(|paths| {
        let dir = paths.repo_root.join("manual");
        let queued = enqueue_prompt(&dir, "manual".to_owned(), vec![]).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let worker = thread::current().id();
        let (entered, observing) = oneshot::channel();
        let (resume, gate) = mpsc::channel();
        let target = dir.clone();
        let release = dir.clone();
        let (claim, on_worker) = runtime.block_on(async move {
            tokio::join!(
                biased;
                reserve_immediate_dispatch(
                    false,
                    move || {
                        let on_worker = thread::current().id() == worker;
                        entered.send(on_worker).unwrap();
                        // An inline call cannot yield to the other future. Record
                        // this directly instead of relying on a timer to fail.
                        if !on_worker {
                            gate.recv_timeout(Duration::from_secs(5)).unwrap();
                        }
                        claim_queued_prompt(&target, &queued.id)
                    },
                    || async { panic!("idle dispatch cannot stop an active turn") },
                    move |item| {
                        release_queued_prompt(&release, &item.id).unwrap();
                    },
                ),
                async move {
                    let on_worker = observing.await.unwrap();
                    if !on_worker {
                        resume.send(()).unwrap();
                    }
                    on_worker
                }
            )
        });
        let claim = claim.unwrap();
        assert_eq!(claim.item().state, QueuedPromptState::Dispatching);
        release_queued_prompt(&dir, &claim.item().id).unwrap();
        claim.handed_off();
        assert!(!on_worker, "queue claim ran inline on the async worker");
    });
}

#[test]
fn cancelled_immediate_dispatch_releases_the_claim_while_stopping() {
    with_isolated_home(|paths| {
        let dir = paths.repo_root.join("cancel-before-admission");
        let queued = enqueue_prompt(&dir, "cancel".to_owned(), vec![]).unwrap();
        let id = queued.id.clone();
        let target = dir.clone();
        let release = dir.clone();
        let (released, done) = mpsc::channel();
        let (stopping, started) = oneshot::channel();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        runtime.block_on(async move {
            let pending = reserve_immediate_dispatch(
                true,
                move || claim_queued_prompt(&target, &id),
                move || async move {
                    stopping.send(()).unwrap();
                    std::future::pending().await
                },
                move |item| {
                    release_queued_prompt(&release, &item.id).unwrap();
                    released.send(()).unwrap();
                },
            );
            tokio::select! {
                result = pending => panic!("stop unexpectedly completed: {result:?}"),
                started = started => started.unwrap()
            }
        });
        let result = done.recv_timeout(Duration::from_secs(5));
        let snapshot = read_prompt_queue_snapshot(&dir).unwrap();
        assert_eq!(snapshot.items.len(), 1);
        assert_eq!(snapshot.items[0].id, queued.id);
        assert_eq!(snapshot.items[0].state, QueuedPromptState::Queued);
        result.unwrap();
        drop(AttemptLease::try_maintenance(&dir).unwrap());
    });
}

// Keep the same repaired journal in both runs. Admission only inspects the
// missing checkpoint and must not publish a rebuilt index.
#[allow(dead_code)]
#[path = "../../../tests/fixtures/acp_incident.rs"]
mod incident;

fn repaired_history(dir: &camino::Utf8Path, bytes: u64) {
    use gold_band::acp::timeline::maintenance::{self, LogKind, LogTarget};
    use std::sync::atomic::AtomicBool;
    gold_band::acp::branches::initialize_standalone_agent_timeline_storage(dir).unwrap();
    let path = dir.join("acp.timeline.jsonl");
    incident::write_timeline_sample_with(&path, bytes, 4096, incident::sample_patch);
    let lease = AttemptLease::try_maintenance(dir).unwrap();
    let target = LogTarget {
        lease: &lease,
        scope_digest: &"e".repeat(64),
        branch_id: "root",
        kind: LogKind::Timeline,
    };
    let evidence =
        |cancel: &AtomicBool| gold_band::acp::evidence::collect(&lease, LogKind::Timeline, cancel);
    let inspection = maintenance::inspect(&target, evidence, &AtomicBool::new(false)).unwrap();
    assert!(!inspection.history_only);
    let repaired = maintenance::repair(&target, &inspection.token.unwrap(), evidence).unwrap();
    assert!(!repaired.history_only);
    assert_eq!(std::fs::metadata(path).unwrap().len(), bytes - 4096);
}

#[test]
#[ignore = "release timing of a repaired journal with and without its index"]
fn measure_queue_claim_history_replay() {
    use std::time::Instant;
    with_isolated_home(|paths| {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        for mib in [8, 64] {
            let dir = paths.repo_root.join(format!("repaired-{mib}"));
            std::fs::create_dir_all(&dir).unwrap();
            repaired_history(&dir, mib * 1024 * 1024);
            let index = dir.join("acp.timeline.index.json");
            let queued = enqueue_prompt(&dir, "queued".to_string(), vec![]).unwrap();
            for indexed in [true, false] {
                if !indexed {
                    std::fs::remove_file(&index).unwrap();
                }
                // Alternate which path runs first. Both claim the same queue
                // item and use the same runtime, files and optimized binary.
                for (sample, direct) in (1..=5).flat_map(|n| [(n, n % 2 == 1), (n, n % 2 != 1)]) {
                    let target = dir.clone();
                    let release = dir.clone();
                    let id = queued.id.clone();
                    let (claim, other_us, total_us) = runtime.block_on(async move {
                        let start = Instant::now();
                        let (claim, other_us) = tokio::join!(
                            biased;
                            async move {
                                if direct {
                                    return claim_queued_prompt(&target, &id)
                                        .map(|item| item.id.clone())
                                        .map_err(prompt_queue_command_error);
                                }
                                reserve_immediate_dispatch(
                                    false,
                                    move || claim_queued_prompt(&target, &id),
                                    || async { unreachable!() },
                                    move |item| {
                                        release_queued_prompt(&release, &item.id).unwrap();
                                    }
                                ).await.map(|claim| {
                                    let id = claim.item().id.clone();
                                    claim.handed_off();
                                    id
                                })
                            },
                            async { start.elapsed().as_micros() }
                        );
                        (claim, other_us, start.elapsed().as_micros())
                    });
                    assert_eq!(queued.id, claim.unwrap());
                    assert_eq!(index.is_file(), indexed);
                    eprintln!(
                        "claim_mib={mib} indexed={indexed} direct={direct} sample={sample} other_us={other_us} total_us={total_us}"
                    );
                    release_queued_prompt(&dir, &queued.id).unwrap();
                }
            }
        }
    });
}
