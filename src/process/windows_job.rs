//! One non-inheritable Job per command. Keep std's command line, environment,
//! current directory and stdio setup. The leader must not run before assignment.
use super::{PROCESS_GROUP_TERMINATION_GRACE, ProcessCommand};
use std::{
    io,
    mem::{size_of, zeroed},
    os::windows::{
        io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    process::{Child, ExitStatus},
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{ERROR_NO_MORE_ITEMS, ERROR_SUCCESS, HANDLE, WAIT_OBJECT_0},
    System::{
        Diagnostics::ProcessSnapshotting::{
            HPSS, HPSSWALK, PSS_CAPTURE_THREADS, PSS_THREAD_ENTRY, PSS_WALK_THREADS,
            PssCaptureSnapshot, PssFreeSnapshot, PssWalkMarkerCreate, PssWalkMarkerFree,
            PssWalkSnapshot,
        },
        JobObjects::*,
        Threading::*,
    },
};

#[derive(Debug)]
pub(super) struct ProcessTree {
    job: OwnedHandle,
    child: Child,
}

fn checked(result: i32) -> io::Result<()> {
    if result == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn job() -> io::Result<OwnedHandle> {
    // SAFETY: No inheritable security attributes or name. The handle is
    // transferred to its sole owner before the next fallible call.
    unsafe {
        let job = CreateJobObjectW(null(), null());
        if job.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = OwnedHandle::from_raw_handle(job);
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        checked(SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&raw const info).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        ))?;
        Ok(job)
    }
}

impl ProcessTree {
    pub fn spawn(command: &mut ProcessCommand, registry: &super::Registry) -> io::Result<Self> {
        let job = job()?;
        let result = command
            .creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW)
            .spawn();
        command.creation_flags(CREATE_NO_WINDOW);
        let mut child = result?;
        // SAFETY: these handles are held across assignment and until completion.
        let assigned = unsafe {
            checked(AssignProcessToJobObject(
                job.as_raw_handle(),
                child.as_raw_handle(),
            ))
        };
        if let Err(error) = assigned {
            // No descendant can exist before the primary thread runs. The
            // original Child owns the process handle even on assignment failure.
            let terminated = child.kill();
            confirm_rollback(&child, terminated, registry);
            return Err(error);
        }
        let mut tree = Self { job, child };
        if let Err(error) = resume_primary(&tree.child) {
            let terminated = tree.kill();
            confirm_rollback(&tree.child, terminated, registry);
            return Err(error);
        }
        Ok(tree)
    }

    pub fn child(&mut self) -> &mut Child {
        &mut self.child
    }

    pub fn leader(&self) -> io::Result<OwnedHandle> {
        self.child.as_handle().try_clone_to_owned()
    }

    pub fn wait_leader(
        leader: OwnedHandle,
        timeout: Option<std::time::Duration>,
    ) -> io::Result<()> {
        let millis = timeout.map_or(INFINITE, |duration| {
            duration.as_millis().min((INFINITE - 1) as u128) as u32
        });
        // SAFETY: This is a duplicate of the leader only, valid throughout this
        // wait. Other callers retain access to the Job and can request shutdown.
        if unsafe { WaitForSingleObject(leader.as_raw_handle(), millis) } == u32::MAX {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn kill(&mut self) -> io::Result<()> {
        // SAFETY: This private Job is the same object assigned at creation.
        unsafe { checked(TerminateJobObject(self.job.as_raw_handle(), 1)) }
    }

    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        let Some(status) = self.child.try_wait()? else {
            return Ok(None);
        };
        // SAFETY: the class, size and output buffer agree. No process outside
        // this private Job holds a handle with which to assign new children.
        let active = unsafe {
            let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = zeroed();
            checked(QueryInformationJobObject(
                self.job.as_raw_handle(),
                JobObjectBasicAccountingInformation,
                (&raw mut info).cast(),
                size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                null_mut(),
            ))?;
            info.ActiveProcesses
        };
        Ok((active == 0).then_some(status))
    }
}

