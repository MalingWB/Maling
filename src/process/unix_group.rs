//! Keep the leader unreaped while the group can still be signalled. During
//! normal shutdown, confirm that other members have gone before reaping it.
//! If that check fails, the final owner must revoke group control under the
//! instance lock before attempting to reap the direct child independently.
use command_group::{CommandGroup, GroupChild, Signal, UnixChildExt};
use std::{
    io,
    process::{Child, ExitStatus},
};

pub(super) struct ProcessTree(GroupChild);

impl std::fmt::Debug for ProcessTree {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProcessTree")
            .field("id", &self.0.id())
            .finish()
    }
}

impl ProcessTree {
    pub fn spawn(command: &mut super::ProcessCommand) -> io::Result<Self> {
        command.group().spawn().map(Self)
    }

    pub fn into_child(self) -> Child {
        self.0.into_inner()
    }

    pub fn child(&mut self) -> &mut Child {
        self.0.inner()
    }

    pub fn leader_exited(&self) -> io::Result<bool> {
        // SAFETY: the direct child was created in a fresh group with the
        // leader PID as PGID. WNOWAIT preserves this reservation even when
        // the leader has exited. ECHILD must never authorize a later signal.
        unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            if libc::waitid(
                libc::P_PID,
                self.0.id() as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            ) < 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(info.si_pid() != 0)
        }
    }

    fn signal(&self, signal: Signal) -> io::Result<()> {
        self.leader_exited()?;
        match self.0.signal(signal) {
            Err(error) if error.raw_os_error() == Some(libc::ESRCH) => Ok(()),
            result => result,
        }
    }

    pub fn terminate(&self) -> io::Result<()> {
        self.signal(Signal::SIGTERM)
    }
    pub fn kill(&self) -> io::Result<()> {
        self.signal(Signal::SIGKILL)
    }

    /// Only called after WNOWAIT and the platform group check, never through
    /// GroupChild::try_wait which may reap the leader before its descendants.
    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.child().try_wait()
    }
}

#[cfg(target_os = "linux")]
pub(super) fn has_descendants(
    group: u32,
    deadline: Option<std::time::Instant>,
) -> io::Result<bool> {
    #[cfg(test)]
    if let Some(result) = super::lifecycle_tests::observe_fixture_group(group) {
        return result;
    }
    let started = std::time::Instant::now();
    let alive = super::process_group_has_running_member(
        std::path::Path::new("/proc"),
        group as i32,
        deadline,
    )?;
    tracing::debug!(elapsed=?started.elapsed(), alive, "process group member scan");
    Ok(alive)
}

#[cfg(target_os = "macos")]
pub(super) fn has_descendants(group: u32) -> io::Result<bool> {
    let mut pids = [0i32; 2];
    // SAFETY: proc_listpgrppids takes bytes and returns a process count.
    // Two entries suffice to distinguish the pinned leader from any other member.
    let count = unsafe {
        libc::proc_listpgrppids(
            group as i32,
            pids.as_mut_ptr().cast(),
            std::mem::size_of_val(&pids) as i32,
        )
    };
    if count < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(pids
        .iter()
        .take(count as usize)
        .any(|&pid| pid != group as i32 && pid > 0))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(super) fn has_descendants(_: u32) -> io::Result<bool> {
    Err(io::ErrorKind::Unsupported.into())
}
