use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use sha2::{Digest, Sha256};
use uuid::Uuid;

pub const READ_ATTACHMENT_TOOL_NAME: &str = "read_attachment";
pub const ATTACHMENT_ID_PARAM: &str = "attachment_id";

#[derive(Debug)]
pub struct SessionAttachment {
    pub id: String,
    pub name: String,
    pub path: PathBuf,
    sha256: Vec<u8>,
    size: u64,
}

#[derive(Debug)]
pub struct AttachmentRead {
    pub name: String,
    pub path: PathBuf,
    pub text: String,
    pub offset: usize,
    pub total_chars: usize,
    pub truncated: bool,
}

#[derive(Debug)]
pub enum AttachmentError {
    Unknown,
    Changed,
    NotRegularFile,
    NotText,
    Released,
    Cancelled,
    Io(io::Error),
}

impl fmt::Display for AttachmentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown => write!(f, "unknown attachment for this session"),
            Self::Changed => write!(
                f,
                "the attached file changed since it was attached; re-attach it to grant access to the new contents"
            ),
            Self::NotRegularFile => write!(f, "attachment path is not a regular file"),
            Self::NotText => write!(f, "attachment is not UTF-8 text"),
            Self::Released => write!(
                f,
                "the session was released before the attachment could be registered"
            ),
            Self::Cancelled => write!(f, "the attachment scan was cancelled"),
            Self::Io(error) => write!(f, "attachment I/O error: {error}"),
        }
    }
}

impl std::error::Error for AttachmentError {}

impl From<io::Error> for AttachmentError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Session-scoped grants for files the user explicitly attached to a prompt.
///
/// Each grant is bound to the session that issued it and to the canonical path and
/// SHA-256 digest captured at attach time. Reads verify both before returning contents,
/// so replacing or redirecting the file cannot silently grant access to new contents.
#[derive(Default)]
struct AttachmentStore {
    sessions: HashMap<String, HashMap<String, Arc<SessionAttachment>>>,
    generations: HashMap<String, u64>,
}

#[derive(Default)]
pub struct SessionAttachments {
    store: Mutex<AttachmentStore>,
}

impl SessionAttachments {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn attach(
        &self,
        session_id: &str,
        name: &str,
        path: &Path,
    ) -> Result<Arc<SessionAttachment>, AttachmentError> {
        self.attach_cancellable(session_id, name, path, &|| false)
    }

    pub fn attach_cancellable(
        &self,
        session_id: &str,
        name: &str,
        path: &Path,
        is_cancelled: &dyn Fn() -> bool,
    ) -> Result<Arc<SessionAttachment>, AttachmentError> {
        let generation = self.generation(session_id);
        let canonical = fs::canonicalize(path)?;
        let (sha256, size) = digest_file(&canonical, is_cancelled)?;
        let id = format!("att_{}", Uuid::new_v4().simple());
        let display_name = if name.trim().is_empty() {
            canonical
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| canonical.display().to_string())
        } else {
            name.to_string()
        };
        let grant = Arc::new(SessionAttachment {
            id,
            name: display_name,
            path: canonical,
            sha256,
            size,
        });
        self.register(session_id, generation, grant)
    }

    fn generation(&self, session_id: &str) -> u64 {
        self.store
            .lock()
            .expect("session attachments poisoned")
            .generations
            .get(session_id)
            .copied()
            .unwrap_or(0)
    }

    fn register(
        &self,
        session_id: &str,
        generation: u64,
        grant: Arc<SessionAttachment>,
    ) -> Result<Arc<SessionAttachment>, AttachmentError> {
        let mut store = self.store.lock().expect("session attachments poisoned");
        if store.generations.get(session_id).copied().unwrap_or(0) != generation {
            return Err(AttachmentError::Released);
        }
        store
            .sessions
            .entry(session_id.to_string())
            .or_default()
            .insert(grant.id.clone(), Arc::clone(&grant));
        Ok(grant)
    }

    pub fn contains(&self, session_id: &str, attachment_id: &str) -> bool {
        self.store
            .lock()
            .expect("session attachments poisoned")
            .sessions
            .get(session_id)
            .is_some_and(|session| session.contains_key(attachment_id))
    }

    pub fn get(&self, session_id: &str, attachment_id: &str) -> Option<Arc<SessionAttachment>> {
        self.store
            .lock()
            .expect("session attachments poisoned")
            .sessions
            .get(session_id)
            .and_then(|session| session.get(attachment_id))
            .cloned()
    }

    pub fn clear_session(&self, session_id: &str) {
        let mut store = self.store.lock().expect("session attachments poisoned");
        store.sessions.remove(session_id);
        *store.generations.entry(session_id.to_string()).or_insert(0) += 1;
    }

    pub fn read(
        &self,
        session_id: &str,
        attachment_id: &str,
        offset: usize,
        limit: usize,
    ) -> Result<AttachmentRead, AttachmentError> {
        let grant = self
            .get(session_id, attachment_id)
            .ok_or(AttachmentError::Unknown)?;
        let current = fs::canonicalize(&grant.path).map_err(|_| AttachmentError::Changed)?;
        if current != grant.path {
            return Err(AttachmentError::Changed);
        }
        let mut file = open_for_read(&grant.path)?;
        if !file.metadata()?.is_file() {
            return Err(AttachmentError::NotRegularFile);
        }

        let mut hasher = Sha256::new();
        let mut buffer = [0u8; 64 * 1024];
        let mut pending = Vec::new();
        let mut text = String::new();
        let mut char_index = 0usize;
        let mut total_bytes = 0u64;
        loop {
            let read = file.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            total_bytes += read as u64;
            hasher.update(&buffer[..read]);
            pending.extend_from_slice(&buffer[..read]);
            decode_available(
                &mut pending,
                false,
                &mut text,
                &mut char_index,
                offset,
                limit,
            )?;
        }
        decode_available(
            &mut pending,
            true,
            &mut text,
            &mut char_index,
            offset,
            limit,
        )?;
        if !pending.is_empty() {
            return Err(AttachmentError::NotText);
        }

        let digest = hasher.finalize();
        if total_bytes != grant.size || digest[..] != grant.sha256[..] {
            return Err(AttachmentError::Changed);
        }

        let returned = text.chars().count();
        let truncated = char_index > offset.saturating_add(returned);
        Ok(AttachmentRead {
            name: grant.name.clone(),
            path: grant.path.clone(),
            text,
            offset,
            total_chars: char_index,
            truncated,
        })
    }
}

