use anyhow::{anyhow, bail, Context, Result};
use goose::agents::extension::ExtensionConfig;
use serde::Deserialize;
use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct StreamableHttpExtensionFile {
    url: String,
    #[serde(default)]
    timeout: Option<u64>,
    #[serde(default)]
    header_files: HashMap<String, String>,
}

pub fn load_streamable_http_extension_file(path: &Path) -> Result<ExtensionConfig> {
    let descriptor_bytes = std::fs::read(path).with_context(|| {
        format!(
            "Failed to read Streamable HTTP extension file '{}'",
            path.display()
        )
    })?;
    let descriptor: StreamableHttpExtensionFile = serde_json::from_slice(&descriptor_bytes)
        .map_err(|error| {
            anyhow!(
                "Invalid Streamable HTTP extension file '{}': {error}",
                path.display()
            )
        })?;
    if descriptor.url.trim().is_empty() {
        bail!(
            "Streamable HTTP extension file '{}' is missing a url",
            path.display()
        );
    }

    let mut config = crate::session::CliSession::parse_streamable_http_extension(
        &descriptor.url,
        descriptor
            .timeout
            .unwrap_or(goose::config::DEFAULT_EXTENSION_TIMEOUT),
    );
    if descriptor.timeout.is_none() {
        if let ExtensionConfig::External(
            oi_kit_agent::extension::ExtensionConfig::StreamableHttp { timeout, .. },
        ) = &mut config
        {
            *timeout = None;
        }
    }
    let descriptor_dir = path.parent().unwrap_or_else(|| Path::new("."));

    let mut headers = HashMap::new();
    for (header, header_file) in descriptor.header_files {
        if header.trim().is_empty() {
            bail!(
                "Streamable HTTP extension file '{}' has an empty header name",
                path.display()
            );
        }
        if headers
            .keys()
            .any(|existing: &String| existing.eq_ignore_ascii_case(&header))
        {
            bail!(
                "Streamable HTTP extension file '{}' defines header '{header}' more than once",
                path.display()
            );
        }
        if header_file.trim().is_empty() {
            bail!("header file path for '{header}' is empty");
        }
        let resolved = resolve_header_path(descriptor_dir, &header_file);
        let value = read_header_file(&header, &resolved)?;
        headers.insert(header, value);
    }

    goose::agents::run_headers::hold_streamable_http_run_headers(
        &config.name(),
        &descriptor.url,
        headers,
    );
    Ok(config)
}

fn resolve_header_path(descriptor_dir: &Path, header_file: &str) -> PathBuf {
    let header_path = Path::new(header_file);
    if header_path.is_absolute() {
        header_path.to_path_buf()
    } else {
        descriptor_dir.join(header_path)
    }
}

fn read_header_file(header: &str, path: &Path) -> Result<String> {
    let mut file = open_header_file(header, path)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|_| anyhow!("header file for '{header}' could not be read"))?;
    let value = String::from_utf8(bytes)
        .map_err(|_| anyhow!("header file for '{header}' is not valid UTF-8"))?;
    normalize_header_value(header, &value)
}

fn normalize_header_value(header: &str, value: &str) -> Result<String> {
    let stripped = if let Some(without_crlf) = value.strip_suffix("\r\n") {
        without_crlf
    } else if let Some(without_lf) = value.strip_suffix('\n') {
        without_lf
    } else {
        value
    };
    if stripped.contains('\r') || stripped.contains('\n') {
        bail!("header file for '{header}' contains a line break");
    }
    Ok(stripped.to_string())
}

fn header_open_error(header: &str, error: &std::io::Error) -> anyhow::Error {
    if error.kind() == std::io::ErrorKind::NotFound {
        anyhow!("header file for '{header}' was not found")
    } else {
        anyhow!("header file for '{header}' could not be opened")
    }
}

