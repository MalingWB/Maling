use super::super::{
    PreparedUpdate, finish_startup_retry, install_prepared_update, prepare_pending_update,
    read_manifest,
};
use super::*;
use camino::{Utf8Path, Utf8PathBuf};

#[derive(Debug, Clone, Copy)]
pub(in crate::updater) enum Step {
    WritePackage,
    BeforeManifest,
    AfterManifest,
}

impl Step {
    // A sibling marker survives a failed replacement and works across spawn_blocking.
    fn marker(self, dir: &Utf8Path) -> Utf8PathBuf {
        dir.with_extension(format!("{self:?}"))
    }

    fn arm(self, dir: &Utf8Path) {
        std::fs::write(self.marker(dir), []).unwrap();
    }
}

pub(in crate::updater) fn interrupt(dir: &Utf8Path, step: Step) -> std::io::Result<()> {
    match std::fs::remove_file(step.marker(dir)) {
        Ok(()) => Err(std::io::ErrorKind::StorageFull.into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn assert_signed(dir: &Utf8Path, version: &str, requested: bool) {
    let pending = read_pending_update(dir).expect("no committed package after interruption");
    assert_eq!(pending.version, version);
    assert_eq!(pending.signature, FIXTURE_SIGNATURE);
    let bytes = std::fs::read(pending.package).unwrap();
    assert_eq!(bytes, FIXTURE_PACKAGE);
    verify_package_signature(&bytes, &pending.signature, FIXTURE_PUBLIC_KEY).unwrap();
    assert_eq!(
        read_manifest(dir).unwrap().startup_restart_requested,
        requested
    );
}

fn failed_handoff(dir: &Utf8Path) -> super::super::PendingUpdate {
    let mut prepared = staged_retry(dir);
    prepared.install = Box::new(|| Err(UpdaterError::ContextUnavailable));
    assert!(matches!(
        install_prepared_update(prepared),
        Err(UpdaterError::ContextUnavailable)
    ));
    assert_signed(dir, "998.0.0", true);
    read_pending_update(dir).unwrap()
}

async fn restore(dir: &Utf8Path, version: &str, expect_restart: bool) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let (app, _root) = mock_app(format!("{origin}/latest.json"));
    let manifest = serde_json::json!({
        "version": version,
        "url": format!("{origin}/package"),
        "signature": FIXTURE_SIGNATURE,
    });
    let mut requests = 0;
    let mut restarts = 0;
    let pending = read_pending_update(dir).unwrap();
    let recovery = finish_startup_retry(
        app.handle(),
        prepare_pending_update(app.handle(), pending, startup_request()),
        || restarts += 1,
    );
    tokio::select! {
        result = recovery => result.unwrap(),
        () = serve_manifest(listener, manifest.to_string(), &mut requests) => unreachable!(),
    }
    assert_eq!(requests, 1);
    assert_eq!(restarts, usize::from(expect_restart));
    let state = app.state::<DesktopState>();
    let status = state.update_status().unwrap();
    assert_eq!(status.status, UpdateCheckStatus::Ready);
    assert_eq!(status.update.unwrap().version, version);
    assert_eq!(state.take_pending_update().unwrap().version, version);
    assert!(state.take_pending_update().is_none());
    assert_signed(dir, version, true);
}

async fn interrupted_replacement(step: Step, version: &str, signature: &str, bytes: &[u8]) {
    let root = tempfile::tempdir().unwrap();
    let dir = Utf8PathBuf::from_path_buf(root.path().join("staged")).unwrap();
    let old = failed_handoff(&dir);
    step.arm(&dir);
    let err = write_pending_update(&dir, version, signature, bytes).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::StorageFull);
    assert_signed(&dir, "998.0.0", true);
    restore(&dir, "998.0.0", false).await;
    let package = write_pending_update(&dir, version, signature, bytes).unwrap();
    let current = read_pending_update(&dir).unwrap();
    assert_eq!(current.version, version);
    assert_eq!(current.signature, signature);
    assert_eq!(current.package, package);
    assert_eq!(std::fs::read(&package).unwrap(), bytes);
    let repeated = old.version == version && old.signature == signature;
    assert_eq!(
        read_manifest(&dir).unwrap().startup_restart_requested,
        repeated
    );
    if !repeated {
        assert!(matches!(
            old.clear_current(None),
            Err(UpdaterError::StalePackage)
        ));
        assert_eq!(std::fs::read(&package).unwrap(), bytes);
    }
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
}

#[tokio::test]
async fn batch6_package_write_failure_preserves_last_verified_release() {
    interrupted_replacement(
        Step::WritePackage,
        "999.0.0",
        FIXTURE_SIGNATURE,
        FIXTURE_PACKAGE,
    )
    .await;
}

#[tokio::test]
async fn batch6_unpublished_upgrade_does_not_replace_the_committed_release() {
    interrupted_replacement(
        Step::BeforeManifest,
        "999.0.0",
        FIXTURE_SIGNATURE,
        FIXTURE_PACKAGE,
    )
    .await;
}

#[tokio::test]
async fn batch6_same_version_new_signature_cannot_overwrite_committed_bytes() {
    interrupted_replacement(Step::BeforeManifest, "998.0.0", "other-signature", b"new").await;
}

#[tokio::test]
async fn batch6_identical_replacement_retains_restart_intent_through_interruption() {
    interrupted_replacement(
        Step::BeforeManifest,
        "998.0.0",
        FIXTURE_SIGNATURE,
        FIXTURE_PACKAGE,
    )
    .await;
}

#[tokio::test]
async fn batch6_committed_upgrade_survives_interruption_and_restarts_only_once() {
    let root = tempfile::tempdir().unwrap();
    let dir = Utf8PathBuf::from_path_buf(root.path().join("staged")).unwrap();
    let old = failed_handoff(&dir);
    Step::AfterManifest.arm(&dir);
    let err =
        write_pending_update(&dir, "999.0.0", FIXTURE_SIGNATURE, FIXTURE_PACKAGE).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::StorageFull);
    assert_signed(&dir, "999.0.0", false);
    let stale = PreparedUpdate {
        request: startup_request(),
        pending: old,
        install: Box::new(|| panic!("stale installer must not run")),
    };
    assert!(matches!(
        install_prepared_update(stale),
        Err(UpdaterError::StalePackage)
    ));
    restore(&dir, "999.0.0", true).await;
    restore(&dir, "999.0.0", false).await;
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
}