fn digest_file(
    path: &Path,
    is_cancelled: &dyn Fn() -> bool,
) -> Result<(Vec<u8>, u64), AttachmentError> {
    let mut file = open_for_read(path)?;
    if !file.metadata()?.is_file() {
        return Err(AttachmentError::NotRegularFile);
    }
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut size = 0u64;
    loop {
        if is_cancelled() {
            return Err(AttachmentError::Cancelled);
        }
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        size += read as u64;
        hasher.update(&buffer[..read]);
    }
    Ok((hasher.finalize().to_vec(), size))
}

#[cfg(unix)]
fn open_for_read(path: &Path) -> io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;

    fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
}

#[cfg(not(unix))]
fn open_for_read(path: &Path) -> io::Result<fs::File> {
    fs::File::open(path)
}

fn decode_available(
    pending: &mut Vec<u8>,
    eof: bool,
    out: &mut String,
    char_index: &mut usize,
    offset: usize,
    limit: usize,
) -> Result<(), AttachmentError> {
    match std::str::from_utf8(pending) {
        Ok(valid) => {
            push_chars(out, valid, char_index, offset, limit);
            pending.clear();
            Ok(())
        }
        Err(error) => {
            let valid_len = error.valid_up_to();
            if valid_len > 0 {
                let valid = std::str::from_utf8(&pending[..valid_len])
                    .expect("prefix reported valid by from_utf8");
                push_chars(out, valid, char_index, offset, limit);
            }
            match error.error_len() {
                Some(_) => Err(AttachmentError::NotText),
                None => {
                    pending.drain(..valid_len);
                    if eof {
                        Err(AttachmentError::NotText)
                    } else {
                        Ok(())
                    }
                }
            }
        }
    }
}

