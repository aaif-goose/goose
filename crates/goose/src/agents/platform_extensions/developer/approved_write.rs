use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use rmcp::model::{CallToolResult, JsonObject};

use crate::skills::supporting_files::{
    open_absolute_directory, open_child_file_for_write, open_child_file_identity,
    open_or_create_child_directory,
};

use super::edit::{resolve_path, FileWriteParams};
use super::shell::shell_working_dir;
use super::{visible_text, DeveloperClient};

#[cfg(target_os = "macos")]
mod macos;

pub(crate) const EXPIRED_WRITE_APPROVAL: &str =
    "The approved write destination can no longer be verified. No file was written. Request fresh approval.";
const CHANGED_DURING_WRITE: &str =
    "The file changed while it was being written. No file was written.";

#[derive(Debug)]
pub(crate) struct SandboxRefusal(String);

impl std::fmt::Display for SandboxRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SandboxRefusal {}

impl SandboxRefusal {
    pub(crate) fn find(error: &anyhow::Error) -> Option<&Self> {
        error.downcast_ref::<io::Error>().and_then(Self::in_io)
    }

    pub(super) fn in_io(error: &io::Error) -> Option<&Self> {
        error
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<Self>())
    }
}

/// A write destination pinned by handle. Approved writes capture it before asking;
/// with a sandbox, the `write` and `edit` tools capture it just before writing, so a path
/// swapped for a symlink in between can't redirect the write onto a protected file.
pub(crate) struct ApprovedWrite {
    path: PathBuf,
    ancestor: PathBuf,
    directory: fs::File,
    existing_file: Option<ApprovedFile>,
}

enum ApprovedFile {
    Open(fs::File),
    #[cfg(target_os = "macos")]
    Watched(macos::WatchedFile),
}

impl ApprovedFile {
    fn capture(directory: &fs::File, name: &std::ffi::OsStr) -> io::Result<Self> {
        match open_child_file_identity(directory, name) {
            Ok(file) if file.metadata()?.is_file() => Ok(Self::Open(file)),
            Ok(_) => Err(invalid_destination()),
            #[cfg(target_os = "macos")]
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                macos::WatchedFile::capture(directory, name).map(Self::Watched)
            }
            Err(error) => Err(error),
        }
    }

    fn matches(&self, file: &fs::File) -> io::Result<bool> {
        match self {
            Self::Open(approved) => same_file(file, approved),
            #[cfg(target_os = "macos")]
            Self::Watched(approved) => approved.matches(file),
        }
    }
}