#[test]
fn batch6_malformed_manifest_cannot_select_or_delete_arbitrary_paths() {
    let root = tempfile::tempdir().unwrap();
    let dir = Utf8PathBuf::from_path_buf(root.path().join("staged")).unwrap();
    let pending = failed_handoff(&dir);
    let external = root.path().join("keep.pkg");
    std::fs::write(&external, FIXTURE_PACKAGE).unwrap();
    let mut manifest = serde_json::to_value(read_manifest(&dir).unwrap()).unwrap();
    manifest["slot"] = serde_json::json!("../keep.pkg");
    std::fs::write(
        super::super::pending_manifest_path(&dir),
        manifest.to_string(),
    )
    .unwrap();
    assert!(read_pending_update(&dir).is_none());
    assert!(matches!(
        pending.clear_current(None),
        Err(UpdaterError::StalePackage)
    ));
    write_pending_update(&dir, "999.0.0", FIXTURE_SIGNATURE, FIXTURE_PACKAGE).unwrap();
    assert_signed(&dir, "999.0.0", false);
    assert_eq!(std::fs::read(external).unwrap(), FIXTURE_PACKAGE);
}

#[test]
fn batch6_blocked_manifest_staging_keeps_the_committed_release() {
    let root = tempfile::tempdir().unwrap();
    let dir = Utf8PathBuf::from_path_buf(root.path().join("staged")).unwrap();
    failed_handoff(&dir);
    let next = dir.join(super::super::STAGED_MANIFEST);
    std::fs::create_dir(&next).unwrap();
    assert!(write_pending_update(&dir, "999.0.0", FIXTURE_SIGNATURE, FIXTURE_PACKAGE).is_err());
    assert!(next.is_dir());
    assert_signed(&dir, "998.0.0", true);
    std::fs::remove_dir(&next).unwrap();
    std::fs::write(&next, b"interrupted").unwrap();
    write_pending_update(&dir, "999.0.0", FIXTURE_SIGNATURE, FIXTURE_PACKAGE).unwrap();
    assert_signed(&dir, "999.0.0", false);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
}

