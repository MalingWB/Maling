//! Cleanup contract for supervised, deadline-bound host operations. Other callers
//! keep ManagedProcessGroup's synchronous completion semantics.
use super::{ManagedProcessGroup, ProcessCommand};
use std::io;

pub(crate) struct DeadlineGroup {
    group: ManagedProcessGroup,
    #[cfg(unix)]
    drained: bool,
    #[cfg(unix)]
    reaper: unix::Reservation,
}

impl DeadlineGroup {
    pub(crate) fn spawn(command: &mut ProcessCommand) -> io::Result<Self> {
        #[cfg(unix)]
        let reaper = unix::Reservation::acquire()?;
        Ok(Self {
            group: ManagedProcessGroup::spawn(command)?,
            #[cfg(unix)]
            drained: false,
            #[cfg(unix)]
            reaper,
        })
    }
    #[cfg(windows)]
    pub(crate) fn request_termination(&mut self) -> io::Result<()> {
        self.group.child_mut()?.kill()
    }

    pub(crate) fn try_wait(&mut self) -> io::Result<Option<std::process::ExitStatus>> {
        let status = self.group.try_wait()?;
        #[cfg(unix)]
        {
            self.drained = status.is_some();
        }
        Ok(status)
    }
}
impl Drop for DeadlineGroup {
    fn drop(&mut self) {
        #[cfg(unix)]
        if !self.drained {
            self.group.unregister();
        }
        #[cfg(windows)]
        self.group.unregister();
        if let Some(mut child) = self.group.child.take() {
            // The Windows kill-on-close Job owns the tree. Never wait on its
            // completion port here: an outstanding pipe is not an acknowledgement.
            #[cfg(windows)]
            let _ = child.kill();
            // Once the whole Unix group was reaped its numeric PGID is reusable.
            #[cfg(unix)]
            if !self.drained {
                let _ = child.kill();
            }
            #[cfg(unix)]
            self.reaper.reap(child.into_inner());
        }
    }
}

#[cfg(unix)]
mod unix {
    use std::{
        io,
        process::Child,
        sync::{
            OnceLock,
            atomic::{AtomicUsize, Ordering},
            mpsc,
        },
        thread,
        time::Duration,
    };
    // Reserve before spawning: even a child stuck in uninterruptible kernel I/O
    // cannot cause an unbounded queue, leak zombies, or block a caller on wait().
    const CAPACITY: usize = 64;
    static USED: AtomicUsize = AtomicUsize::new(0);
    static REAPER: OnceLock<io::Result<mpsc::SyncSender<Child>>> = OnceLock::new();
    pub(super) struct Reservation {
        sender: &'static mpsc::SyncSender<Child>,
        handed_off: bool,
    }
    impl Reservation {
        pub fn acquire() -> io::Result<Self> {
            let sender = REAPER
                .get_or_init(|| {
                    let (tx, rx) = mpsc::sync_channel::<Child>(CAPACITY);
                    thread::Builder::new()
                        .name("dependency-reap".into())
                        .spawn(move || {
                            let mut pending: Vec<Child> = Vec::new();
                            loop {
                                if pending.is_empty() {
                                    let Ok(child) = rx.recv() else { break };
                                    pending.push(child);
                                } else if let Ok(child) =
                                    rx.recv_timeout(Duration::from_millis(100))
                                {
                                    pending.push(child);
                                }
                                pending.retain_mut(|child| match child.try_wait() {
                                    Ok(Some(_)) => {
                                        USED.fetch_sub(1, Ordering::Release);
                                        false
                                    }
                                    Err(e) if e.raw_os_error() == Some(libc::ECHILD) => {
                                        USED.fetch_sub(1, Ordering::Release);
                                        false
                                    }
                                    _ => true,
                                });
                            }
                        })?;
                    Ok(tx)
                })
                .as_ref()
                .map_err(|e| io::Error::from(e.kind()))?;
            if USED.fetch_add(1, Ordering::AcqRel) >= CAPACITY {
                USED.fetch_sub(1, Ordering::Release);
                return Err(io::ErrorKind::WouldBlock.into());
            }
            Ok(Self {
                sender,
                handed_off: false,
            })
        }
        pub fn reap(&mut self, mut child: Child) {
            if !matches!(child.try_wait(), Ok(Some(_))) {
                // At most CAPACITY-1 other reserved children can be queued.
                self.handed_off = self.sender.try_send(child).is_ok();
            }
        }
    }
    impl Drop for Reservation {
        fn drop(&mut self) {
            if !self.handed_off {
                USED.fetch_sub(1, Ordering::Release);
            }
        }
    }
}