impl ApprovedWrite {
    pub(crate) fn capture(path: &str, working_dir: Option<&Path>) -> io::Result<Self> {
        let destination = resolve_destination(path, working_dir)?;
        // Refused before anyone is asked to approve it.
        if let Some(refusal) = sandbox_write_refusal(&destination.path, working_dir) {
            return Err(io::Error::other(SandboxRefusal(refusal)));
        }
        let directory = open_absolute_directory(&destination.ancestor)?;
        let existing_file = if destination.exists {
            let name = destination
                .path
                .file_name()
                .ok_or_else(invalid_destination)?;
            Some(ApprovedFile::capture(&directory, name)?)
        } else {
            None
        };
        Ok(Self {
            path: destination.path,
            ancestor: destination.ancestor,
            directory,
            existing_file,
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn call(
        &self,
        arguments: Option<JsonObject>,
        working_dir: Option<&Path>,
    ) -> CallToolResult {
        let params = match DeveloperClient::parse_args::<FileWriteParams>(arguments) {
            Ok(params) => params,
            Err(error) => return CallToolResult::error(vec![visible_text(error)]),
        };
        let path = self.path.display();
        match self.write(&params.path, working_dir, params.content.as_bytes()) {
            Ok(created) => {
                let action = if created { "Created" } else { "Wrote" };
                let line_count = params.content.lines().count();
                CallToolResult::success(vec![visible_text(format!(
                    "{action} {path} ({line_count} lines)"
                ))])
            }
            Err(error) => CallToolResult::error(vec![visible_text(format!(
                "Failed to write {path}: {error}"
            ))]),
        }
    }

    fn write(&self, path: &str, working_dir: Option<&Path>, content: &[u8]) -> io::Result<bool> {
        self.write_checked(path, working_dir, content, |_| {
            io::Error::other(EXPIRED_WRITE_APPROVAL)
        })
    }

    /// Writes without an approval; fails if the destination changed since `capture`. A
    /// destination that can't be written keeps its own error, so the model doesn't retry it.
    pub(super) fn write_now(
        &self,
        path: &str,
        working_dir: Option<&Path>,
        content: &[u8],
    ) -> io::Result<()> {
        self.write_checked(path, working_dir, content, |cause| match cause {
            Some(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::PermissionDenied
                        | io::ErrorKind::ReadOnlyFilesystem
                        | io::ErrorKind::ExecutableFileBusy
                        | io::ErrorKind::StorageFull
                ) =>
            {
                error
            }
            _ => io::Error::other(CHANGED_DURING_WRITE),
        })
        .map(|_| ())
    }

    fn write_checked(
        &self,
        path: &str,
        working_dir: Option<&Path>,
        content: &[u8],
        stale: fn(Option<io::Error>) -> io::Error,
    ) -> io::Result<bool> {
        let changed = || stale(None);
        let destination = resolve_destination(path, working_dir).map_err(|_| changed())?;
        if destination.path != self.path || destination.exists != self.existing_file.is_some() {
            return Err(changed());
        }
        // The sandbox settings can change between the approval and the write.
        if let Some(refusal) = sandbox_write_refusal(&self.path, working_dir) {
            return Err(io::Error::other(refusal));
        }

        let current = open_absolute_directory(&self.ancestor).map_err(|_| changed())?;
        if !same_file(&current, &self.directory).map_err(|_| changed())? {
            return Err(changed());
        }

        let relative = self
            .path
            .strip_prefix(&self.ancestor)
            .map_err(|_| changed())?;
        let name = relative.file_name().ok_or_else(changed)?;
        if let Some(approved_file) = &self.existing_file {
            let mut file = open_child_file_for_write(&current, name, false)
                .map_err(|error| stale(Some(error)))?;
            if !file.metadata()?.is_file()
                || !approved_file.matches(&file).map_err(|_| changed())?
            {
                return Err(changed());
            }
            file.set_len(0)?;
            file.write_all(content)?;
            return Ok(false);
        }

        let mut directory = current;
        for component in relative.parent().into_iter().flat_map(Path::components) {
            directory = open_or_create_child_directory(&directory, component.as_os_str())
                .map_err(|error| stale(Some(error)))?;
        }
        let mut file = open_child_file_for_write(&directory, name, true).map_err(|error| {
            if error.kind() == io::ErrorKind::AlreadyExists {
                changed()
            } else {
                error
            }
        })?;
        file.write_all(content)?;
        Ok(true)
    }
}

/// The shell and the file tools resolve the protected paths from the same directory.
fn sandbox_write_refusal(path: &Path, working_dir: Option<&Path>) -> Option<String> {
    crate::sandbox::file_write_refusal(path, &shell_working_dir(working_dir))
}

struct Destination {
    path: PathBuf,
    ancestor: PathBuf,
    exists: bool,
}

fn resolve_destination(path: &str, working_dir: Option<&Path>) -> io::Result<Destination> {
    let final_component = path
        .as_bytes()
        .rsplit(|byte| std::path::is_separator(char::from(*byte)))
        .next()
        .unwrap_or_default();
    if matches!(final_component, b"" | b"." | b"..") {
        return Err(invalid_destination());
    }

    let path = resolve_path(path, working_dir);
    let mut prefix = path.as_path();
    let mut missing = Vec::new();
    loop {
        match fs::canonicalize(prefix) {
            Ok(resolved) if missing.is_empty() => {
                let ancestor = resolved
                    .parent()
                    .ok_or_else(invalid_destination)?
                    .to_path_buf();
                return Ok(Destination {
                    path: resolved,
                    ancestor,
                    exists: true,
                });
            }
            Ok(ancestor) => {
                let path = missing
                    .iter()
                    .rev()
                    .fold(ancestor.clone(), |path, name| path.join(name));
                return Ok(Destination {
                    path,
                    ancestor,
                    exists: false,
                });
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                match fs::symlink_metadata(prefix) {
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                    Ok(_) => return Err(invalid_destination()),
                }
                missing.push(prefix.file_name().ok_or_else(invalid_destination)?);
                prefix = prefix.parent().ok_or_else(invalid_destination)?;
            }
            Err(error) => return Err(error),
        }
    }
}

fn invalid_destination() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "write destination must resolve to a regular file",
    )
}

#[cfg(unix)]
fn same_file(left: &fs::File, right: &fs::File) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;