#[cfg(windows)]
#[test]
fn batch6_manifest_replace_denied_by_open_file_preserves_signed_package() {
    use std::os::windows::fs::OpenOptionsExt;

    let root = tempfile::tempdir().unwrap();
    let dir = Utf8PathBuf::from_path_buf(root.path().join("staged")).unwrap();
    failed_handoff(&dir);
    // The old manifest remains readable but Windows refuses a delete or rename.
    let open = std::fs::File::options()
        .read(true)
        .share_mode(1) // FILE_SHARE_READ
        .open(super::super::pending_manifest_path(&dir))
        .unwrap();
    for _ in 0..3 {
        assert!(write_pending_update(&dir, "998.0.0", "other-signature", b"new").is_err());
        assert_signed(&dir, "998.0.0", true);
        assert!(!dir.join(super::super::STAGED_MANIFEST).exists());
    }
    drop(open);
    assert_signed(&dir, "998.0.0", true);
    write_pending_update(&dir, "999.0.0", FIXTURE_SIGNATURE, FIXTURE_PACKAGE).unwrap();
    assert_signed(&dir, "999.0.0", false);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
}

#[test]
fn batch6_failed_installer_allows_later_explicit_handoff() {
    let root = tempfile::tempdir().unwrap();
    let dir = Utf8PathBuf::from_path_buf(root.path().join("staged")).unwrap();
    let pending = failed_handoff(&dir);
    let calls = Arc::new(AtomicUsize::new(0));
    let record = calls.clone();
    install_prepared_update(PreparedUpdate {
        request: startup_request(),
        pending,
        install: Box::new(move || {
            record.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }),
    })
    .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(read_pending_update(&dir).is_none());
}

#[tokio::test]
async fn batch6_withdrawn_release_is_cleared_without_restart() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let (app, _root) = mock_app(format!("{origin}/latest.json"));
    let dir = app.state::<TestUpdateDir>().0.clone();
    let pending = failed_handoff(&dir);
    let manifest = serde_json::json!({
        "version": app.package_info().version.to_string(),
        "url": format!("{origin}/package"),
        "signature": FIXTURE_SIGNATURE,
    });
    let mut requests = 0;
    let recovery = finish_startup_retry(
        app.handle(),
        prepare_pending_update(app.handle(), pending, startup_request()),
        || panic!("a withdrawn release cannot initiate restart"),
    );
    let result = tokio::select! {
        result = recovery => result,
        () = serve_manifest(listener, manifest.to_string(), &mut requests) => unreachable!(),
    };
    assert!(matches!(result, Err(UpdaterError::StalePackage)));
    assert_eq!(requests, 1);
    assert!(!app.state::<DesktopState>().has_pending_update());
    assert!(read_pending_update(&dir).is_none());
}

#[test]
fn batch6_duplicate_exit_owners_cannot_install_one_package_twice() {
    let root = tempfile::tempdir().unwrap();
    let dir = Utf8PathBuf::from_path_buf(root.path().join("staged")).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let mut owner = staged_retry(&dir);
    let second = calls.clone();
    let duplicate = PreparedUpdate {
        request: startup_request(),
        pending: owner.pending.clone(),
        install: Box::new(move || {
            second.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }),
    };
    let first = calls.clone();
    owner.install = Box::new(move || {
        first.fetch_add(1, Ordering::SeqCst);
        let _ = install_prepared_update(duplicate);
        Ok(())
    });
    install_prepared_update(owner).unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(read_pending_update(&dir).is_none());
}

