use super::*;
use std::cell::{Cell, RefCell};
use std::io::{self, Write};
use std::process::Stdio;

#[derive(Default)]
pub(crate) struct TerminationTrace {
    pub(crate) requests: Vec<u32>,
    pub(crate) first_poll_after: Option<usize>,
    pub(crate) last_submission: Option<Instant>,
    pub(crate) proc_scans: usize,
}

thread_local! {
    static TRACE: RefCell<TerminationTrace> = RefCell::default();
    static CLOSE_BEFORE_PUBLISH: Cell<bool> = const { Cell::new(false) };
    #[cfg(windows)]
    static FAIL_BEFORE_RESUME: Cell<bool> = const { Cell::new(false) };
    static REJECT_NEXT: Cell<bool> = const { Cell::new(false) };
    pub(super) static REAPED_LEADER: Cell<Option<u32>> = const { Cell::new(None) };
}

pub(super) fn record_request(pid: u32) -> io::Result<()> {
    TRACE.with_borrow_mut(|trace| {
        trace.requests.push(pid);
        trace.last_submission = Some(Instant::now());
    });
    if REJECT_NEXT.replace(false) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

pub(super) fn record_poll() {
    TRACE.with_borrow_mut(|trace| {
        if !trace.requests.is_empty() {
            trace.first_poll_after.get_or_insert(trace.requests.len());
        }
    });
}

#[cfg(target_os = "linux")]
pub(super) fn record_scan() {
    TRACE.with_borrow_mut(|trace| trace.proc_scans += 1);
}

pub(crate) fn take_fixture_termination_trace() -> TerminationTrace {
    TRACE.take()
}

pub(crate) fn take_fixture_termination_requests() -> Vec<u32> {
    take_fixture_termination_trace().requests
}

pub(super) fn before_publication(registry: &Registry) {
    if CLOSE_BEFORE_PUBLISH.replace(false) {
        assert_eq!(registry.lock().starting, 1);
        registry.lock().closed = true;
    }
}

#[cfg(windows)]
pub(super) fn fail_before_resume() -> bool {
    FAIL_BEFORE_RESUME.replace(false)
}

pub(crate) fn waiting_command() -> ProcessCommand {
    #[cfg(windows)]
    let mut command = {
        let root = std::env::var_os("SystemRoot").unwrap();
        let mut command = background_command(PathBuf::from(root).join("System32").join("cmd.exe"));
        command.args(["/D", "/Q", "/C", "set /P FIXTURE="]);
        command
    };
    #[cfg(unix)]
    let mut command = {
        let mut command = background_command("/bin/sh");
        command.args(["-c", "read fixture"]);
        command
    };
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

fn waiting_group(registry: &Registry) -> ManagedProcessGroup {
    ManagedProcessGroup::spawn_in(&mut waiting_command(), registry).unwrap()
}

fn finish_normally(child: &mut ManagedProcessGroup) -> ExitStatus {
    writeln!(child.take_stdin().unwrap(), "ok").unwrap();
    let status = child
        .wait_timeout(PROCESS_GROUP_TERMINATION_GRACE)
        .unwrap()
        .unwrap();
    assert!(status.success());
    status
}

#[test]
fn revoked_snapshot_does_not_target_reused_number() {
    let registry = Registry::default();
    let mut original = waiting_group(&registry);
    let stale = original.handle.clone();
    let status = finish_normally(&mut original);
    assert_eq!(original.wait().unwrap(), status);
    let mut replacement = waiting_group(&registry);
    // Only the number exposed for diagnostics is aliased. The second fixture
    // retains its own original process resource.
    replacement.pid = original.id();
    assert_eq!(replacement.id(), original.id());
    assert_ne!(replacement.handle.id, stale.id);
    assert_eq!(
        stale.request_force(Instant::now()).unwrap(),
        ForceDisposition::Revoked
    );
    drop(original);
    assert_eq!(
        stale.request_force(Instant::now()).unwrap(),
        ForceDisposition::Revoked
    );
    assert!(take_fixture_termination_requests().is_empty());
    assert!(replacement.try_wait().unwrap().is_none());
    finish_normally(&mut replacement);
    drop(replacement);
    assert!(take_fixture_termination_requests().is_empty());
    assert!(registry.lock().live.is_empty());
}

#[test]
fn batch_proc_observation_is_scoped_and_respects_the_exit_deadline() {
    let temp = tempfile::tempdir().unwrap();
    for (pid, group, state) in [(42, 42, 'Z'), (43, 42, 'S'), (44, 44, 'Z'), (45, 45, 'S')] {
        let dir = temp.path().join(pid.to_string());
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("stat"), format!("{pid} (test) {state} 1 {group}")).unwrap();
    }
    let mut groups: HashMap<_, _> = [42, 44, 46]
        .into_iter()
        .map(|id| (id, ProcGroup::default()))
        .collect();
    let error = scan_process_groups(temp.path(), &mut groups, Some(Instant::now())).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    scan_process_groups(temp.path(), &mut groups, None).unwrap();
    assert!(groups[&42].has_running_member().unwrap());
    assert!(!groups[&44].has_running_member().unwrap());
    assert!(!groups.contains_key(&45));
    assert!(groups[&46].has_running_member().is_err());
}

#[cfg(target_os = "linux")]
#[test]
fn batch_shutdown_reaps_the_leaders_of_all_submitted_groups() {
    for count in [1, 4, 32] {
        let registry = Registry::default();
        let mut children: Vec<_> = (0..count).map(|_| waiting_group(&registry)).collect();
        let started = Instant::now();
        force_all(&registry, started + PROCESS_GROUP_TERMINATION_GRACE).unwrap();
        eprintln!("groups={count} elapsed={:?}", started.elapsed());
        assert_eq!(take_fixture_termination_requests().len(), count);
        assert!(registry.lock().live.is_empty());
        for child in &mut children {
            assert!(child.try_wait().unwrap().is_some());
            // SAFETY: query only the just-completed child, without waiting.
            let result = unsafe {
                libc::waitpid(
                    child.id() as libc::pid_t,
                    std::ptr::null_mut(),
                    libc::WNOHANG,
                )
            };
            assert_eq!(result, -1);
            assert_eq!(
                io::Error::last_os_error().raw_os_error(),
                Some(libc::ECHILD)
            );
        }
    }
}

#[test]
fn proc_observation_never_treats_an_unreadable_member_as_exit() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    std::fs::create_dir(root.join("42")).unwrap();
    std::fs::create_dir(root.join("43")).unwrap();
    std::fs::write(root.join("42/stat"), b"42 (leader) Z 1 42").unwrap();
    let member = root.join("43/stat");
    let observed = || process_group_has_running_member(root, 42, None);
    std::fs::write(&member, b"43 (adapter\xff)) S 1 42").unwrap();
    assert!(observed().unwrap());
    std::fs::write(&member, b"broken").unwrap();
    assert_eq!(observed().unwrap_err().kind(), io::ErrorKind::InvalidData);
    std::fs::write(&member, b"43 (adapter) Z 1 42").unwrap();
    assert!(!observed().unwrap());
    std::fs::remove_file(&member).unwrap();
    assert!(!observed().unwrap());
    std::fs::create_dir(&member).unwrap();
    assert!(observed().is_err());
}