fn push_chars(out: &mut String, chunk: &str, char_index: &mut usize, offset: usize, limit: usize) {
    let count = chunk.chars().count();
    let start = *char_index;
    let end = start.saturating_add(count);
    let window_end = offset.saturating_add(limit);
    if end > offset && start < window_end {
        let from = offset.saturating_sub(start);
        let to = window_end.saturating_sub(start).min(count);
        if from < to {
            out.extend(chunk.chars().skip(from).take(to - from));
        }
    }
    *char_index = end;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attach_temp(
        attachments: &SessionAttachments,
        session: &str,
        name: &str,
        content: &str,
    ) -> (tempfile::TempDir, Arc<SessionAttachment>) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        fs::write(&path, content).unwrap();
        let grant = attachments.attach(session, name, &path).unwrap();
        (dir, grant)
    }

    #[test]
    fn attached_file_reads_within_its_session() {
        let attachments = SessionAttachments::new();
        let (_dir, grant) = attach_temp(&attachments, "session-a", "notes.txt", "hello attached");

        assert!(attachments.contains("session-a", &grant.id));
        let read = attachments.read("session-a", &grant.id, 0, 1024).unwrap();
        assert_eq!(read.text, "hello attached");
        assert_eq!(read.total_chars, 14);
        assert!(!read.truncated);
    }

    #[test]
    fn attachment_id_does_not_resolve_in_another_session() {
        let attachments = SessionAttachments::new();
        let (_dir, grant) = attach_temp(&attachments, "session-a", "notes.txt", "session a secret");

        assert!(!attachments.contains("session-b", &grant.id));
        let error = attachments
            .read("session-b", &grant.id, 0, 1024)
            .unwrap_err();
        assert!(matches!(error, AttachmentError::Unknown));
    }

    #[test]
    fn clearing_a_session_expires_its_attachments() {
        let attachments = SessionAttachments::new();
        let (_dir, grant) = attach_temp(&attachments, "session-a", "notes.txt", "expiring");

        attachments.clear_session("session-a");

        assert!(!attachments.contains("session-a", &grant.id));
        assert!(matches!(
            attachments
                .read("session-a", &grant.id, 0, 1024)
                .unwrap_err(),
            AttachmentError::Unknown
        ));
    }

    #[test]
    fn releasing_a_session_blocks_a_pending_attachment_registration() {
        let attachments = SessionAttachments::new();
        let (_dir, grant) = attach_temp(&attachments, "session-a", "notes.txt", "pending grant");

        let generation = attachments.generation("session-a");
        attachments.clear_session("session-a");
        let error = attachments
            .register("session-a", generation, Arc::clone(&grant))
            .unwrap_err();

        assert!(matches!(error, AttachmentError::Released));
        assert!(!attachments.contains("session-a", &grant.id));
    }

    #[test]
    fn a_cancelled_scan_registers_nothing() {
        let attachments = SessionAttachments::new();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.txt");
        fs::write(&path, "cancelled scan").unwrap();

        let error = attachments
            .attach_cancellable("session-a", "notes.txt", &path, &|| true)
            .unwrap_err();

        assert!(matches!(error, AttachmentError::Cancelled));
        assert!(attachments.generation("session-a") == 0);
    }

    #[test]
    fn replacing_the_file_refuses_new_contents() {
        let attachments = SessionAttachments::new();
        let (dir, grant) = attach_temp(&attachments, "session-a", "notes.txt", "original contents");
        let path = dir.path().join("notes.txt");
        let replacement = dir.path().join("replacement.txt");
        fs::write(&replacement, "different secret").unwrap();
        fs::rename(&replacement, &path).unwrap();

        let error = attachments
            .read("session-a", &grant.id, 0, 1024)
            .unwrap_err();
        assert!(matches!(error, AttachmentError::Changed));
    }

    #[test]
    fn rewriting_the_file_in_place_refuses_new_contents() {
        let attachments = SessionAttachments::new();
        let (dir, grant) = attach_temp(&attachments, "session-a", "notes.txt", "original contents");
        fs::write(dir.path().join("notes.txt"), "different secret").unwrap();

        let error = attachments
            .read("session-a", &grant.id, 0, 1024)
            .unwrap_err();
        assert!(matches!(error, AttachmentError::Changed));
    }

    #[cfg(unix)]
    #[test]
    fn redirecting_the_path_to_another_file_refuses_new_contents() {
        let attachments = SessionAttachments::new();
        let (dir, grant) = attach_temp(&attachments, "session-a", "notes.txt", "original contents");
        let path = dir.path().join("notes.txt");
        let secret = dir.path().join("secret.txt");
        fs::write(&secret, "different secret").unwrap();
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&secret, &path).unwrap();

        let error = attachments
            .read("session-a", &grant.id, 0, 1024)
            .unwrap_err();
        assert!(matches!(error, AttachmentError::Changed));
    }

    #[test]
    fn offset_and_limit_page_through_text() {
        let attachments = SessionAttachments::new();
        let (_dir, grant) = attach_temp(&attachments, "session-a", "notes.txt", "héllo wörld");

        let read = attachments.read("session-a", &grant.id, 2, 4).unwrap();
        assert_eq!(read.text, "llo ");
        assert_eq!(read.total_chars, 11);
        assert!(read.truncated);

        let tail = attachments.read("session-a", &grant.id, 8, 10).unwrap();
        assert_eq!(tail.text, "rld");
        assert!(!tail.truncated);
    }

    #[test]
    fn binary_attachments_are_not_returned_as_text() {
        let attachments = SessionAttachments::new();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("image.bin");
        fs::write(&path, [0xff, 0xfe, 0xfd]).unwrap();
        let grant = attachments.attach("session-a", "image.bin", &path).unwrap();

        let error = attachments
            .read("session-a", &grant.id, 0, 1024)
            .unwrap_err();
        assert!(matches!(error, AttachmentError::NotText));
    }

    #[test]
    fn attaching_rejects_directories() {
        let attachments = SessionAttachments::new();
        let dir = tempfile::tempdir().unwrap();

        let error = attachments
            .attach("session-a", "dir", dir.path())
            .unwrap_err();
        assert!(matches!(error, AttachmentError::NotRegularFile));
    }

    #[cfg(unix)]
    #[test]
    fn attaching_a_fifo_does_not_block() {
        let attachments = SessionAttachments::new();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pipe");
        let c_path = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);

        let error = attachments.attach("session-a", "pipe", &path).unwrap_err();
        assert!(matches!(error, AttachmentError::NotRegularFile));
    }
}