#[tokio::test]
async fn batch6_remote_upgrade_does_not_unpublish_a_verified_local_release() {
    // Two different packages signed with one ephemeral fixture key.
    // The key used for signing was discarded.
    const KEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IGZpeHR1cmUgcHVibGljIGtleQpSV1QxeHYySHAxekMrQkZ1WTNhZkNBUUF2TjVnN0dEbHl1TkZrYlJCT1BDN1dRbHN1TXFaUmdOSgo=";
    const OLD: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IGZpeHR1cmUKUlVUMXh2MkhwMXpDK0swaklCK3E0dDUvMGMvVU1CM3RHSEFIT2pLTUVsYldCenNuVTdydjFaWjdUYXlyQWQ0U1FwVkwrVVJaOGN4aEtSRzFha0duNDA0Sk01QlA3Y21ybnc0PQp0cnVzdGVkIGNvbW1lbnQ6IGZpeHR1cmUucGtnClZIcm4rZlZvczZnQ1lmWUk5MVlDQnAvM2M2TTk5OUtDeDV0Tjh6akczZUJhMGtuWFFEVFp6bi9KKzRxTmJCSHhCZ2tTcG9OZWZ0TlFqMjhkN2I3eUNnPT0K";
    const NEW: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IGZpeHR1cmUKUlVUMXh2MkhwMXpDK0R5STNwUFBPK25PM01IQnk3YUJranJkRWkyYjBHcDRlNWtxVWFhaTduYnk5eTEvSkh4RzlseFRTWjJrSlphOFpub3p2OEx0a0RjZnRIYVcrdHRUR0FJPQp0cnVzdGVkIGNvbW1lbnQ6IGZpeHR1cmUucGtnCkYzOTluNDhCYnM1SnFKNEpPVDArOTJoRGo1a0MvV3BYZkxhNjVteDhrVVlhdkZOdTBhd2xRRHhYSmx4ZUFKQ3RwMElBSkxOUzM3dUxUR3BqY3dDd0FBPT0K";
    const REPLACEMENT: &[u8] = b"gold-band replacement update fixture";
    verify_package_signature(FIXTURE_PACKAGE, OLD, KEY).unwrap();
    verify_package_signature(REPLACEMENT, NEW, KEY).unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let (app, _root) = mock_app_with_key(format!("{origin}/latest.json"), KEY);
    let dir = app.state::<TestUpdateDir>().0.clone();
    write_pending_update(&dir, "998.0.0", OLD, FIXTURE_PACKAGE).unwrap();
    let old = read_pending_update(&dir).unwrap();
    let manifest = serde_json::json!({
        "version": "999.0.0",
        "url": format!("{origin}/package"),
        "signature": NEW,
    });
    let mut requests = 0;
    let recovery = finish_startup_retry(
        app.handle(),
        prepare_pending_update(app.handle(), old, startup_request()),
        || panic!("a superseded release cannot initiate restart"),
    );
    let result = tokio::select! {
        result = recovery => result,
        () = serve_manifest(listener, manifest.to_string(), &mut requests) => unreachable!(),
    };
    assert!(matches!(result, Err(UpdaterError::StalePackage)));
    assert_eq!(requests, 1);
    assert!(!app.state::<DesktopState>().has_pending_update());
    let retained =
        read_pending_update(&dir).expect("remote update did not commit a local replacement");
    assert_eq!(retained.signature, OLD);
    assert_eq!(std::fs::read(retained.package).unwrap(), FIXTURE_PACKAGE);
    write_pending_update(&dir, "999.0.0", NEW, REPLACEMENT).unwrap();
    let committed = read_pending_update(&dir).unwrap();
    assert_eq!(committed.signature, NEW);
    assert_eq!(std::fs::read(committed.package).unwrap(), REPLACEMENT);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
}

#[tokio::test]
async fn batch6_matching_verified_file_is_reused_during_remote_download() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let (app, _root) = mock_app(format!("{origin}/latest.json"));
    let dir = app.state::<TestUpdateDir>().0.clone();
    failed_handoff(&dir);
    let manifest = serde_json::json!({
        "version": "998.0.0",
        "url": format!("{origin}/package"),
        "signature": FIXTURE_SIGNATURE,
    });
    let mut requests = 0;
    let pending = tokio::select! {
        result = super::super::download_pending_update(app.handle(), None) => result.unwrap(),
        () = serve_manifest(listener, manifest.to_string(), &mut requests) => unreachable!(),
    };
    assert_eq!(requests, 1);
    assert_eq!(pending.version, "998.0.0");
    assert!(pending.update.is_some());
    assert_signed(&dir, "998.0.0", true);
}