#[cfg(target_os = "linux")]
thread_local! {
    pub(crate) static FIXTURE_PROC: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

#[cfg(target_os = "linux")]
pub(super) fn observe_fixture_group(group: u32) -> Option<io::Result<bool>> {
    FIXTURE_PROC.with_borrow(|root| {
        root.as_ref()
            .map(|root| process_group_has_running_member(root, group as i32, None))
    })
}

#[cfg(target_os = "linux")]
#[test]
fn persistent_observation_error_revokes_group_and_reaps_exited_leader() {
    // Both the registry and the child belong to this test. Only this thread
    // observes the fake /proc, even when other tests run concurrently.
    let registry = Registry::default();
    let mut child = waiting_group(&registry);
    let handle = child.handle.clone();
    let pid = child.id() as libc::pid_t;
    let fake = tempfile::tempdir().unwrap();
    // A directory instead of a stat file fails even under a privileged test user.
    let unrelated = if pid == 1 { "2" } else { "1" };
    std::fs::create_dir_all(fake.path().join(unrelated).join("stat")).unwrap();
    writeln!(child.take_stdin().unwrap(), "ok").unwrap();
    // SAFETY: this waits only for our own child and pins its identity.
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        assert_eq!(
            libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOWAIT
            ),
            0
        );
        assert_eq!(info.si_pid(), pid);
    }
    FIXTURE_PROC.set(Some(fake.path().to_owned()));
    let observation = child.try_wait();
    drop(child);
    FIXTURE_PROC.set(None);
    // SAFETY: reap this fixture even on a regression. ECHILD is the only
    // evidence that the original owner already reaped it.
    let leftover = unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) };
    let errno = io::Error::last_os_error().raw_os_error();
    assert!(observation.is_err());
    assert_eq!(registry.lock().unconfirmed, 1);
    assert_eq!(
        handle.request_force(Instant::now()).unwrap(),
        ForceDisposition::Revoked
    );
    assert_eq!(leftover, -1, "unreaped fixture leader");
    assert_eq!(errno, Some(libc::ECHILD));
}

