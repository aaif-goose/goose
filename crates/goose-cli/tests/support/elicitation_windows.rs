use super::{collect_elicitation_input, collect_pending_input, discard_pending_input};
use goose::action_required_manager::{ActionRequiredManager, ElicitationOutcome};
use rmcp::model::ElicitationAction;
use serde_json::json;
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, IsTerminal, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::ptr::null_mut;
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};
use test_case::test_case;
use tokio_util::sync::CancellationToken;
use winapi::um::consoleapi::GetConsoleMode;
use winapi::um::handleapi::INVALID_HANDLE_VALUE;
use winapi::um::namedpipeapi::CreateNamedPipeW;
use winapi::um::processenv::{GetStdHandle, SetStdHandle};
use winapi::um::winbase::{
    CREATE_NEW_CONSOLE, DETACHED_PROCESS, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_INBOUND,
    PIPE_TYPE_BYTE, STD_INPUT_HANDLE,
};
use winapi::um::wincon::{WriteConsoleInputW, INPUT_RECORD, KEY_EVENT};
use winapi::um::winuser::{VK_PACKET, VK_RETURN};

const CHILD_MODE: &str = "GOOSE_ELICITATION_WINDOWS_PIPE_TEST";
const REDIRECTED_CONSOLE_CHILD: &str = "GOOSE_ELICITATION_REDIRECTED_CONSOLE_TEST";
const DUMMY_ANSWER: &str = "dummy-redirected-form-answer";
const TIMEOUT: Duration = Duration::from_secs(10);

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn child_test_command(test: &str) -> Command {
    let (_, module) = module_path!().split_once("::").unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.args(["--exact", &format!("{module}::{test}"), "--nocapture"]);
    command
}

fn terminal_pipe(overlapped: bool) -> (File, File) {
    let name = format!(
        r"\\.\pipe\msys-goose-{}-{overlapped}-pty0-from-master-nat",
        std::process::id()
    );
    let mode = PIPE_ACCESS_INBOUND | if overlapped { FILE_FLAG_OVERLAPPED } else { 0 };
    let wide_name: Vec<u16> = name.encode_utf16().chain([0]).collect();
    let handle = unsafe {
        CreateNamedPipeW(
            wide_name.as_ptr(),
            mode,
            PIPE_TYPE_BYTE,
            1,
            0,
            4096,
            0,
            null_mut(),
        )
    };
    assert_ne!(
        handle,
        INVALID_HANDLE_VALUE,
        "{}",
        io::Error::last_os_error()
    );
    let reader = unsafe { File::from_raw_handle(handle.cast()) };
    let writer = OpenOptions::new().write(true).open(name).unwrap();
    assert!(reader.is_terminal());
    (reader, writer)
}

#[test]
fn pipe_terminal_child() {
    if std::env::var_os(CHILD_MODE).is_none() {
        return;
    }
    let stdin = io::stdin();
    assert!(stdin.is_terminal());
    let mut mode = 0;
    assert_eq!(
        unsafe { GetConsoleMode(stdin.as_raw_handle().cast(), &mut mode) },
        0
    );
    assert!(File::open("CONIN$").is_err());

    let schema = json!({
        "properties": {"answer": {"type": "string"}},
        "required": ["answer"]
    });
    let collect = |cancel: &CancellationToken| {
        collect_elicitation_input("Calendar", "", &schema, cancel, false).unwrap()
    };
    let first = collect(&CancellationToken::new());
    assert_eq!(first.action, ElicitationAction::Accept);
    assert_eq!(first.user_data["answer"], json!("café"));

    discard_pending_input().unwrap();
    let cancel = CancellationToken::new();
    let cancel_task = {
        let cancel = cancel.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(150));
            cancel.cancel();
        })
    };
    let cancelled = collect(&cancel);
    cancel_task.join().unwrap();
    assert_eq!(cancelled.action, ElicitationAction::Cancel);
    assert!(cancelled.user_data.is_empty());

    println!("READY_FOR_FRESH_INPUT");
    let fresh = collect(&CancellationToken::new());
    assert_eq!(fresh.action, ElicitationAction::Accept);
    assert_eq!(fresh.user_data["answer"], json!("fresh"));
}

