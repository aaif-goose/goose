use std::ffi::{CString, OsStr};
use std::fs::File;
use std::io;
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::ptr;

use super::invalid_destination;

pub(super) struct WatchedFile {
    queue: OwnedFd,
    device: u64,
    inode: u64,
}

impl WatchedFile {
    pub(super) fn capture(directory: &File, name: &OsStr) -> io::Result<Self> {
        let name = CString::new(name.as_bytes())?;
        // SAFETY: kqueue has no pointer arguments and returns a new descriptor.
        let queue = unsafe { libc::kqueue() };
        if queue < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: successful kqueue returned an owned descriptor.
        let queue = unsafe { OwnedFd::from_raw_fd(queue) };
        // SAFETY: the queue is open and F_SETFD accepts an integer flag.
        if unsafe { libc::fcntl(queue.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(io::Error::last_os_error());
        }

        // Darwin requires read access for an event-only file open. Watching the parent
        // before reading the entry's identity also catches removal and inode reuse.
        let change = libc::kevent {
            ident: directory.as_raw_fd() as libc::uintptr_t,
            filter: libc::EVFILT_VNODE,
            flags: libc::EV_ADD | libc::EV_CLEAR,
            fflags: libc::NOTE_WRITE | libc::NOTE_DELETE | libc::NOTE_RENAME | libc::NOTE_REVOKE,
            data: 0,
            udata: ptr::null_mut(),
        };
        // SAFETY: change stays valid for this call and no output events are requested.
        if unsafe {
            libc::kevent(
                queue.as_raw_fd(),
                &change,
                1,
                ptr::null_mut(),
                0,
                ptr::null(),
            )
        } < 0
        {
            return Err(io::Error::last_os_error());
        }

        let mut stat = MaybeUninit::<libc::stat>::uninit();
        // SAFETY: name is NUL-terminated, directory is open, and stat is writable.
        if unsafe {
            libc::fstatat(
                directory.as_raw_fd(),
                name.as_ptr(),
                stat.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } < 0
        {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: successful fstatat initialized the result.
        let stat = unsafe { stat.assume_init() };
        if stat.st_mode & libc::S_IFMT != libc::S_IFREG {
            return Err(invalid_destination());
        }
        Ok(Self {
            queue,
            device: stat.st_dev as u64,
            inode: stat.st_ino,
        })
    }

    pub(super) fn matches(&self, file: &File) -> io::Result<bool> {
        let metadata = file.metadata()?;
        let timeout = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        let mut event = MaybeUninit::<libc::kevent>::uninit();
        // SAFETY: event can hold one result and the timeout is an initialized zero poll.
        let ready = unsafe {
            libc::kevent(
                self.queue.as_raw_fd(),
                ptr::null(),
                0,
                event.as_mut_ptr(),
                1,
                &timeout,
            )
        };
        if ready < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(ready == 0 && metadata.dev() == self.device && metadata.ino() == self.inode)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn rejects_identity_when_the_directory_changes_during_approval() -> anyhow::Result<()> {
        let fixture = tempfile::tempdir()?;
        let directory = File::open(fixture.path())?;
        let path = fixture.path().join("note");
        fs::write(&path, "original")?;
        let file = File::open(&path)?;
        let approval = WatchedFile::capture(&directory, OsStr::new("note"))?;
        assert!(approval.matches(&file)?);

        fs::rename(&path, fixture.path().join("moved"))?;
        assert!(!approval.matches(&file)?);
        Ok(())
    }
}