#[test]
fn failed_group_observation_reaps_only_the_exited_leader_after_revocation() {
    let registry = Registry::default();
    let mut child = waiting_group(&registry);
    let handle = child.handle.clone();
    let control = child.control.clone();
    let pid = child.id();
    writeln!(child.take_stdin().unwrap(), "ok").unwrap();
    // Observe the leader without consuming the exit status. Force group
    // observation to fail both for the caller and for the final owner.
    {
        let mut guard = control.lock();
        let GroupState::Running { tree, .. } = &mut *guard else {
            unreachable!()
        };
        #[cfg(windows)]
        ProcessTree::wait_leader(
            tree.leader().unwrap(),
            Some(PROCESS_GROUP_TERMINATION_GRACE),
        )
        .unwrap();
        #[cfg(unix)]
        {
            let deadline = Instant::now() + PROCESS_GROUP_TERMINATION_GRACE;
            while !tree.leader_exited().unwrap() {
                assert!(Instant::now() < deadline);
                thread::yield_now();
            }
        }
    }
    REAPED_LEADER.set(None);
    FIXTURE_OBSERVATION_ERRORS.set(2);
    assert_eq!(
        child.try_wait().unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    drop(child);
    assert_eq!(FIXTURE_OBSERVATION_ERRORS.take(), 0);
    assert_eq!(registry.lock().unconfirmed, 1);
    assert!(registry.lock().live.is_empty());
    assert!(matches!(*control.lock(), GroupState::Unconfirmed));
    assert_eq!(
        handle.request_force(Instant::now()).unwrap(),
        ForceDisposition::Revoked
    );
    assert_eq!(take_fixture_termination_requests(), [pid]);
    assert_eq!(REAPED_LEADER.take(), Some(pid));
}

#[test]
fn batch5_graceful_observation_error_still_forces_before_owner_drop() {
    let registry = Registry::default();
    let mut child = waiting_group(&registry);
    let now = Instant::now();
    // Enter the same post-TERM path on Windows. Fail its first observation
    // only, so the forced wait can independently confirm the process group.
    FIXTURE_OBSERVATION_ERRORS.set(1);
    let error = child
        .finish_graceful(now, now + PROCESS_GROUP_TERMINATION_GRACE)
        .unwrap_err();
    let requests = take_fixture_termination_requests();
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(requests, [child.id()], "must not depend on final drop");
    assert!(registry.lock().live.is_empty());
    assert!(child.try_wait().unwrap().is_some());
}

#[test]
fn batch5_elapsed_deadline_submits_once_without_renewing_cleanup_budget() {
    let registry = Registry::default();
    let mut child = waiting_group(&registry);
    let deadline = Instant::now();
    FIXTURE_OBSERVATION_ERRORS.set(1);
    let error = child.terminate_until(deadline).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(FIXTURE_OBSERVATION_ERRORS.take(), 0);
    assert_eq!(take_fixture_termination_requests(), [child.id()]);
    assert!(matches!(
        &*child.control.lock(),
        GroupState::Running { force_deadline: Some(end), .. } if *end == deadline
    ));
    assert!(
        child
            .wait_timeout(PROCESS_GROUP_TERMINATION_GRACE)
            .unwrap()
            .is_some()
    );
}

#[test]
fn force_is_idempotent_and_group_confirmation_does_not_require_owner_wait() {
    let registry = Registry::default();
    let mut fixture = waiting_group(&registry);
    let first = fixture.terminate(Duration::ZERO);
    if let Err(error) = first {
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }
    force_all(&registry, Instant::now() + PROCESS_GROUP_TERMINATION_GRACE).unwrap();
    assert!(registry.lock().live.is_empty());
    let status = fixture.try_wait().unwrap().unwrap();
    assert_eq!(fixture.wait().unwrap(), status);
    fixture.force_kill().unwrap();
    let pid = fixture.id();
    drop(fixture);
    assert_eq!(take_fixture_termination_requests(), [pid]);
}

#[test]
fn final_owner_confirms_after_nonblocking_request() {
    let registry = Registry::default();
    for _ in 0..8 {
        let mut child = waiting_group(&registry);
        let pid = child.id();
        if let Err(error) = child.terminate(Duration::ZERO) {
            assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        }
        drop(child);
        assert_eq!(take_fixture_termination_requests(), [pid]);
        assert_eq!(registry.lock().unconfirmed, 0);
        assert!(registry.lock().live.is_empty());
    }
}

#[test]
fn forced_shutdown_reports_refusal_and_still_cleans_other_groups() {
    let registry = Registry::default();
    let mut fixtures = [waiting_group(&registry), waiting_group(&registry)];
    REJECT_NEXT.set(true);
    let error = force_all(&registry, Instant::now() + PROCESS_GROUP_TERMINATION_GRACE).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(take_fixture_termination_requests().len(), 2);
    let mut alive = 0;
    for fixture in &mut fixtures {
        if fixture.try_wait().unwrap().is_none() {
            alive += 1;
            finish_normally(fixture);
        }
    }
    assert_eq!(alive, 1);
    assert!(registry.lock().live.is_empty());
}

#[test]
fn creation_barrier_revokes_an_unpublished_group_before_returning() {
    let registry = Registry::default();
    CLOSE_BEFORE_PUBLISH.set(true);
    assert_eq!(
        ManagedProcessGroup::spawn_in(&mut waiting_command(), &registry)
            .unwrap_err()
            .kind(),
        io::ErrorKind::Interrupted
    );
    assert_eq!(take_fixture_termination_requests().len(), 1);
    assert!(registry.lock().live.is_empty());
    assert_eq!(registry.lock().starting, 0);
    let registry = Registry::default();
    let reservation = Reservation::begin(&registry).unwrap();
    let error = force_all(&registry, Instant::now()).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert_eq!(registry.lock().starting, 1);
    assert!(Reservation::begin(&registry).is_err());
    assert_eq!(
        reservation
            .spawn(&mut waiting_command())
            .unwrap_err()
            .kind(),
        io::ErrorKind::Interrupted
    );
    force_all(&registry, Instant::now() + PROCESS_GROUP_TERMINATION_GRACE).unwrap();
    assert_eq!(registry.lock().starting, 0);
    assert!(registry.lock().live.is_empty());
}

/// Measure in an isolated process. Handle counts in the parallel test harness
/// include unrelated file I/O, background workers and other adapter fixtures.
#[cfg(windows)]
#[test]
fn failed_group_construction_releases_job_and_completion_port() {
    let temp = tempfile::tempdir().unwrap();
    let result = background_command(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "process::lifecycle_tests::group_handle_count_fixture",
            "--nocapture",
        ])
        .env("GOLD_BAND_GROUP_HANDLE_FIXTURE", "measure")
        .env("GOLD_BAND_HOME", temp.path())
        .current_dir(temp.path())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&result.stdout);
    let stderr = String::from_utf8_lossy(&result.stderr);
    print!("{stdout}");
    assert!(
        result.status.success() && stdout.contains("missing_executable="),
        "{stdout}\n{stderr}"
    );
}

