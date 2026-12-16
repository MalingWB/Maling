//! Standalone Windows capability probe. Run verify-job-at-creation.ps1.
//! Deliberately exercises CreateProcessW directly because stable Command
//! cannot set the extended attributes. No app settings or target PIDs are used.
use std::io;
use std::mem::{size_of, size_of_val, zeroed};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};
use windows_sys::Win32::{
    Foundation::{HANDLE, WAIT_OBJECT_0},
    System::{JobObjects::*, Threading::*},
};

const BUDGET: Duration = Duration::from_secs(3);
const MARKER: &str = "child-ran";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Case {
    InvalidJob,
    CloseBeforeResume,
    Normal,
}

fn check(ok: i32) {
    assert_ne!(ok, 0, "{}", io::Error::last_os_error());
}

unsafe fn own(handle: HANDLE) -> OwnedHandle {
    assert!(!handle.is_null(), "{}", io::Error::last_os_error());
    // SAFETY: each handle is freshly created and transferred only once.
    unsafe { OwnedHandle::from_raw_handle(handle.cast()) }
}

unsafe fn active(job: HANDLE) -> u32 {
    // SAFETY: the Job remains open while the OS fills the sized output.
    unsafe {
        let mut stats: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = zeroed();
        check(QueryInformationJobObject(
            job,
            JobObjectBasicAccountingInformation,
            (&mut stats as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
            size_of_val(&stats) as u32,
            null_mut(),
        ));
        stats.ActiveProcesses
    }
}

fn probe(case: Case) {
    // SAFETY: all input buffers outlive CreateProcessW. The created Job
    // has a single non-inheritable handle. The only child is this fixture.
    unsafe {
        let job = CreateJobObjectW(null_mut(), null());
        let owner = own(job);
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        check(SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&mut limits as *mut JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            size_of_val(&limits) as u32,
        ));

        let mut size = 0;
        InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut size);
        assert_ne!(size, 0);
        let mut data = vec![0usize; size.div_ceil(size_of::<usize>())];
        let list = data.as_mut_ptr().cast();
        check(InitializeProcThreadAttributeList(list, 1, 0, &mut size));
        let mut jobs = [if case == Case::InvalidJob {
            null_mut()
        } else {
            job
        }];
        check(UpdateProcThreadAttribute(
            list,
            0,
            PROC_THREAD_ATTRIBUTE_JOB_LIST as usize,
            jobs.as_mut_ptr().cast(),
            size_of_val(&jobs),
            null_mut(),
            null_mut(),
        ));
        let mut startup: STARTUPINFOEXW = zeroed();
        startup.StartupInfo.cb = size_of_val(&startup) as u32;
        startup.lpAttributeList = list;
        let mut child: PROCESS_INFORMATION = zeroed();
        let exe = std::env::current_exe()
            .unwrap()
            .as_os_str()
            .encode_wide()
            .chain([0])
            .collect::<Vec<_>>();
        let mut args = "job_at_creation.exe --child\0"
            .encode_utf16()
            .collect::<Vec<_>>();
        let created = CreateProcessW(
            exe.as_ptr(),
            args.as_mut_ptr(),
            null_mut(),
            null_mut(),
            0,
            CREATE_NO_WINDOW | EXTENDED_STARTUPINFO_PRESENT | CREATE_SUSPENDED,
            null_mut(),
            null(),
            &mut startup.StartupInfo,
            &mut child,
        );
        let error = io::Error::last_os_error();
        DeleteProcThreadAttributeList(list);
        if created == 0 {
            assert_eq!(case, Case::InvalidJob, "{error}");
            assert_eq!(error.raw_os_error(), Some(6)); // ERROR_INVALID_HANDLE
            assert!(child.hProcess.is_null() && child.hThread.is_null());
            assert!(!std::path::Path::new(MARKER).exists());
            println!("{case:?} error={error} process=null thread=null");
            return;
        }
        let _process = own(child.hProcess);
        let _thread = own(child.hThread);
        let mut member = 0;
        if IsProcessInJob(child.hProcess, job, &mut member) == 0 || member == 0 {
            // The only permitted cleanup for an escaped fixture uses the
            // process handle returned by this exact creation, never a PID.
            check(TerminateProcess(child.hProcess, 1));
            assert_eq!(
                WaitForSingleObject(child.hProcess, BUDGET.as_millis() as u32),
                WAIT_OBJECT_0
            );
            panic!("fixture escaped its Job");
        }
        assert_eq!(active(job), 1);
        assert_ne!(case, Case::InvalidJob);
        let start = Instant::now();
        let mut job_owner = Some(owner);
        if case == Case::Normal {
            assert_eq!(ResumeThread(child.hThread), 1);
        } else {
            // Simulate loss of the host's final handle before any child code.
            drop(job_owner.take());
        }
        assert_eq!(
            WaitForSingleObject(child.hProcess, BUDGET.as_millis() as u32),
            WAIT_OBJECT_0
        );
        let leader = start.elapsed();
        let mut code = 0;
        check(GetExitCodeProcess(child.hProcess, &mut code));
        let ran = std::path::Path::new(MARKER).exists();
        assert_eq!(ran, case == Case::Normal);
        if job_owner.is_some() {
            assert_eq!(code, 0);
            while active(job) != 0 {
                assert!(start.elapsed() < BUDGET, "Job still active");
                std::thread::sleep(Duration::from_millis(1));
            }
            println!("{case:?} active=0 tree={:?}", start.elapsed());
        }
        println!("{case:?} in_job={member} before=1 wait={leader:?} exit={code} ran={ran}");
    }
}

fn main() {
    let cwd = std::env::current_dir().unwrap();
    assert!(
        cwd.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("gold-band-job-probe-")
    );
    if std::env::args().nth(1).as_deref() == Some("--child") {
        std::fs::File::create_new(MARKER).unwrap();
        return;
    }
    probe(Case::InvalidJob);
    probe(Case::CloseBeforeResume);
    probe(Case::Normal);
}
