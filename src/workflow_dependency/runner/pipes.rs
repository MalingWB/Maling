//! Nonblocking handles for the synchronous dependency supervisor. Do not wait for
//! EOF or a free write buffer without returning control to cancellation/the deadline.
use std::io::{self, Read, Write};
use std::{
    fs::File,
    process::{Command, Stdio},
};

// A blocking Windows handle and an OVERLAPPED handle cannot be interchanged:
// create our own synchronous handles before spawn and give only the child ends
// to Command. All host-side reads have exactly one consumer.
#[cfg(windows)]
fn pair() -> io::Result<(File, File)> {
    use std::{os::windows::io::FromRawHandle, ptr};
    let (mut read, mut write) = (ptr::null_mut(), ptr::null_mut());
    // SAFETY: CreatePipe fills both out parameters on success. Each handle is
    // owned by exactly one File. Command handles stdio inheritance at spawn.
    unsafe {
        if windows_sys::Win32::System::Pipes::CreatePipe(&mut read, &mut write, ptr::null(), 0) == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok((File::from_raw_handle(read), File::from_raw_handle(write)))
    }
}
#[cfg(unix)]
fn pair() -> io::Result<(File, File)> {
    use std::os::fd::OwnedFd;
    let (read, write) = io::pipe()?;
    Ok((OwnedFd::from(read).into(), OwnedFd::from(write).into()))
}

pub(super) fn stdio(command: &mut Command, duplex: bool) -> io::Result<(File, Option<File>)> {
    let (output, write) = pair()?;
    let input = if duplex {
        let (read, input) = pair()?;
        command.stdin(read);
        Some(input)
    } else {
        command.stdin(Stdio::null());
        None
    };
    configure(&output, input.as_ref())?;
    command.stdout(write).stderr(Stdio::null());
    Ok((output, input))
}

#[cfg(unix)]
fn nonblocking(pipe: &impl std::os::fd::AsFd) -> io::Result<()> {
    use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
    fcntl_setfl(pipe, fcntl_getfl(pipe)? | OFlags::NONBLOCK)?;
    Ok(())
}

pub(super) fn configure(output: &File, input: Option<&File>) -> io::Result<()> {
    #[cfg(unix)]
    {
        nonblocking(output)?;
        if let Some(input) = input {
            nonblocking(input)?;
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::Pipes::{PIPE_NOWAIT, SetNamedPipeHandleState};
        let _ = output; // Windows reads use PeekNamedPipe instead of changing the read handle.
        if let Some(input) = input {
            // SAFETY: the pipe handle and the input mode outlive this synchronous call.
            if unsafe {
                SetNamedPipeHandleState(
                    input.as_raw_handle(),
                    &PIPE_NOWAIT,
                    std::ptr::null(),
                    std::ptr::null(),
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
        }
    }
    Ok(())
}

pub(super) fn read(output: &mut File, buf: &mut [u8]) -> io::Result<usize> {
    #[cfg(windows)]
    {
        use std::{os::windows::io::AsRawHandle, ptr};
        let mut available = 0;
        // SAFETY: output is the only reader; no other consumer can drain the measured bytes.
        let ok = unsafe {
            windows_sys::Win32::System::Pipes::PeekNamedPipe(
                output.as_raw_handle(),
                ptr::null_mut(),
                0,
                ptr::null_mut(),
                &mut available,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            let e = io::Error::last_os_error();
            return if e.kind() == io::ErrorKind::BrokenPipe {
                Ok(0)
            } else {
                Err(e)
            };
        }
        if available == 0 && !buf.is_empty() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let len = buf.len().min(available as usize);
        output.read(&mut buf[..len])
    }
    #[cfg(unix)]
    {
        output.read(buf)
    }
}

pub(super) fn write(input: &mut File, buf: &[u8]) -> io::Result<usize> {
    match input.write(buf) {
        Ok(0) if !buf.is_empty() => Err(io::ErrorKind::WouldBlock.into()),
        r => r,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::mpsc,
        thread,
        time::{Duration, Instant},
    };

    #[test]
    fn inherited_endpoints_cannot_block_read_or_write_until_eof() {
        let (mut out, out_w) = pair().unwrap();
        let (in_r, mut input) = pair().unwrap();
        let (release, wait) = mpsc::channel::<()>();
        thread::scope(|scope| {
            // Keep the opposite endpoints alive without consuming or producing
            // bytes. The watchdog bounds this test even on a blocking regression.
            scope.spawn(move || {
                let _ = wait.recv_timeout(Duration::from_secs(3));
                drop((out_w, in_r));
            });
            let started = Instant::now();
            configure(&out, Some(&input)).unwrap();
            assert_eq!(
                read(&mut out, &mut [0; 1]).unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            );
            let payload = [0; 4096];
            loop {
                match write(&mut input, &payload) {
                    Ok(n) => assert!(n > 0),
                    Err(e) => {
                        assert_eq!(e.kind(), io::ErrorKind::WouldBlock);
                        break;
                    }
                }
            }
            assert!(started.elapsed() < Duration::from_secs(2));
            drop(release);
        });
    }
}