#[cfg(unix)]
fn open_header_file(header: &str, path: &Path) -> Result<File> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .map_err(|error| {
            if error.raw_os_error() == Some(libc::ELOOP) {
                anyhow!("header file for '{header}' must not be a symlink")
            } else {
                header_open_error(header, &error)
            }
        })?;
    let metadata = file
        .metadata()
        .map_err(|_| anyhow!("header file for '{header}' could not be inspected"))?;
    if !metadata.is_file() {
        bail!("header file for '{header}' is not a regular file");
    }
    if metadata.uid() != unsafe { libc::geteuid() } {
        bail!("header file for '{header}' is not owned by the current user");
    }
    if metadata.mode() & 0o077 != 0 {
        bail!("header file for '{header}' is accessible by group or others");
    }
    Ok(file)
}

#[cfg(not(unix))]
fn open_header_file(header: &str, path: &Path) -> Result<File> {
    let file = File::open(path).map_err(|error| header_open_error(header, &error))?;
    let metadata = file
        .metadata()
        .map_err(|_| anyhow!("header file for '{header}' could not be inspected"))?;
    if !metadata.is_file() {
        bail!("header file for '{header}' is not a regular file");
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    const SECRET: &str = "Bearer super-secret-token-value";

    fn write_mode(path: &Path, contents: &str, mode: u32) {
        fs::write(path, contents).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        }
        #[cfg(not(unix))]
        {
            let _ = mode;
        }
    }

    fn write_descriptor(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, body).unwrap();
        path
    }

    fn error_mentions_header_without_secret(error: &anyhow::Error, header: &str) {
        let message = format!("{error:#}");
        assert!(
            message.contains(header),
            "error should name the header '{header}': {message}"
        );
        assert!(
            !message.contains(SECRET),
            "error leaked the header value: {message}"
        );
        assert!(
            !message.contains("super-secret-token-value"),
            "error leaked the header value: {message}"
        );
    }

    #[test]
    fn loads_relative_header_file_beside_descriptor_with_spaces() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path().join("desc dir");
        fs::create_dir(&dir).unwrap();
        write_mode(&dir.join("seat token"), SECRET, 0o600);
        let descriptor = write_descriptor(
            &dir,
            "extension file.json",
            r#"{
              "url": "http://127.0.0.1:9/mcp",
              "header_files": { "Authorization": "./seat token" }
            }"#,
        );

        let config = load_streamable_http_extension_file(&descriptor).unwrap();
        assert_eq!(config.name(), "127_0_0_1_9_mcp");
        let ExtensionConfig::External(oi_kit_agent::extension::ExtensionConfig::StreamableHttp {
            headers,
            uri,
            timeout,
            ..
        }) = config
        else {
            panic!("expected streamable http");
        };
        assert_eq!(uri, "http://127.0.0.1:9/mcp");
        assert_eq!(timeout, None);
        assert!(
            headers.is_empty(),
            "resolved header values must stay out of the extension config"
        );
    }

    #[test]
    fn accepts_optional_timeout() {
        let temp = TempDir::new().unwrap();
        let descriptor = write_descriptor(
            temp.path(),
            "ext.json",
            r#"{ "url": "http://127.0.0.1:9/mcp", "timeout": 12 }"#,
        );
        let config = load_streamable_http_extension_file(&descriptor).unwrap();
        let ExtensionConfig::External(oi_kit_agent::extension::ExtensionConfig::StreamableHttp {
            timeout,
            ..
        }) = config
        else {
            panic!("expected streamable http");
        };
        assert_eq!(timeout, Some(12));
    }

    #[test]
    fn accepts_single_trailing_lf_and_crlf() {
        let temp = TempDir::new().unwrap();
        write_mode(&temp.path().join("lf"), &format!("{SECRET}\n"), 0o600);
        write_mode(&temp.path().join("crlf"), &format!("{SECRET}\r\n"), 0o600);

        for file in ["lf", "crlf"] {
            let descriptor = write_descriptor(
                temp.path(),
                &format!("{file}.json"),
                &format!(
                    r#"{{ "url": "http://127.0.0.1:9/{file}", "header_files": {{ "Authorization": "./{file}" }} }}"#
                ),
            );
            load_streamable_http_extension_file(&descriptor).unwrap();
        }
    }

    #[test]
    fn rejects_embedded_line_breaks_without_leaking_value() {
        let temp = TempDir::new().unwrap();
        write_mode(
            &temp.path().join("broken"),
            &format!("{SECRET}\nsecond-line"),
            0o600,
        );
        let descriptor = write_descriptor(
            temp.path(),
            "ext.json",
            r#"{ "url": "http://127.0.0.1:9/mcp", "header_files": { "Authorization": "./broken" } }"#,
        );
        let error = load_streamable_http_extension_file(&descriptor).unwrap_err();
        error_mentions_header_without_secret(&error, "Authorization");
        assert!(error.to_string().contains("line break"));
    }

    #[test]
    fn rejects_missing_header_file_without_leaking_value() {
        let temp = TempDir::new().unwrap();
        let descriptor = write_descriptor(
            temp.path(),
            "ext.json",
            r#"{ "url": "http://127.0.0.1:9/mcp", "header_files": { "Authorization": "./missing" } }"#,
        );
        let error = load_streamable_http_extension_file(&descriptor).unwrap_err();
        error_mentions_header_without_secret(&error, "Authorization");
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_header_file() {
        let temp = TempDir::new().unwrap();
        let target = temp.path().join("target");
        write_mode(&target, SECRET, 0o600);
        std::os::unix::fs::symlink(&target, temp.path().join("link")).unwrap();
        let descriptor = write_descriptor(
            temp.path(),
            "ext.json",
            r#"{ "url": "http://127.0.0.1:9/mcp", "header_files": { "Authorization": "./link" } }"#,
        );
        let error = load_streamable_http_extension_file(&descriptor).unwrap_err();
        error_mentions_header_without_secret(&error, "Authorization");
    }

    #[cfg(unix)]
    #[test]
    fn rejects_directory_header_file() {
        let temp = TempDir::new().unwrap();
        fs::create_dir(temp.path().join("dir")).unwrap();
        let descriptor = write_descriptor(
            temp.path(),
            "ext.json",
            r#"{ "url": "http://127.0.0.1:9/mcp", "header_files": { "Authorization": "./dir" } }"#,
        );
        let error = load_streamable_http_extension_file(&descriptor).unwrap_err();
        error_mentions_header_without_secret(&error, "Authorization");
        assert!(error.to_string().contains("regular file"));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_group_readable_header_file() {
        let temp = TempDir::new().unwrap();
        write_mode(&temp.path().join("open"), SECRET, 0o640);
        let descriptor = write_descriptor(
            temp.path(),
            "ext.json",
            r#"{ "url": "http://127.0.0.1:9/mcp", "header_files": { "Authorization": "./open" } }"#,
        );
        let error = load_streamable_http_extension_file(&descriptor).unwrap_err();
        error_mentions_header_without_secret(&error, "Authorization");
        assert!(error.to_string().contains("group or others"));
    }

    #[test]
    fn rejects_unknown_descriptor_fields() {
        let temp = TempDir::new().unwrap();
        let descriptor = write_descriptor(
            temp.path(),
            "ext.json",
            r#"{ "url": "http://127.0.0.1:9/mcp", "headers": { "Authorization": "nope" } }"#,
        );
        let error = load_streamable_http_extension_file(&descriptor).unwrap_err();
        assert!(!error.to_string().contains(SECRET));
    }

    #[test]
    fn rejects_duplicate_header_names_that_differ_only_by_case() {
        let temp = TempDir::new().unwrap();
        write_mode(&temp.path().join("token-a"), SECRET, 0o600);
        write_mode(
            &temp.path().join("token-b"),
            "Bearer another-secret-token-value",
            0o600,
        );
        let descriptor = write_descriptor(
            temp.path(),
            "ext.json",
            r#"{
              "url": "http://127.0.0.1:9/mcp",
              "header_files": {
                "authorization": "./token-a",
                "Authorization": "./token-b"
              }
            }"#,
        );
        let error = load_streamable_http_extension_file(&descriptor).unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains("authorization") || message.contains("Authorization"),
            "error should name the duplicated header: {message}"
        );
        assert!(message.contains("more than once"));
        assert!(!message.contains(SECRET));
        assert!(!message.contains("another-secret-token-value"));
    }
}
