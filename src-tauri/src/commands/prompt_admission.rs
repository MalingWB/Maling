use super::{CommandResult, spawn_blocking_command};
use camino::Utf8PathBuf;
use gold_band::acp::events::{AcpLifecycleOwner, AcpTurnAdmission, release_session_admission};

// A blocking task can finish after its caller has gone away. Transfer the
// admission together with its result, so even an unpolled join result releases
// exactly the unclaimed generation owned by this invocation.
struct PendingAdmission<L> {
    snapshot: Utf8PathBuf,
    result: Option<(AcpTurnAdmission, L)>,
}

impl<L> Drop for PendingAdmission<L> {
    fn drop(&mut self) {
        let Some((AcpTurnAdmission::Started(header), _)) = &self.result else {
            return;
        };
        if let (Some(turn_id), Some(operation_id)) = (&header.turn_id, &header.operation_id) {
            let owner = AcpLifecycleOwner {
                turn_id: turn_id.clone(),
                operation_id: operation_id.clone(),
                revision: header.revision,
            };
            release_session_admission(&self.snapshot, &owner);
        }
    }
}

pub(super) async fn dispatch<L: Send + 'static>(
    snapshot: Utf8PathBuf,
    admit: impl FnOnce() -> CommandResult<(AcpTurnAdmission, L)> + Send + 'static,
) -> CommandResult<(AcpTurnAdmission, L)> {
    let mut pending = spawn_blocking_command(move || {
        Ok(PendingAdmission {
            snapshot,
            result: Some(admit()?),
        })
    })
    .await?;
    Ok(pending.result.take().expect("undelivered admission"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gold_band::acp::events::{self, AcpPromptSubmission, AcpTurnExecutionClaim};
    use gold_band::acp::ownership::AttemptLease;
    use std::sync::mpsc;
    use std::task::{Context, Waker};
    use std::time::Duration;

    fn submission() -> AcpPromptSubmission {
        AcpPromptSubmission {
            turn_id: "test".into(),
            operation_id: "submit".into(),
            adapter_id: "fixture".into(),
            adapter_display_name: "test".into(),
            cwd: ".".into(),
            input: "test".to_owned().into(),
            attachment_paths: vec![],
            admitted_at: "2026-08-07T00:01:00Z".into(),
        }
    }

    #[test]
    fn cancelled_admission_wait_releases_only_its_own_unclaimed_execution() {
        for (existing, claimed) in [(false, false), (true, false), (false, true)] {
            let tmp = tempfile::tempdir().unwrap();
            let dir = Utf8PathBuf::from_path_buf(tmp.path().to_owned()).unwrap();
            let path = dir.join("acp.snapshot.json");
            if existing {
                assert!(
                    events::begin_session_turn(&path, &submission())
                        .unwrap()
                        .started()
                );
            }
            let (ready, started) = mpsc::channel();
            let (finish, release) = mpsc::channel();
            let (launch, dropped) = mpsc::channel::<()>();
            let snapshot = path.clone();
            let mut pending = Box::pin(dispatch(path.clone(), move || {
                let result = events::begin_session_turn(&snapshot, &submission()).unwrap();
                ready.send(result.header().revision).unwrap();
                release.recv().unwrap();
                Ok((result, launch))
            }));
            assert!(
                pending
                    .as_mut()
                    .poll(&mut Context::from_waker(Waker::noop()))
                    .is_pending()
            );
            let revision = started.recv_timeout(Duration::from_secs(5)).unwrap();
            assert!(AttemptLease::try_maintenance(&dir).is_err());
            let claimed_owner = if claimed {
                let AcpTurnExecutionClaim::Claimed(owner) =
                    events::claim_session_turn_for_execution(&path, "test", revision, "submit")
                        .unwrap()
                else {
                    panic!("failed to claim admission")
                };
                Some(owner)
            } else {
                None
            };
            drop(pending);
            finish.send(()).unwrap();
            assert_eq!(
                dropped.recv_timeout(Duration::from_secs(5)),
                Err(mpsc::RecvTimeoutError::Disconnected)
            );
            if existing || claimed {
                assert!(AttemptLease::try_maintenance(&dir).is_err());
                let owner = claimed_owner.unwrap_or(events::AcpLifecycleOwner {
                    turn_id: "test".into(),
                    operation_id: "submit".into(),
                    revision,
                });
                events::release_session_execution(&path, &owner);
            }
            drop(AttemptLease::try_maintenance(&dir).expect("cancelled handoff pinned Starting"));
            events::reconcile_orphaned_session_turn(&path)
                .unwrap()
                .unwrap();
            assert_eq!(
                events::read_lifecycle_header_snapshot(&path)
                    .unwrap()
                    .unwrap()
                    .live_turn_activity,
                events::AcpLiveTurnActivity::Idle
            );
        }
    }

    #[test]
    fn delivered_admission_is_still_claimable_by_the_executor() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = Utf8PathBuf::from_path_buf(tmp.path().to_owned()).unwrap();
        let path = dir.join("acp.snapshot.json");
        let snapshot = path.clone();
        let (admission, ()) = tauri::async_runtime::block_on(dispatch(path.clone(), move || {
            Ok((
                events::begin_session_turn(&snapshot, &submission()).unwrap(),
                (),
            ))
        }))
        .unwrap();
        let AcpTurnExecutionClaim::Claimed(owner) = events::claim_session_turn_for_execution(
            &path,
            "test",
            admission.header().revision,
            "submit",
        )
        .unwrap() else {
            panic!("handoff lost its execution")
        };
        events::release_session_execution(&path, &owner);
        assert!(AttemptLease::try_maintenance(&dir).is_ok());
    }
}
