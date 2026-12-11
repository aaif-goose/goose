use process_wrap::tokio::{ChildWrapper, CommandWrap, CommandWrapper};
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::process::ExitStatus;
use std::time::Duration;

#[derive(Debug)]
pub(super) struct KillProbeGroup;

impl CommandWrapper for KillProbeGroup {
    fn wrap_child(
        &mut self,
        child: Box<dyn ChildWrapper>,
        _command: &CommandWrap,
    ) -> io::Result<Box<dyn ChildWrapper>> {
        let pid = child.id().expect("a freshly spawned probe has a PID");
        Ok(Box::new(ProbeChild {
            group: Some(ProcessGroup(pid as libc::pid_t)),
            child,
        }))
    }
}

#[derive(Debug)]
struct ProcessGroup(libc::pid_t);

impl ProcessGroup {
    fn leader_exited(&self) -> io::Result<bool> {
        // WNOWAIT leaves the leader's PID reserved until the group is cleaned up.
        // SAFETY: waitid writes to a valid siginfo_t for our own child.
        unsafe {
            let mut info = std::mem::zeroed::<libc::siginfo_t>();
            if libc::waitid(
                libc::P_PID,
                self.0 as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            ) == -1
            {
                return Err(io::Error::last_os_error());
            }
            Ok(info.si_pid() != 0)
        }
    }
}

impl Drop for ProcessGroup {
    fn drop(&mut self) {
        // SAFETY: the unreaped child owns the group created by configure_subprocess.
        unsafe { libc::killpg(self.0, libc::SIGKILL) };
    }
}

#[derive(Debug)]
struct ProbeChild {
    // Release the group before dropping the child, which can start reaping it.
    group: Option<ProcessGroup>,
    child: Box<dyn ChildWrapper>,
}

impl ChildWrapper for ProbeChild {
    fn inner(&self) -> &dyn ChildWrapper {
        self.child.as_ref()
    }

    fn inner_mut(&mut self) -> &mut dyn ChildWrapper {
        self.child.as_mut()
    }

    fn into_inner(mut self: Box<Self>) -> Box<dyn ChildWrapper> {
        drop(self.group.take());
        self.child
    }

    fn start_kill(&mut self) -> io::Result<()> {
        drop(self.group.take());
        self.child.start_kill()
    }

    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        if let Some(group) = &self.group {
            if !group.leader_exited()? {
                return Ok(None);
            }
            drop(self.group.take());
        }
        self.child.try_wait()
    }

    fn wait(&mut self) -> Pin<Box<dyn Future<Output = io::Result<ExitStatus>> + Send + '_>> {
        Box::pin(async {
            loop {
                if let Some(status) = self.try_wait()? {
                    return Ok(status);
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
    }
}
