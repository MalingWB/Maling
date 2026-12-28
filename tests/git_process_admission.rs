//! This integration test has its own test executable. Closing admission is
//! process-wide and irreversible, so do not close it in the shared lib tests.
use camino::Utf8Path;
use gold_band::{
    git::{GitCommandRunner, GitSourceControlService},
    process::{close_managed_process_admission, force_terminate_all_managed_process_groups},
};
use std::time::{Duration, Instant};

#[test]
fn git_repository_queries_respect_desktop_shutdown() {
    for variable in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
    ] {
        assert!(
            std::env::var_os(variable).is_none(),
            "refusing to initialize a temporary repository with {variable} set"
        );
    }
    let dir = tempfile::tempdir().unwrap();
    let root = Utf8Path::from_path(dir.path()).unwrap();
    let git = GitCommandRunner;
    assert!(git.run(root, &["init", "--quiet"]).unwrap().success);
    let source = GitSourceControlService::default();
    source.repository_identity(root).unwrap();
    let args = [
        "rev-parse",
        "--path-format=absolute",
        "--show-toplevel",
        "--git-common-dir",
    ];
    assert!(git.run(root, &args).unwrap().success);

    // The alias runs in the disposable repository using Git's own shell.
    // Publish readiness after spawn, and release the worker even on failure.
    let in_flight = std::thread::scope(|threads| {
        let running = threads.spawn(|| {
            let alias = concat!(
                "alias.fixture-wait=!echo ready > ready && ",
                "i=0 && while test ! -f release; do ",
                "i=$((i+1)); test $i -le 100 || exit 91; sleep 0.1; done"
            );
            git.run(root, &["-c", alias, "fixture-wait"]).unwrap()
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        while !root.join("ready").exists() && !running.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let ready = root.join("ready").exists();
        close_managed_process_admission();
        let result = force_terminate_all_managed_process_groups(Instant::now());
        std::fs::write(root.join("release"), []).unwrap();
        let finished = running.join().unwrap();
        assert!(ready && finished.success, "{finished:?}");
        result
    });
    assert_eq!(in_flight.unwrap_err().kind(), std::io::ErrorKind::TimedOut);
    force_terminate_all_managed_process_groups(Instant::now()).unwrap();
    let identity = source.repository_identity(root);
    let direct = git.run(root, &args);
    assert!(
        identity.is_err(),
        "late repository identity lookup succeeded"
    );
    assert!(direct.is_err(), "late Git command succeeded");
    for error in [identity.err().unwrap(), direct.err().unwrap()] {
        assert_eq!(
            error.downcast_ref::<std::io::Error>().unwrap().kind(),
            std::io::ErrorKind::Interrupted
        );
    }
}