    let left = left.metadata()?;
    let right = right.metadata()?;
    Ok((left.dev(), left.ino()) == (right.dev(), right.ino()))
}

#[cfg(windows)]
fn same_file(left: &fs::File, right: &fs::File) -> io::Result<bool> {
    use std::mem::size_of;
    use std::os::windows::io::AsRawHandle;
    use winapi::um::fileapi::FILE_ID_INFO;
    use winapi::um::minwinbase::FileIdInfo;
    use winapi::um::winbase::GetFileInformationByHandleEx;

    fn identity(file: &fs::File) -> io::Result<(u64, [u8; 16])> {
        // SAFETY: FILE_ID_INFO is plain data, and the handle and output buffer remain valid.
        unsafe {
            let mut info: FILE_ID_INFO = std::mem::zeroed();
            if GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileIdInfo,
                (&mut info as *mut FILE_ID_INFO).cast(),
                size_of::<FILE_ID_INFO>() as u32,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok((info.VolumeSerialNumber, info.FileId.Identifier))
        }
    }

    Ok(identity(left)? == identity(right)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approved_write_rejects_a_missing_directory_path() {
        let dir = tempfile::tempdir().unwrap();
        for path in ["reports/", "reports/."] {
            assert!(matches!(
                ApprovedWrite::capture(path, Some(dir.path())),
                Err(error) if error.kind() == io::ErrorKind::InvalidInput
            ));
            assert!(!dir.path().join("reports").exists());
        }
    }

    #[cfg(unix)]
    #[test]
    fn approved_write_keeps_pending_scripts_executable() -> anyhow::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        use std::process::Command;

        let dir = tempfile::tempdir()?;
        let path = dir.path().join("script");
        let content = "#!/bin/sh\nexit 0\n";
        fs::write(&path, content)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;

        let approval = ApprovedWrite::capture("script", Some(dir.path()))?;
        match approval.existing_file.as_ref().unwrap() {
            ApprovedFile::Open(file) => assert!(file.set_len(0).is_err()),
            #[cfg(target_os = "macos")]
            ApprovedFile::Watched(_) => panic!("readable file should use a non-writing handle"),
        }
        assert!(Command::new(&path).status()?.success());
        assert_eq!(fs::read_to_string(&path)?, content);
        assert!(!approval.write("script", Some(dir.path()), b"approved")?);
        assert_eq!(fs::read(&path)?, b"approved");
        Ok(())
    }

    #[test]
    fn approved_write_creates_missing_parents() {
        let dir = tempfile::tempdir().unwrap();
        let path = "first/second/note.txt";
        let approval = ApprovedWrite::capture(path, Some(dir.path())).unwrap();
        assert!(!dir.path().join("first").exists());

        assert!(approval.write(path, Some(dir.path()), b"approved").unwrap());
        assert_eq!(fs::read(dir.path().join(path)).unwrap(), b"approved");
    }

    #[test]
    fn approved_create_refuses_file_that_appeared_after_approval() {
        let dir = tempfile::tempdir().unwrap();
        let path = "note.txt";
        let approval = ApprovedWrite::capture(path, Some(dir.path())).unwrap();
        fs::write(dir.path().join(path), b"unapproved").unwrap();

        let error = approval
            .write(path, Some(dir.path()), b"approved")
            .unwrap_err();
        assert_eq!(error.to_string(), EXPIRED_WRITE_APPROVAL);
        assert_eq!(fs::read(dir.path().join(path)).unwrap(), b"unapproved");
    }

    #[test]
    fn approved_overwrite_refuses_a_replacement_at_the_same_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = "note.txt";
        let original = dir.path().join(path);
        let moved = dir.path().join("original.txt");
        fs::write(&original, b"original").unwrap();
        let approval = ApprovedWrite::capture(path, Some(dir.path())).unwrap();
        fs::rename(&original, &moved).unwrap();
        fs::write(&original, b"replacement").unwrap();

        let error = approval
            .write(path, Some(dir.path()), b"approved")
            .unwrap_err();
        assert_eq!(error.to_string(), EXPIRED_WRITE_APPROVAL);
        assert_eq!(fs::read(moved).unwrap(), b"original");
        assert_eq!(fs::read(original).unwrap(), b"replacement");
    }

    #[cfg(unix)]
    #[test]
    fn write_refuses_a_symlink_swapped_in_after_capture() {
        let dir = tempfile::tempdir().unwrap();
        let protected = dir.path().join("protected");
        let path = "note.txt";
        let original = dir.path().join(path);
        fs::write(&protected, b"protected").unwrap();
        fs::write(&original, b"original").unwrap();
        let pinned = ApprovedWrite::capture(path, Some(dir.path())).unwrap();
        fs::remove_file(&original).unwrap();
        std::os::unix::fs::symlink(&protected, &original).unwrap();

        let error = pinned
            .write_now(path, Some(dir.path()), b"redirected")
            .unwrap_err();
        assert_eq!(error.to_string(), CHANGED_DURING_WRITE);
        assert_eq!(fs::read(&protected).unwrap(), b"protected");
    }

    #[cfg(unix)]
    #[test]
    fn create_refuses_a_symlink_that_appeared_after_capture() {
        let dir = tempfile::tempdir().unwrap();
        let protected = dir.path().join("protected");
        let path = "new.txt";
        fs::write(&protected, b"protected").unwrap();
        let pinned = ApprovedWrite::capture(path, Some(dir.path())).unwrap();
        std::os::unix::fs::symlink(&protected, dir.path().join(path)).unwrap();

        assert!(pinned
            .write_now(path, Some(dir.path()), b"redirected")
            .is_err());
        assert_eq!(fs::read(&protected).unwrap(), b"protected");
    }

    #[cfg(unix)]
    #[test]
    fn write_now_reports_why_the_destination_cannot_be_written() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("readonly.txt");
        fs::write(&file, b"original").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o444)).unwrap();
        let locked = dir.path().join("locked");
        fs::create_dir(&locked).unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
        // Root writes to it anyway.
        if fs::OpenOptions::new().write(true).open(&file).is_ok() {
            return;
        }

        for path in ["readonly.txt", "locked/new/note.txt"] {
            let error = ApprovedWrite::capture(path, Some(dir.path()))
                .unwrap()
                .write_now(path, Some(dir.path()), b"changed")
                .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{path}");
        }
        assert_eq!(fs::read(&file).unwrap(), b"original");
    }

    #[test]
    fn approved_create_refuses_a_replacement_parent_at_the_same_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = "parent/note.txt";
        let parent = dir.path().join("parent");
        let moved = dir.path().join("original-parent");
        fs::create_dir(&parent).unwrap();
        let approval = ApprovedWrite::capture(path, Some(dir.path())).unwrap();
        fs::rename(&parent, &moved).unwrap();
        fs::create_dir(&parent).unwrap();

        let error = approval
            .write(path, Some(dir.path()), b"approved")
            .unwrap_err();
        assert_eq!(error.to_string(), EXPIRED_WRITE_APPROVAL);
        assert!(!parent.join("note.txt").exists());
        assert!(!moved.join("note.txt").exists());
    }
}