#[test_case(false; "synchronous")]
#[test_case(true; "overlapped")]
fn pipe_terminal_preserves_free_text_and_clears_cancelled_input(overlapped: bool) {
    let (reader, mut writer) = terminal_pipe(overlapped);
    writer
        .write_all("café\r\nstale response\r\n".as_bytes())
        .unwrap();
    let mut child = ChildGuard(
        child_test_command("pipe_terminal_child")
            .env(CHILD_MODE, "1")
            .creation_flags(DETACHED_PROCESS)
            .stdin(reader)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let output = child.0.stdout.take().unwrap();
    let (ready, wait_for_ready) = mpsc::channel();
    let read_output = thread::spawn(move || {
        for line in BufReader::new(output).lines() {
            let line = line.unwrap();
            if line.contains("READY_FOR_FRESH_INPUT") {
                let _ = ready.send(());
            }
        }
    });
    wait_for_ready.recv_timeout(TIMEOUT).unwrap();
    writer.write_all(b"fresh\r\n").unwrap();

    assert!(wait_for_child(&mut child).success());
    read_output.join().unwrap();
}

fn wait_for_child(child: &mut ChildGuard) -> ExitStatus {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            return status;
        }
        assert!(Instant::now() < deadline, "form test child did not exit");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn native_console_form_delivers_answer_without_echoing_to_redirected_output() {
    let mut child = ChildGuard(
        child_test_command("redirected_console_child")
            .env(REDIRECTED_CONSOLE_CHILD, "1")
            .creation_flags(CREATE_NEW_CONSOLE)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let status = wait_for_child(&mut child);

    let mut stdout = String::new();
    child
        .0
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut stdout)
        .unwrap();
    let mut stderr = String::new();
    child
        .0
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(status.success(), "{status}\n{stdout}\n{stderr}");
    assert!(stdout.contains("Requested by: Calendar"), "{stdout}");
    assert!(stdout.contains("FORM_RESPONSE_DELIVERED"), "{stdout}");
    assert!(!stdout.contains(DUMMY_ANSWER), "answer leaked to stdout");
    assert!(!stderr.contains(DUMMY_ANSWER), "answer leaked to stderr");
}

#[test]
fn redirected_console_child() {
    if std::env::var_os(REDIRECTED_CONSOLE_CHILD).is_none() {
        return;
    }

    let console = OpenOptions::new()
        .read(true)
        .write(true)
        .open("CONIN$")
        .unwrap();
    let handle = console.as_raw_handle().cast();
    let original_stdin = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
    assert_ne!(
        unsafe { SetStdHandle(STD_INPUT_HANDLE, handle) },
        0,
        "{}",
        io::Error::last_os_error()
    );
    let mut mode = 0;
    assert_ne!(
        unsafe { GetConsoleMode(io::stdin().as_raw_handle().cast(), &mut mode) },
        0
    );
    assert!(io::stdin().is_terminal());
    assert!(!io::stdout().is_terminal());
    assert!(!io::stderr().is_terminal());

    let keys: Vec<INPUT_RECORD> = DUMMY_ANSWER
        .encode_utf16()
        .chain([u16::from(b'\r')])
        .map(|unit| {
            let mut record: INPUT_RECORD = unsafe { std::mem::zeroed() };
            record.EventType = KEY_EVENT;
            let key = unsafe { record.Event.KeyEvent_mut() };
            key.bKeyDown = 1;
            key.wRepeatCount = 1;
            key.wVirtualKeyCode = if unit == u16::from(b'\r') {
                VK_RETURN
            } else {
                VK_PACKET
            } as u16;
            unsafe { *key.uChar.UnicodeChar_mut() = unit };
            record
        })
        .collect();
    let mut written = 0;
    assert_ne!(
        unsafe { WriteConsoleInputW(handle, keys.as_ptr(), keys.len() as u32, &mut written) },
        0,
        "{}",
        io::Error::last_os_error()
    );
    assert_eq!(written as usize, keys.len());

    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(assert_redirected_console_response());
    assert_ne!(unsafe { SetStdHandle(STD_INPUT_HANDLE, original_stdin) }, 0);
    println!("FORM_RESPONSE_DELIVERED");
}

async fn assert_redirected_console_response() {
    let manager = Arc::new(ActionRequiredManager::new());
    let mut stream = manager
        .register_action_required_stream("session".into(), "tool".into())
        .await;
    let requester = tokio::spawn({
        let manager = Arc::clone(&manager);
        async move {
            manager
                .request_and_wait(
                    "session".into(),
                    "tool".into(),
                    String::new(),
                    json!({"type": "object", "properties": {"answer": {"type": "string"}}}),
                    TIMEOUT,
                )
                .await
        }
    });
    let event = stream.recv().await.unwrap();
    let (request_id, message, schema) = crate::session::find_elicitation_request(&event).unwrap();
    let mut pending = manager
        .pending_elicitation("session", &request_id)
        .await
        .unwrap();
    pending.requester = Some("Calendar".into());
    let mut has_prompted_elicitation = false;
    let answer = collect_pending_input(
        &pending,
        message,
        schema,
        &CancellationToken::new(),
        &mut has_prompted_elicitation,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(answer.action, ElicitationAction::Accept);
    let response = ElicitationOutcome::Accept(serde_json::to_value(answer.user_data).unwrap());
    manager
        .claim_response("session", &request_id)
        .await
        .unwrap()
        .submit(response)
        .unwrap();
    assert_eq!(
        requester.await.unwrap().unwrap(),
        ElicitationOutcome::Accept(json!({"answer": DUMMY_ANSWER}))
    );
}
