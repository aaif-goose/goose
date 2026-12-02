use super::{collect_elicitation_input, discard_pending_input};
use rmcp::model::ElicitationAction;
use serde_json::json;
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, IsTerminal, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::ptr::null_mut;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};
use test_case::test_case;
use tokio_util::sync::CancellationToken;
use winapi::um::consoleapi::GetConsoleMode;
use winapi::um::handleapi::INVALID_HANDLE_VALUE;
use winapi::um::namedpipeapi::CreateNamedPipeW;
use winapi::um::winbase::{
    DETACHED_PROCESS, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_INBOUND, PIPE_TYPE_BYTE,
};

const CHILD_MODE: &str = "GOOSE_ELICITATION_WINDOWS_PIPE_TEST";
const TIMEOUT: Duration = Duration::from_secs(10);

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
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
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                concat!(module_path!(), "::pipe_terminal_child"),
                "--nocapture",
            ])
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

    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        assert!(
            Instant::now() < deadline,
            "child did not accept fresh input"
        );
        thread::sleep(Duration::from_millis(10));
    }
    read_output.join().unwrap();
}
