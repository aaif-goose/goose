use super::{AcpConnection, ResultExt};
use crate::conversation::message::{Message, MessageContent};
use crate::session::SessionManager;
use agent_client_protocol::schema::v1::{ContentBlock, EmbeddedResourceResource};
use base64::{engine::general_purpose::STANDARD, Engine};
use rmcp::model::{Annotations, MetaObject, Role, TextContent};
use serde_json::json;

const MAX_BYTES: usize = 30 * 1024 * 1024;
const ATTACHMENT_URI: &str = "goose-attachment:///";

pub(super) async fn prepare_prompt(
    sessions: &SessionManager,
    session_id: &str,
    prompt: &[ContentBlock],
) -> Result<Message, agent_client_protocol::Error> {
    let invalid =
        |reason: &str| agent_client_protocol::Error::invalid_params().data(reason.to_owned());
    let mut files = prompt.iter().filter_map(|block| {
        let ContentBlock::Resource(resource) = block else {
            return None;
        };
        let EmbeddedResourceResource::BlobResourceContents(blob) = &resource.resource else {
            return None;
        };
        blob.uri
            .strip_prefix(ATTACHMENT_URI)
            .map(|name| (name, blob))
    });
    let message = AcpConnection::convert_acp_prompt_to_message(prompt);
    let Some((encoded, blob)) = files.next() else {
        return Ok(message);
    };
    if files.next().is_some() {
        return Err(invalid("Only one document per prompt is supported"));
    }
    // Built-in tools run inside the session container and cannot rely on
    // the server's private attachment directory being mounted there.
    if sessions
        .get_session(session_id, false)
        .await
        .internal_err()?
        .container
        .is_some()
    {
        return Err(invalid(
            "Document attachments are not supported in container sessions",
        ));
    }
    let (encoded, id, reuse) = match encoded.split_once('?') {
        Some((name, query)) => {
            let (action, token) = query
                .split_once('=')
                .ok_or_else(|| invalid("Missing document ID"))?;
            if !matches!(action, "id" | "ref") {
                return Err(invalid("Invalid document reference"));
            }
            (
                name,
                uuid::Uuid::parse_str(token).invalid_params_err()?,
                action == "ref",
            )
        }
        None => (encoded, uuid::Uuid::new_v4(), false),
    };
    let name = urlencoding::decode(encoded).invalid_params_err()?;
    if name.is_empty()
        || name.len() > 255
        || name == "."
        || name == ".."
        || name.contains(['/', '\\'])
        || name.chars().any(char::is_control)
    {
        return Err(invalid("Invalid attachment name"));
    }
    let mime = blob
        .mime_type
        .as_deref()
        .unwrap_or("application/octet-stream");
    if mime.len() > 255 || !mime.contains('/') || mime.chars().any(char::is_control) {
        return Err(invalid("Invalid attachment media type"));
    }
    // Bound the allocation before decoding. Only explicit Desktop resources enter this path.
    if blob.blob.len() > MAX_BYTES.div_ceil(3) * 4 {
        return Err(invalid("Attachment exceeds 30 MiB"));
    }
    let data = STANDARD.decode(&blob.blob).invalid_params_err()?;
    if data.len() > MAX_BYTES {
        return Err(invalid("Attachment exceeds 30 MiB"));
    }
    let path = if reuse {
        if !data.is_empty() {
            return Err(invalid("Document references cannot include bytes"));
        }
        sessions
            .storage()
            .resolve_attachment(session_id, id)
            .await
            .invalid_params_err()?
    } else {
        sessions
            .storage()
            .store_attachment(session_id, id, &data)
            .await
            .internal_err()?
    };
    let id = id.to_string();
    let mut label_meta = MetaObject::default();
    label_meta.0.insert(
        "goose/document".into(),
        json!({"id": id, "name": name, "mimeType": mime}),
    );
    let info = json!({"id":id, "name": name, "mimeType": mime, "path": path});
    let mut meta = MetaObject::default();
    meta.0.insert("goose/attachment".into(), info.clone());
    let label = TextContent::new(format!("\nAttached file: {name} ({mime})"))
        .with_meta(label_meta)
        .with_annotations(Annotations::default().with_audience(vec![Role::User]));
    let reference = TextContent::new(format!("\nUser attached file: {info}"))
        .with_meta(meta)
        .with_annotations(Annotations::default().with_audience(vec![Role::Assistant]));
    Ok(message
        .with_content(MessageContent::Text(label))
        .with_content(MessageContent::Text(reference)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::GooseMode, session::SessionType};
    use std::path::PathBuf;

    fn pdf(name: &str, data: &[u8]) -> ContentBlock {
        serde_json::from_value(json!({
            "type":"resource",
            "resource":{"uri":format!("{ATTACHMENT_URI}{name}"),"mimeType":"application/pdf","blob":STANDARD.encode(data)}
        })).unwrap()
    }

    async fn session(sessions: &SessionManager) -> String {
        sessions
            .create_session(
                PathBuf::from("."),
                "files".into(),
                SessionType::User,
                GooseMode::default(),
            )
            .await
            .unwrap()
            .id
    }

    fn file_path(message: &Message) -> PathBuf {
        let MessageContent::Text(reference) = message.content.last().unwrap() else {
            panic!("missing attachment")
        };
        let info = &reference.meta.as_ref().unwrap().0["goose/attachment"];
        assert_eq!(info["name"], "report 1.pdf");
        assert_eq!(info["mimeType"], "application/pdf");
        PathBuf::from(info["path"].as_str().unwrap())
    }

    #[tokio::test]
    async fn acp_attachment_survives_reload_and_is_deleted_with_its_session() {
        let root = tempfile::tempdir().unwrap();
        let sessions = SessionManager::new(root.path().to_owned());
        let id = session(&sessions).await;
        let other = session(&sessions).await;
        let bytes = b"%PDF-1.7\n\x00\xff";
        let block = pdf("report%201.pdf", bytes);
        let prompt = [
            ContentBlock::Text(agent_client_protocol::schema::v1::TextContent::new(
                "Explain",
            )),
            block,
        ];
        let msg = prepare_prompt(&sessions, &id, &prompt).await.unwrap();
        let path = file_path(&msg);
        assert!(path.starts_with(root.path()));
        assert!(!path.ends_with("report 1.pdf"));
        let visible = msg.user_visible_content().as_concat_text();
        assert!(visible.contains("report 1.pdf (application/pdf)"));
        assert!(!visible.contains(path.to_str().unwrap()));
        assert!(msg
            .agent_visible_content()
            .as_concat_text()
            .contains("Explain"));
        assert!(!serde_json::to_string(&msg)
            .unwrap()
            .contains(&STANDARD.encode(bytes)));
        sessions.add_message(&id, &msg).await.unwrap();
        let other_path = file_path(&prepare_prompt(&sessions, &other, &prompt).await.unwrap());
        assert_ne!(path.parent(), other_path.parent());
        drop(sessions);

        let sessions = SessionManager::new(root.path().to_owned());
        let loaded = sessions
            .get_session(&id, true)
            .await
            .unwrap()
            .conversation
            .unwrap();
        let restored = &loaded.messages()[0];
        assert_eq!(file_path(restored), path);
        let context = restored.agent_visible_content().as_concat_text();
        assert!(context.contains(&serde_json::to_string(&path).unwrap()));
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        sessions.delete_session(&id).await.unwrap();
        assert!(!path.parent().unwrap().exists());
        assert_eq!(std::fs::read(other_path).unwrap(), bytes);
        assert!(prepare_prompt(&sessions, &id, &prompt).await.is_err());
        assert!(!path.parent().unwrap().exists());
    }

    #[tokio::test]
    async fn container_session_rejects_documents_before_storage() {
        let root = tempfile::tempdir().unwrap();
        let sessions = SessionManager::new(root.path().to_owned());
        let id = session(&sessions).await;
        let existing = uuid::Uuid::new_v4();
        let upload = pdf(&format!("report.pdf?id={existing}"), b"report");
        prepare_prompt(&sessions, &id, &[upload]).await.unwrap();
        sessions
            .update(&id)
            .container(Some(crate::agents::Container::new("isolated")))
            .apply()
            .await
            .unwrap();

        let fresh = uuid::Uuid::new_v4();
        for resource in [
            pdf(&format!("report.pdf?id={fresh}"), b"new"),
            pdf(&format!("report.pdf?ref={existing}"), b""),
        ] {
            let error = prepare_prompt(&sessions, &id, &[resource])
                .await
                .expect_err("container must reject document");
            assert_eq!(
                error.data.unwrap(),
                "Document attachments are not supported in container sessions"
            );
        }
        assert!(sessions
            .storage()
            .resolve_attachment(&id, fresh)
            .await
            .is_err());
        let text = ContentBlock::Text(agent_client_protocol::schema::v1::TextContent::new("hello"));
        assert_eq!(
            prepare_prompt(&sessions, &id, &[text])
                .await
                .unwrap()
                .as_concat_text(),
            "hello"
        );
    }

    #[tokio::test]
    async fn acp_attachment_requires_one_explicit_resource() {
        let root = tempfile::tempdir().unwrap();
        let sessions = SessionManager::new(root.path().to_owned());
        let id = session(&sessions).await;
        let path = "/client/report.pdf";
        let pasted = ContentBlock::Text(agent_client_protocol::schema::v1::TextContent::new(path));
        let unrelated = serde_json::from_value(
            json!({"type":"resource","resource":{"uri":"file:///client/report.pdf","blob":"AA=="}}),
        )
        .unwrap();
        let msg = prepare_prompt(&sessions, &id, &[pasted, unrelated])
            .await
            .unwrap();
        assert_eq!(msg.as_concat_text(), path);
        assert!(!serde_json::to_string(&msg)
            .unwrap()
            .contains("goose/attachment"));
        let invalid = serde_json::from_value(json!({"type":"resource","resource":{"uri":"goose-attachment:///bad","blob":"!not-base64"}})).unwrap();
        for blocks in [
            vec![invalid],
            vec![pdf("..%2Fclient", b"a")],
            vec![pdf("a", b"1"), pdf("b", b"2")],
        ] {
            assert!(prepare_prompt(&sessions, &id, &blocks).await.is_err());
        }
    }

    #[tokio::test]
    async fn edits_and_forks_keep_only_session_local_files() {
        let root = tempfile::tempdir().unwrap();
        let sessions = SessionManager::new(root.path().to_owned());
        let source = session(&sessions).await;
        let token = uuid::Uuid::new_v4();
        let bytes = b"%PDF-1.7";
        let upload = [pdf(&format!("report%201.pdf?id={token}"), bytes)];
        let reference = [pdf(&format!("report%201.pdf?ref={token}"), b"")];
        let msg = prepare_prompt(&sessions, &source, &upload).await.unwrap();
        sessions.add_message(&source, &msg).await.unwrap();
        let conflict = [pdf(&format!("report%201.pdf?id={token}"), b"%PDF-1.6")];
        assert!(prepare_prompt(&sessions, &source, &conflict).await.is_err());
        assert_eq!(std::fs::read(file_path(&msg)).unwrap(), bytes);
        assert!(
            prepare_prompt(&sessions, &session(&sessions).await, &reference)
                .await
                .is_err()
        );
        let reply = Message::assistant().with_text("read").with_inference(
            crate::conversation::message::InferenceMetadata {
                provider: "claude-acp".into(),
                requested_model: "default".into(),
                resolved_model: None,
                provider_session_id: Some("native-source".into()),
            },
        );
        sessions.add_message(&source, &reply).await.unwrap();
        let fork = sessions.copy_session(&source, "fork".into()).await.unwrap();
        let transcript = fork.conversation.unwrap();
        assert_eq!(
            crate::agents::latest_provider_session_id(transcript.messages(), "claude-acp"),
            None
        );
        let original = sessions
            .get_session(&source, true)
            .await
            .unwrap()
            .conversation
            .unwrap();
        assert_eq!(
            crate::agents::latest_provider_session_id(original.messages(), "claude-acp"),
            Some("native-source")
        );
        let fork_path = file_path(&transcript.messages()[0]);
        assert_ne!(file_path(&msg), fork_path);
        sessions.truncate_conversation(&source, 0).await.unwrap();
        let edit = prepare_prompt(&sessions, &source, &reference)
            .await
            .unwrap();
        assert_eq!(file_path(&msg), file_path(&edit));
        sessions.delete_session(&source).await.unwrap();
        assert!(!file_path(&edit).exists());
        sessions.truncate_conversation(&fork.id, 0).await.unwrap();
        let fork_edit = prepare_prompt(&sessions, &fork.id, &reference)
            .await
            .unwrap();
        assert_eq!(file_path(&fork_edit), fork_path);
        assert_eq!(std::fs::read(fork_path).unwrap(), bytes);
    }

    #[tokio::test]
    async fn live_document_chunks_keep_the_label_but_not_the_server_path() {
        let root = tempfile::tempdir().unwrap();
        let sessions = SessionManager::new(root.path().to_owned());
        let id = uuid::Uuid::new_v4();
        let upload = [pdf(&format!("report%201.pdf?id={id}"), b"document")];
        let msg = prepare_prompt(&sessions, &session(&sessions).await, &upload)
            .await
            .unwrap();
        let chunks: Vec<_> = msg
            .content
            .iter()
            .filter_map(|content| match content {
                MessageContent::Text(text) => super::super::acp_message_text(text),
                _ => None,
            })
            .collect();
        assert_eq!(chunks.len(), 1);
        assert_eq!(
            chunks[0].text,
            "\nAttached file: report 1.pdf (application/pdf)"
        );
        let meta = chunks[0].meta.as_ref().unwrap();
        assert_eq!(meta.len(), 1);
        assert_eq!(
            meta["goose/document"],
            json!({"id": id.to_string(), "name": "report 1.pdf", "mimeType": "application/pdf"})
        );
    }

    #[tokio::test]
    async fn import_owns_its_document_and_foreign_transcripts_remain_forkable() {
        let root = tempfile::tempdir().unwrap();
        let sessions = SessionManager::new(root.path().to_owned());
        let source = session(&sessions).await;
        let id = uuid::Uuid::new_v4();
        let bytes = b"%PDF-1.7";
        let upload = [pdf(&format!("report%201.pdf?id={id}"), bytes)];
        let msg = prepare_prompt(&sessions, &source, &upload).await.unwrap();
        sessions.add_message(&source, &msg).await.unwrap();
        let export = sessions.export_session(&source).await.unwrap();
        assert!(!export.contains("attachments-"));
        assert!(!export.contains(&STANDARD.encode(bytes)));
        let changed = export.replace("sha256", "invalid");
        let unverified = sessions.import_session(&changed, None).await.unwrap();
        let reference = [pdf(&format!("report%201.pdf?ref={id}"), b"")];
        assert!(prepare_prompt(&sessions, &unverified.id, &reference)
            .await
            .is_err());
        let imported = sessions.import_session(&export, None).await.unwrap();
        let own = file_path(&imported.conversation.unwrap().messages()[0]);
        assert_ne!(own, file_path(&msg));
        sessions.delete_session(&source).await.unwrap();
        let edit = prepare_prompt(&sessions, &imported.id, &reference)
            .await
            .unwrap();
        assert_eq!(file_path(&edit), own);
        let fork = sessions
            .copy_session(&imported.id, "fork".into())
            .await
            .unwrap();
        let fork_path = file_path(&fork.conversation.unwrap().messages()[0]);
        sessions.delete_session(&imported.id).await.unwrap();
        assert_eq!(std::fs::read(fork_path).unwrap(), bytes);

        let missing = sessions.import_session(&export, None).await.unwrap();
        let duplicate = sessions
            .copy_session(&missing.id, "copy".into())
            .await
            .unwrap();
        let transcript = serde_json::to_string(&duplicate.conversation).unwrap();
        assert!(transcript.contains("file not included"));
        assert!(!transcript.contains("goose/document"));
        assert!(!transcript.contains("goose/attachment"));
        assert!(prepare_prompt(&sessions, &missing.id, &reference)
            .await
            .is_err());
    }

    #[tokio::test]
    async fn prompt_fallback_reuses_the_steered_document() {
        let root = tempfile::tempdir().unwrap();
        let sessions = SessionManager::new(root.path().to_owned());
        let id = session(&sessions).await;
        let token = uuid::Uuid::new_v4();
        let bytes = b"%PDF-1.7";
        let upload = [pdf(&format!("report%201.pdf?id={token}"), bytes)];
        let steer = prepare_prompt(&sessions, &id, &upload).await.unwrap();
        let fallback = prepare_prompt(&sessions, &id, &upload)
            .await
            .expect("prompt fallback should reuse an identical upload");
        let path = file_path(&fallback);
        assert_eq!(path, file_path(&steer));
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert_eq!(
            std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
            1
        );
    }

    #[tokio::test]
    async fn acp_attachment_limits_decoded_bytes() {
        let root = tempfile::tempdir().unwrap();
        let sessions = SessionManager::new(root.path().to_owned());
        let id = session(&sessions).await;
        let bytes = vec![0x5a; 30 * 1024 * 1024 + 1];
        let msg = prepare_prompt(&sessions, &id, &[pdf("report%201.pdf", &bytes[1..])])
            .await
            .unwrap();
        assert_eq!(std::fs::read(file_path(&msg)).unwrap(), &bytes[1..]);
        assert!(
            prepare_prompt(&sessions, &id, &[pdf("report%201.pdf", &bytes)])
                .await
                .is_err()
        );
    }
}
