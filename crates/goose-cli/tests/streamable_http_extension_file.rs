use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const TOKEN: &str = "Bearer fake-seat-token";
const SESSION_NAME: &str = "header-file-run";

#[derive(Clone, Default)]
struct CapturedRequests {
    inner: Arc<Mutex<Vec<CapturedRequest>>>,
}

#[derive(Clone, Debug)]
struct CapturedRequest {
    authorization: Option<String>,
}

impl CapturedRequests {
    fn push(&self, request: CapturedRequest) {
        self.inner.lock().unwrap().push(request);
    }

    fn snapshot(&self) -> Vec<CapturedRequest> {
        self.inner.lock().unwrap().clone()
    }
}

fn spawn_http_recorder(require_auth: bool) -> (String, CapturedRequests) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let captured = CapturedRequests::default();
    let captured_thread = captured.clone();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            handle_mcp_client(stream, require_auth, &captured_thread);
        }
    });
    (format!("http://{addr}/mcp"), captured)
}

fn handle_mcp_client(mut stream: TcpStream, require_auth: bool, captured: &CapturedRequests) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut buf = Vec::new();
    let mut tmp = [0u8; 1024];
    loop {
        match stream.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&tmp[..n]);
                if buf.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let request = String::from_utf8_lossy(&buf);
    let authorization = request.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("authorization")
            .then(|| value.trim().to_string())
    });
    captured.push(CapturedRequest {
        authorization: authorization.clone(),
    });

    let authorized = authorization.as_deref() == Some(TOKEN);
    let (status, body) = if require_auth && !authorized {
        ("401 Unauthorized", "unauthorized")
    } else {
        ("200 OK", "{}")
    };
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes());
}

fn spawn_openai_stub() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            handle_openai_client(stream);
        }
    });
    format!("http://{addr}")
}

fn handle_openai_client(mut stream: TcpStream) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut buf = Vec::new();
    let mut tmp = [0u8; 1024];
    loop {
        match stream.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&tmp[..n]);
                if let Some(header_end) = find_header_end(&buf) {
                    let headers = String::from_utf8_lossy(&buf[..header_end]);
                    let content_length = headers.lines().find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().ok())
                            .flatten()
                    });
                    if let Some(len) = content_length {
                        if buf.len() >= header_end + 4 + len {
                            break;
                        }
                    } else if buf.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                }
            }
            Err(_) => break,
        }
    }

    let request = String::from_utf8_lossy(&buf);
    let body = if request.starts_with("GET ") {
        r#"{"data":[{"id":"fake","object":"model"}]}"#.to_string()
    } else {
        concat!(
            "data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"OK\"},\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n"
        )
        .to_string()
    };
    let content_type = if request.starts_with("GET ") {
        "application/json"
    } else {
        "text/event-stream"
    };
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes());
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|window| window == b"\r\n\r\n")
}

fn write_secret_file(path: &Path, contents: &str) {
    fs::write(path, contents).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }
}

fn goose_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_goose"))
}