fn confirm_rollback(child: &Child, result: io::Result<()>, registry: &super::Registry) {
    let remaining =
        registry
            .lock()
            .shutdown_deadline
            .map_or(PROCESS_GROUP_TERMINATION_GRACE, |deadline| {
                deadline
                    .saturating_duration_since(std::time::Instant::now())
                    .min(PROCESS_GROUP_TERMINATION_GRACE)
            });
    // SAFETY: wait on the retained handle, never a process reopened by PID.
    let wait = unsafe { WaitForSingleObject(child.as_raw_handle(), remaining.as_millis() as u32) };
    if result.is_err() || wait != WAIT_OBJECT_0 {
        registry.lock().unconfirmed += 1;
        tracing::warn!(
            pid = child.id(),
            ?result,
            wait,
            "process creation rollback unconfirmed"
        );
    }
}

fn pss(status: u32) -> io::Result<()> {
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    Ok(())
}

struct Snapshot(HPSS);
impl Drop for Snapshot {
    fn drop(&mut self) {
        // SAFETY: the snapshot belongs to the capturing process.
        unsafe {
            PssFreeSnapshot(GetCurrentProcess(), self.0);
        }
    }
}

struct Marker(HPSSWALK);
impl Drop for Marker {
    fn drop(&mut self) {
        // SAFETY: created with the default allocator, freed exactly once.
        unsafe {
            PssWalkMarkerFree(self.0);
        }
    }
}

fn ambiguous_thread() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "unverified process primary thread",
    )
}

// Stable std::process::Child does not expose the primary thread handle. Take a
// snapshot of only this suspended child. A global thread walk is both racy and
// proportional to the size of the host. Never resume by an unchecked TID.
fn resume_primary(child: &Child) -> io::Result<()> {
    // SAFETY: PSS receives live handles, correctly sized out-pointers and no
    // context buffers. Both PSS objects outlive the walk and are freed on errors.
    unsafe {
        let mut snapshot = null_mut();
        pss(PssCaptureSnapshot(
            child.as_raw_handle(),
            PSS_CAPTURE_THREADS,
            0,
            &mut snapshot,
        ))?;
        let snapshot = Snapshot(snapshot);
        let mut marker = null_mut();
        pss(PssWalkMarkerCreate(null(), &mut marker))?;
        let marker = Marker(marker);
        let next = |entry: &mut PSS_THREAD_ENTRY| {
            PssWalkSnapshot(
                snapshot.0,
                PSS_WALK_THREADS,
                marker.0,
                (entry as *mut PSS_THREAD_ENTRY).cast(),
                size_of::<PSS_THREAD_ENTRY>() as u32,
            )
        };
        let mut first: PSS_THREAD_ENTRY = zeroed();
        pss(next(&mut first))?;
        match next(&mut zeroed()) {
            ERROR_NO_MORE_ITEMS => {}
            ERROR_SUCCESS => return Err(ambiguous_thread()),
            error => return Err(io::Error::from_raw_os_error(error as i32)),
        }
        if first.ProcessId != child.id() || first.SuspendCount != 1 {
            return Err(ambiguous_thread());
        }
        let thread: HANDLE = OpenThread(
            THREAD_QUERY_LIMITED_INFORMATION | THREAD_SUSPEND_RESUME,
            0,
            first.ThreadId,
        );
        if thread.is_null() {
            return Err(io::Error::last_os_error());
        }
        let thread = OwnedHandle::from_raw_handle(thread);
        let handle = thread.as_raw_handle();
        let (mut created, mut exited, mut kernel, mut user) =
            (zeroed(), zeroed(), zeroed(), zeroed());
        checked(GetThreadTimes(
            handle,
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        ))?;
        if GetProcessIdOfThread(handle) != child.id()
            || created.dwHighDateTime != first.CreateTime.dwHighDateTime
            || created.dwLowDateTime != first.CreateTime.dwLowDateTime
        {
            return Err(ambiguous_thread());
        }
        #[cfg(test)]
        if super::lifecycle_tests::fail_before_resume() {
            return Err(ambiguous_thread());
        }
        match ResumeThread(handle) {
            1 => Ok(()),
            u32::MAX => Err(io::Error::last_os_error()),
            _ => Err(ambiguous_thread()),
        }
    }
}