#[cfg(windows)]
#[test]
#[ignore]
fn group_handle_count_fixture() {
    const MODE: &str = "GOLD_BAND_GROUP_HANDLE_FIXTURE";
    const ROUNDS: usize = 32;
    if std::env::var(MODE).as_deref() != Ok("measure") {
        return;
    }
    fn handles() -> u32 {
        unsafe extern "system" {
            fn GetCurrentProcess() -> *mut std::ffi::c_void;
            fn GetProcessHandleCount(process: *mut std::ffi::c_void, count: *mut u32) -> i32;
        }
        let mut count = 0;
        // SAFETY: The pseudo-handle is valid for this process and count is writable.
        let ok = unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count) };
        assert_ne!(ok, 0);
        count
    }
    let missing = std::env::current_dir().unwrap().join("missing-fixture.exe");
    assert!(!missing.exists());
    // Use the system shell's no-op exit to avoid measuring the Rust harness
    // startup or user AutoRun scripts as part of the process-group operation.
    let shell = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap())
        .join("System32")
        .join("cmd.exe");
    let normal = || {
        let mut command = background_command(&shell);
        command.args(["/D", "/C", "exit", "0"]);
        let mut child = ManagedProcessGroup::spawn(&mut command).unwrap();
        let status = child.wait_timeout(Duration::from_secs(3)).unwrap().unwrap();
        assert!(status.success());
    };
    let fail = || {
        let error = ManagedProcessGroup::spawn(&mut background_command(&missing)).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
    };
    normal();
    fail();
    let baseline = handles();
    for _ in 0..ROUNDS {
        normal();
    }
    let control = handles();
    for _ in 0..ROUNDS {
        fail();
    }
    let end = handles();
    println!("normal={ROUNDS} missing_executable={ROUNDS} handles={baseline}->{control}->{end}");
    assert!(control <= baseline, "successful groups leaked handles");
    assert!(end <= control, "failed launches leaked handles");

    // A failure after successful launch and assignment must release the same
    // Job without running any adapter code. This is intentionally independent
    // of the ACP scheduler and uses only the isolated child's current directory.
    let rejected = || {
        let mut command = background_command(&shell);
        command.args(["/D", "/C", "echo entered > unexpected-resume"]);
        FAIL_BEFORE_RESUME.set(true);
        let error = ManagedProcessGroup::spawn(&mut command).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(!FAIL_BEFORE_RESUME.get());
        assert!(!Path::new("unexpected-resume").exists());
        assert!(LIVE_PROCESS_GROUPS.lock().live.is_empty());
        assert_eq!(LIVE_PROCESS_GROUPS.lock().starting, 0);
    };
    rejected();
    if std::env::var("GOLD_BAND_GROUP_STRESS").as_deref() != Ok("100") {
        return;
    }

    const STRESS: usize = 100;
    let mut signal = Vec::new();
    let mut finish = Vec::new();
    let mut sample = Vec::new();
    let mut peak = handles();
    let base = peak;
    for _ in 0..STRESS {
        fail();
        rejected();
        creation_barrier_revokes_an_unpublished_group_before_returning();
        let mut child = waiting_group(&LIVE_PROCESS_GROUPS);
        peak = peak.max(handles());
        let started = Instant::now();
        assert_eq!(
            child
                .handle
                .request_force(started + PROCESS_GROUP_TERMINATION_GRACE)
                .unwrap(),
            ForceDisposition::Submitted
        );
        signal.push(started.elapsed().as_micros());
        child.force_kill().unwrap();
        finish.push(started.elapsed().as_micros());
        let pid = child.id();
        drop(child);
        assert_eq!(take_fixture_termination_requests(), [pid]);
        assert!(LIVE_PROCESS_GROUPS.lock().live.is_empty());
        assert_eq!(LIVE_PROCESS_GROUPS.lock().unconfirmed, 0);
        sample.push(handles());
    }
    signal.sort_unstable();
    finish.sort_unstable();
    println!(
        "rounds={STRESS} handles_before={base} handles_peak={peak} handles_after={} range={:?}..{:?} signal_us_p50_p95={}/{} exit_us_p50_p95={}/{}",
        handles(),
        sample.iter().min(),
        sample.iter().max(),
        signal[49],
        signal[94],
        finish[49],
        finish[94]
    );
    assert!(handles() <= base, "managed shutdown leaked handles");
}