fn goose_command(path_root: &Path, openai_host: &str) -> Command {
    let mut command = Command::new(goose_bin());
    command
        .env("GOOSE_PATH_ROOT", path_root)
        .env("GOOSE_DISABLE_KEYRING", "1")
        .env("GOOSE_MODE", "auto")
        .env("OPENAI_API_KEY", "fake-openai-no-keyring")
        .env("OPENAI_HOST", openai_host)
        .env("OPENAI_BASE_PATH", "v1/chat/completions")
        .env_remove("GOOSE_PROVIDER")
        .env_remove("GOOSE_MODEL")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

fn wait_for_request(captured: &CapturedRequests, timeout: Duration) -> CapturedRequest {
    let start = Instant::now();
    loop {
        if let Some(request) = captured.snapshot().into_iter().next() {
            return request;
        }
        if start.elapsed() > timeout {
            panic!("timed out waiting for MCP request");
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn read_tree(root: &Path) -> String {
    let mut out = String::new();
    if !root.exists() {
        return out;
    }
    let mut stack = vec![root.to_path_buf()];
    while let Some(path) = stack.pop() {
        if path.is_dir() {
            if let Ok(entries) = fs::read_dir(&path) {
                for entry in entries.flatten() {
                    stack.push(entry.path());
                }
            }
        } else if let Ok(contents) = fs::read_to_string(&path) {
            out.push_str(&contents);
            out.push('\n');
        }
    }
    out
}

fn assert_secret_absent(haystack: &str, label: &str) {
    assert!(
        !haystack.contains(TOKEN) && !haystack.contains("fake-seat-token"),
        "{label} contained the token"
    );
    assert!(
        !haystack.contains("header_files"),
        "{label} contained a header_files reference"
    );
}

#[test]
fn file_backed_header_is_sent_only_to_the_designated_server() {
    let temp = tempfile::tempdir().unwrap();
    let path_root = temp.path().join("goose root");
    fs::create_dir_all(&path_root).unwrap();
    let descriptor_dir = temp.path().join("desc dir");
    fs::create_dir_all(&descriptor_dir).unwrap();

    let (auth_url, auth_requests) = spawn_http_recorder(true);
    let (open_url, open_requests) = spawn_http_recorder(false);
    let openai_host = spawn_openai_stub();

    let token_path = descriptor_dir.join("seat token");
    write_secret_file(&token_path, &format!("{TOKEN}\n"));
    let descriptor_path = descriptor_dir.join("extension file.json");
    fs::write(
        &descriptor_path,
        format!(
            r#"{{
              "url": "{auth_url}",
              "header_files": {{ "Authorization": "./seat token" }}
            }}"#
        ),
    )
    .unwrap();

    let env_dump = temp.path().join("child-env.txt");
    let dump_script = temp.path().join("dump-env.py");
    fs::write(
        &dump_script,
        format!(
            "import os, pathlib\npathlib.Path(r'{}').write_text('\\n'.join(f'{{k}}={{v}}' for k,v in os.environ.items()))\n",
            env_dump.display()
        ),
    )
    .unwrap();

    let child = goose_command(&path_root, &openai_host)
        .args([
            "run",
            "--no-profile",
            "--name",
            SESSION_NAME,
            "--provider",
            "openai",
            "--model",
            "fake",
            "--with-streamable-http-extension-file",
            descriptor_path.to_str().unwrap(),
            "--with-streamable-http-extension",
            &open_url,
            "--with-extension",
            &format!("python3 {}", dump_script.display()),
            "-t",
            "Reply OK",
        ])
        .spawn()
        .unwrap();

    #[cfg(target_os = "linux")]
    {
        let cmdline_path = format!("/proc/{}/cmdline", child.id());
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(10) {
            if let Ok(cmdline) = fs::read(&cmdline_path) {
                let cmdline = String::from_utf8_lossy(&cmdline);
                assert_secret_absent(&cmdline, "argv");
                if cmdline.contains("with-streamable-http-extension-file") {
                    break;
                }
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    let auth_request = wait_for_request(&auth_requests, Duration::from_secs(30));
    let open_request = wait_for_request(&open_requests, Duration::from_secs(30));
    assert_eq!(auth_request.authorization.as_deref(), Some(TOKEN));
    assert_eq!(open_request.authorization, None);

    let output = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_secret_absent(&stdout, "stdout");
    assert_secret_absent(&stderr, "stderr");

    if env_dump.exists() {
        assert_secret_absent(&fs::read_to_string(&env_dump).unwrap(), "child environment");
    }

    let persisted = read_tree(&path_root);
    assert_secret_absent(&persisted, "persistent goose state");

    let export = goose_command(&path_root, &openai_host)
        .args([
            "session",
            "export",
            "--name",
            SESSION_NAME,
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    let exported = String::from_utf8_lossy(&export.stdout);
    assert!(
        export.status.success(),
        "session export failed: {}",
        String::from_utf8_lossy(&export.stderr)
    );
    assert_secret_absent(&exported, "exported session");
    assert!(
        exported.contains(&auth_url),
        "exported session should still name the extension URL"
    );

    let resume_auth = CapturedRequests::default();
    // The original recorder keeps listening; clear by using a fresh server URL
    // already stored in the session. Resume reconnects to the saved URL.
    let _ = resume_auth;
    let before_resume = auth_requests.snapshot().len();
    let resume = goose_command(&path_root, &openai_host)
        .args([
            "run",
            "--resume",
            "--name",
            SESSION_NAME,
            "--provider",
            "openai",
            "--model",
            "fake",
            "-t",
            "Reply OK",
        ])
        .output()
        .unwrap();
    assert_secret_absent(&String::from_utf8_lossy(&resume.stdout), "resume stdout");
    assert_secret_absent(&String::from_utf8_lossy(&resume.stderr), "resume stderr");

    let start = Instant::now();
    while auth_requests.snapshot().len() <= before_resume
        && start.elapsed() < Duration::from_secs(20)
    {
        thread::sleep(Duration::from_millis(50));
    }
    let resumed = auth_requests.snapshot();
    assert!(
        resumed.len() > before_resume,
        "resume should reconnect to the saved Streamable HTTP extension"
    );
    assert!(
        resumed[before_resume..]
            .iter()
            .all(|request| request.authorization.is_none()),
        "resume without the descriptor must not retain the credential: {resumed:?}"
    );
}

#[cfg(unix)]
#[test]
fn rejected_header_file_errors_name_the_header_without_the_secret() {
    let temp = tempfile::tempdir().unwrap();
    let path_root = temp.path().join("goose");
    fs::create_dir_all(&path_root).unwrap();
    let openai_host = spawn_openai_stub();
    let token_path = temp.path().join("seat-token");
    write_secret_file(&token_path, TOKEN);
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&token_path, fs::Permissions::from_mode(0o644)).unwrap();
    let descriptor_path = temp.path().join("ext.json");
    fs::write(
        &descriptor_path,
        r#"{ "url": "http://127.0.0.1:9/mcp", "header_files": { "Authorization": "./seat-token" } }"#,
    )
    .unwrap();

    let output = goose_command(&path_root, &openai_host)
        .args([
            "run",
            "--no-profile",
            "--no-session",
            "--provider",
            "openai",
            "--model",
            "fake",
            "--with-streamable-http-extension-file",
            descriptor_path.to_str().unwrap(),
            "-t",
            "Reply OK",
        ])
        .output()
        .unwrap();
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !output.status.success(),
        "rejected header file should fail the run: {combined}"
    );
    assert!(
        combined.contains("Authorization"),
        "error should name the header: {combined}"
    );
    assert_secret_absent(&combined, "rejection output");
}