// Wait for the startup request on the loopback server, serve the newer
// request to completion, then deliver the first response on its own socket.
fn superseded_startup(winner: UpdateCheckStatus) {
    use super::super::{begin_download, check_update, download_pending_update, finish_download};

    crate::state::tests::with_isolated_home(|_| {
        tauri::async_runtime::block_on(async {
            let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            let origin = format!("http://{}", listener.local_addr().unwrap());
            let (app, _root) = mock_app(format!("{origin}/latest.json"));
            let dir = app.state::<TestUpdateDir>().0.clone();
            let state = app.state::<DesktopState>();
            let pending = staged_retry(&dir).pending;
            let package = pending.package.clone();
            let manifest = |version: &str| {
                serde_json::json!({
                    "version": version,
                    "url": format!("{origin}/package"),
                    "signature": FIXTURE_SIGNATURE,
                })
                .to_string()
            };
            let running = app.package_info().version.to_string();
            let retry = finish_startup_retry(
                app.handle(),
                prepare_pending_update(
                    app.handle(),
                    pending,
                    UpdatePreparation::Startup(state.update_status().unwrap().revision),
                ),
                || panic!("superseded startup must not request restart"),
            );
            tokio::pin!(retry);
            let mut first = tokio::select! {
                result = &mut retry => panic!("recovery before server response: {result:?}"),
                stream = async {
                    let (mut first, _) = listener.accept().await.unwrap();
                    let mut headers = BufReader::new(&mut first).lines();
                    assert_eq!(
                        headers.next_line().await.unwrap().unwrap(),
                        "GET /latest.json HTTP/1.1"
                    );
                    while !headers.next_line().await.unwrap().unwrap().is_empty() {}
                    first
                } => stream,
            };
            let mut requests = 0;
            let delayed = if winner == UpdateCheckStatus::Ready {
                begin_download(app.handle(), None).unwrap();
                let reused = tokio::select! {
                    result = download_pending_update(app.handle(), None) => result.unwrap(),
                    () = serve_manifest(listener, manifest("998.0.0"), &mut requests) => unreachable!(),
                };
                assert_eq!(reused.package, package);
                assert!(finish_download(app.handle(), Ok(reused)));
                manifest(&running)
            } else {
                let version = if winner == UpdateCheckStatus::Available {
                    "999.0.0"
                } else {
                    &running
                };
                tokio::select! {
                    status = check_update(app.handle(), false) => assert_eq!(status.status, winner),
                    () = serve_manifest(listener, manifest(version), &mut requests) => unreachable!(),
                }
                manifest("998.0.0")
            };
            assert_eq!(requests, 1);
            let current = state.update_snapshot().unwrap();
            assert_eq!(current.status, winner);
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{delayed}",
                delayed.len()
            );
            first.write_all(reply.as_bytes()).await.unwrap();
            let result = retry.await;
            if winner == UpdateCheckStatus::Ready {
                assert!(matches!(result, Err(UpdaterError::StalePackage)));
                assert_eq!(state.take_pending_update().unwrap().package, package);
            } else {
                result.unwrap();
                assert!(
                    !state.has_pending_update(),
                    "superseded startup won over {winner:?}"
                );
            }
            assert!(Arc::ptr_eq(&current, &state.update_snapshot().unwrap()));
            assert_signed(&dir, "998.0.0", false);
        });
    });
}

#[test]
fn frozen_startup_withdrawal_cannot_delete_reused_ready_package() {
    superseded_startup(UpdateCheckStatus::Ready);
}

#[test]
fn frozen_startup_success_cannot_override_newer_release() {
    superseded_startup(UpdateCheckStatus::Available);
}

#[test]
fn frozen_startup_success_cannot_override_withdrawal() {
    superseded_startup(UpdateCheckStatus::NotAvailable);
}

#[tokio::test]
async fn frozen_startup_cannot_reclaim_ownership_after_a_new_decision() {
    for winner in [UpdateCheckStatus::Downloading, UpdateCheckStatus::Checking] {
        let (app, _root) = mock_app("https://unused.invalid".into());
        let dir = app.state::<TestUpdateDir>().0.clone();
        let state = app.state::<DesktopState>();
        let prepared = staged_retry(&dir);
        if winner == UpdateCheckStatus::Downloading {
            super::super::begin_download(app.handle(), None).unwrap();
        } else {
            // A second check cannot undo the first one's release decision.
            for status in [
                UpdateCheckStatus::Checking,
                UpdateCheckStatus::NotAvailable,
                UpdateCheckStatus::Checking,
            ] {
                state
                    .transition_update_status(|current| {
                        Some(super::super::UpdateStatusVm {
                            status,
                            ..current.as_ref().clone()
                        })
                    })
                    .unwrap();
            }
        }
        let current = state.update_snapshot().unwrap();
        assert_eq!(current.status, winner);
        prepared
            .pending
            .discard_for(app.handle(), prepared.request)
            .unwrap();
        assert_signed(&dir, "998.0.0", false);
        finish_startup_retry(app.handle(), async { Ok(prepared) }, || {
            panic!("unexpected restart during {winner:?}")
        })
        .await
        .unwrap();
        assert!(Arc::ptr_eq(&current, &state.update_snapshot().unwrap()));
        assert!(!state.has_pending_update());
        assert_signed(&dir, "998.0.0", false);
    }
}
