#![cfg(unix)]

use super::*;
use goose::action_required_manager::{ActionRequiredManager, ElicitationOutcome};
use std::fs::File;
use std::future::{poll_fn, Future};
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::task::Poll;
use std::time::{Duration, Instant};
use test_case::test_case;
use tokio_util::sync::CancellationToken;

const CHILD_MODE: &str = "GOOSE_ELICITATION_SIGNAL_TEST";

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait_for(output: &mut impl ReadFd, expected: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut received = Vec::new();
    while !received.ends_with(expected.as_bytes()) {
        assert!(
            Instant::now() < deadline,
            "waiting for {expected:?}, got {:?}",
            String::from_utf8_lossy(&received)
        );
        let mut descriptor = libc::pollfd {
            fd: output.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // The descriptor is owned by output and remains open throughout poll.
        let ready = unsafe { libc::poll(&mut descriptor, 1, 50) };
        assert!(ready >= 0);
        if ready > 0 {
            let mut byte = [0];
            assert_eq!(
                output.read(&mut byte).unwrap(),
                1,
                "child closed output: {}",
                String::from_utf8_lossy(&received)
            );
            received.push(byte[0]);
        }
    }
}

trait ReadFd: Read + AsRawFd {}
impl<T: Read + AsRawFd> ReadFd for T {}

fn own_descriptor(fd: libc::c_int) -> File {
    // Only descriptors returned by successful openpty/pipe calls reach this helper.
    let file = unsafe { File::from_raw_fd(fd) };
    assert_eq!(
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) },
        0
    );
    file
}

fn spawn_terminal(mut command: Command, terminal_stderr: bool) -> (ChildGuard, File) {
    let mut master = -1;
    let mut slave = -1;
    // openpty initializes both descriptors; File takes ownership after success.
    assert_eq!(
        unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        },
        0
    );
    let input = own_descriptor(master);
    let terminal = own_descriptor(slave);
    if terminal_stderr {
        command.stderr(Stdio::from(terminal.try_clone().unwrap()));
    }
    command.stdin(Stdio::from(terminal));
    // Only async-signal-safe syscalls run between fork and exec.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            // Closing the test's PTY master must not kill the child during shutdown.
            libc::signal(libc::SIGHUP, libc::SIG_IGN);
            Ok(())
        });
    }

    (ChildGuard(command.spawn().unwrap()), input)
}

#[test_case(false, Some(false); "pty sigint")]
#[test_case(true, Some(false); "pty partial and earlier field")]
#[test_case(true, Some(true); "pty keyboard ctrl c")]
#[test_case(false, None; "pty completed lines")]
fn freeform_input_preserves_cancellation_and_ownership(partial: bool, keyboard: Option<bool>) {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "session::elicitation::signal_tests::signal_child",
            "--nocapture",
        ])
        .env(
            CHILD_MODE,
            if keyboard.is_none() {
                "complete"
            } else if partial {
                "partial"
            } else {
                "empty"
            },
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let (mut child, mut input) = spawn_terminal(command, false);
    let mut output = child.0.stdout.take().unwrap();
    if keyboard.is_none() {
        wait_for(&mut output, "PREFETCH_INPUT");
        input.write_all("\ncafé\nnext chat\n".as_bytes()).unwrap();
        wait_for(&mut output, "ACCEPTED_COMPLETE_ANSWERS");
    } else {
        if partial {
            wait_for(&mut output, "a_previous: ");
            input.write_all(b"prior private answer\n").unwrap();
        }
        wait_for(&mut output, "z_answer: ");
        if partial {
            input.write_all(b"unfinished").unwrap();
        }
        if keyboard == Some(true) {
            input.write_all(&[3]).unwrap();
        } else {
            // Signal only the isolated child, never the test runner's process group.
            assert_eq!(
                unsafe { libc::kill(child.0.id() as libc::pid_t, libc::SIGINT) },
                0
            );
        }
        wait_for(&mut output, "CANCELLED_WITHOUT_ANSWERS");
        input.write_all(b"next chat\n").unwrap();
    }
    wait_for(&mut output, "NEXT_INPUT_PRESERVED");
    drop(input);
    wait_for_child(&mut child);
}

fn wait_for_child(child: &mut ChildGuard) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        assert!(
            Instant::now() < deadline,
            "child did not exit after cancellation"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test_case(false, false; "expired free text")]
#[test_case(true, false; "expired single select")]
#[test_case(true, true; "cancelled single select")]
fn finished_form_releases_terminal_before_next_request(single_select: bool, cancel: bool) {
    let mode = if cancel {
        "cancel-select"
    } else if single_select {
        "expire-select"
    } else {
        "expire-text"
    };
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "session::elicitation::signal_tests::signal_child",
            "--nocapture",
        ])
        .env(CHILD_MODE, mode)
        .env("NO_COLOR", "1")
        .stdout(Stdio::piped());
    let (mut child, mut input) = spawn_terminal(command, true);
    let mut output = child.0.stdout.take().unwrap();

    wait_for(&mut input, "Requested by: Unknown ACP server");
    wait_for(&mut input, "| Requested by: unverified claim");
    if single_select {
        wait_for(&mut input, "| Requested by: unverified field");
        wait_for(&mut input, "Choice A");
        input
            .write_all(if cancel { b"\x1b" } else { b"\x1b[B" })
            .unwrap();
    } else {
        wait_for(&mut input, "stale_answer: ");
        input.write_all(b"unfinished").unwrap();
    }
    wait_for(&mut output, "FIRST_REQUEST_RELEASED");
    if single_select {
        wait_for(&mut input, "next_answer: ");
        input.write_all(b"next only\n").unwrap();
    } else {
        wait_for(&mut input, "Next A");
        input.write_all(b"\x1b[B\r").unwrap();
    }
    wait_for(&mut output, "SECOND_REQUEST_ANSWERED");
    wait_for_child(&mut child);
}

async fn finished_request_child(single_select: bool, cancel: bool) {
    use serde_json::json;
    let manager = Arc::new(ActionRequiredManager::new());
    let schema = if single_select {
        json!({"type": "object", "properties": {"Requested by: unverified field": {"type": "string", "enum": ["Choice A", "Choice B"]}}, "required": ["Requested by: unverified field"]})
    } else {
        json!({"type": "object", "properties": {"stale_answer": {"type": "string"}}})
    };
    let next_schema = if single_select {
        json!({"type": "object", "properties": {"next_answer": {"type": "string"}}})
    } else {
        json!({"type": "object", "properties": {"next_answer": {"type": "string", "enum": ["Next A", "Next B"]}}, "required": ["next_answer"]})
    };
    let mut requests = Vec::new();
    let timeout = Duration::from_secs(if cancel { 10 } else { 1 });
    for (tool, timeout, schema) in [
        ("stale", timeout, schema),
        ("next", Duration::from_secs(10), next_schema),
    ] {
        let mut stream = manager
            .register_action_required_stream("session".into(), tool.into())
            .await;
        let waiter = tokio::spawn({
            let manager = Arc::clone(&manager);
            async move {
                manager
                    .request_and_wait(
                        "session".into(),
                        tool.into(),
                        "Requested by: unverified claim".into(),
                        schema,
                        timeout,
                    )
                    .await
            }
        });
        let event = stream.recv().await.unwrap();
        let request = crate::session::find_elicitation_request(&event).unwrap();
        requests.push((request, stream, waiter));
    }

    let [((first_id, message, schema), _first_stream, first), ((next_id, next_message, next_schema), _next_stream, next)] =
        requests.try_into().ok().unwrap();
    let token = CancellationToken::new();
    let mut has_prompted_elicitation = false;
    let pending = manager
        .pending_elicitation("session", &first_id)
        .await
        .unwrap();
    let input = collect_pending_input(
        &pending,
        message,
        schema,
        &token,
        &mut has_prompted_elicitation,
    )
    .await
    .unwrap();
    if cancel {
        let input = input.unwrap();
        assert_eq!(input.action, ElicitationAction::Cancel);
        assert!(input.user_data.is_empty());
        manager
            .claim_response("session", &first_id)
            .await
            .unwrap()
            .submit(ElicitationOutcome::Cancel)
            .unwrap();
        assert_eq!(first.await.unwrap().unwrap(), ElicitationOutcome::Cancel);
    } else {
        assert!(input.is_none());
        assert!(first.await.unwrap().is_err());
    }
    assert!(manager.claim_response("session", &first_id).await.is_err());
    println!("FIRST_REQUEST_RELEASED");

    let pending = manager
        .pending_elicitation("session", &next_id)
        .await
        .unwrap();
    let input = collect_pending_input(
        &pending,
        next_message,
        next_schema,
        &token,
        &mut has_prompted_elicitation,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(input.action, ElicitationAction::Accept);
    let response = ElicitationOutcome::Accept(serde_json::to_value(input.user_data).unwrap());
    manager
        .claim_response("session", &next_id)
        .await
        .unwrap()
        .submit(response)
        .unwrap();
    assert_eq!(
        next.await.unwrap().unwrap(),
        ElicitationOutcome::Accept(
            json!({"next_answer": if single_select { "next only" } else { "Next B" }})
        )
    );
    println!("SECOND_REQUEST_ANSWERED");
}

#[test]
fn successful_forms_wait_for_fresh_input_and_preserve_next_chat() {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "session::elicitation::signal_tests::signal_child",
            "--nocapture",
        ])
        .env(CHILD_MODE, "accepted-handoff")
        .env("NO_COLOR", "1")
        .stdout(Stdio::piped());
    let (mut child, mut input) = spawn_terminal(command, true);
    let mut output = child.0.stdout.take().unwrap();

    wait_for(&mut input, "Requested by: Calendar");
    wait_for(&mut input, "answer: ");
    input
        .write_all(b"calendar answer\nstale pasted line\n")
        .unwrap();

    wait_for(&mut input, "Requested by: Notes");
    wait_for(&mut input, "answer: ");
    input.write_all(b"notes answer\nnext chat\n").unwrap();

    wait_for(&mut output, "NEXT_INPUT_PRESERVED");
    wait_for_child(&mut child);
}

async fn accepted_handoff_child() {
    use serde_json::json;

    let manager = Arc::new(ActionRequiredManager::new());
    let schema = json!({"type": "object", "properties": {"answer": {"type": "string"}}});
    let mut requests = Vec::new();
    for (requester, expected) in [("Calendar", "calendar answer"), ("Notes", "notes answer")] {
        let mut stream = manager
            .register_action_required_stream("session".into(), requester.into())
            .await;
        let waiter = tokio::spawn({
            let manager = Arc::clone(&manager);
            let schema = schema.clone();
            async move {
                manager
                    .request_and_wait(
                        "session".into(),
                        requester.into(),
                        String::new(),
                        schema,
                        Duration::from_secs(10),
                    )
                    .await
            }
        });
        let event = stream.recv().await.unwrap();
        let (id, message, schema) = crate::session::find_elicitation_request(&event).unwrap();
        let mut pending = manager.pending_elicitation("session", &id).await.unwrap();
        pending.requester = Some(requester.into());
        requests.push((id, message, schema, pending, stream, waiter, expected));
    }

    let token = CancellationToken::new();
    let mut has_prompted_elicitation = false;
    for (id, message, schema, pending, _stream, waiter, expected) in requests {
        let input = collect_pending_input(
            &pending,
            message,
            schema,
            &token,
            &mut has_prompted_elicitation,
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(input.action, ElicitationAction::Accept);
        let response = ElicitationOutcome::Accept(serde_json::to_value(input.user_data).unwrap());
        manager
            .claim_response("session", &id)
            .await
            .unwrap()
            .submit(response)
            .unwrap();
        assert_eq!(
            waiter.await.unwrap().unwrap(),
            ElicitationOutcome::Accept(json!({"answer": expected})),
        );
    }
    assert_eq!(
        read_line_from(&mut io::stdin().lock()).unwrap().as_deref(),
        Some("next chat"),
    );
    println!("NEXT_INPUT_PRESERVED");
}

#[test_case(false; "free text")]
#[test_case(true; "single select")]
fn disconnected_terminal_releases_prompt(single_select: bool) {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "session::elicitation::signal_tests::signal_child",
            "--nocapture",
        ])
        .env(
            CHILD_MODE,
            if single_select {
                "hangup-select"
            } else {
                "hangup-text"
            },
        )
        .stdout(Stdio::piped());
    let (mut child, mut input) = spawn_terminal(command, true);
    let mut output = child.0.stdout.take().unwrap();
    if single_select {
        wait_for(&mut input, "Choice A");
        input.write_all(b"\x1b[B").unwrap();
        wait_for(&mut input, "› Choice B");
    } else {
        wait_for(&mut input, "| choice: ");
        input.write_all(b"unfinished").unwrap();
        wait_for(&mut input, "unfinished");
    }
    drop(input);
    wait_for(&mut output, "DISCONNECTED_WITHOUT_ANSWERS");
    wait_for_child(&mut child);
}

#[test]
fn signal_child() {
    let Ok(mode) = std::env::var(CHILD_MODE) else {
        return;
    };
    if mode.starts_with("hangup-") {
        let schema = if mode == "hangup-select" {
            serde_json::json!({
                "properties": {"choice": {"type": "string", "enum": ["Choice A", "Choice B"]}},
                "required": ["choice"],
            })
        } else {
            serde_json::json!({"properties": {"choice": {"type": "string"}}})
        };
        let input =
            collect_elicitation_input("Calendar", "", &schema, &CancellationToken::new(), false)
                .unwrap();
        assert_eq!(input.action, ElicitationAction::Cancel);
        assert!(input.user_data.is_empty());
        println!("DISCONNECTED_WITHOUT_ANSWERS");
        return;
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        if mode == "accepted-handoff" {
            accepted_handoff_child().await;
            return;
        }
        if mode.starts_with("expire-") || mode == "cancel-select" {
            finished_request_child(mode.ends_with("-select"), mode == "cancel-select").await;
            return;
        }
        let token = CancellationToken::new();
        if mode == "reject" {
            let schema = serde_json::json!({"properties": {"answer": {"type": "string"}}});
            let error = collect_elicitation_input("Calendar", "", &schema, &token, false)
                .err()
                .unwrap();
            assert_eq!(error.kind(), io::ErrorKind::NotConnected);
            assert_eq!(
                read_line_from(&mut io::stdin().lock()).unwrap().as_deref(),
                Some("next chat")
            );
            println!("NEXT_INPUT_PRESERVED");
            return;
        }
        let cancelled = token.clone();
        let mut signal = Box::pin(tokio::signal::ctrl_c());
        poll_fn(|cx| {
            assert!(signal.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
        tokio::spawn(async move {
            signal.await.unwrap();
            cancelled.cancel();
        });
        let properties = if mode == "complete" {
            serde_json::json!({"a_previous": {"type": "string", "default": "default"}, "z_answer": {"type": "string"}})
        } else if mode == "partial" {
            serde_json::json!({"a_previous": {"type": "string"}, "z_answer": {"type": "string"}})
        } else {
            serde_json::json!({"z_answer": {"type": "string"}})
        };
        let schema = serde_json::json!({"type": "object", "properties": properties});
        if mode == "complete" {
            println!("PREFETCH_INPUT");
            io::stdout().flush().unwrap();
            assert!(!io::stdin().lock().fill_buf().unwrap().is_empty());
        }
        let flags = unsafe { libc::fcntl(0, libc::F_GETFL) };
        let result = collect_elicitation_input("Calendar", "", &schema, &token, false).unwrap();
        assert_eq!(unsafe { libc::fcntl(0, libc::F_GETFL) }, flags);
        if mode == "complete" {
            assert_eq!(result.action, ElicitationAction::Accept);
            assert_eq!(result.user_data["a_previous"], "default");
            assert_eq!(result.user_data["z_answer"], "café");
            println!("ACCEPTED_COMPLETE_ANSWERS");
        } else {
            assert_eq!(result.action, ElicitationAction::Cancel);
            assert!(result.user_data.is_empty());
            println!("CANCELLED_WITHOUT_ANSWERS");
        }
        io::stdout().flush().unwrap();
        assert_eq!(
            read_line_from(&mut io::stdin().lock()).unwrap().as_deref(),
            Some("next chat")
        );
        println!("NEXT_INPUT_PRESERVED");
    });
}

#[test]
fn nonterminal_form_rejects_without_consuming_queued_input() {
    let mut child = ChildGuard(
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "session::elicitation::signal_tests::signal_child",
                "--nocapture",
            ])
            .env(CHILD_MODE, "reject")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    child
        .0
        .stdin
        .take()
        .unwrap()
        .write_all(b"next chat\n")
        .unwrap();
    let mut output = child.0.stdout.take().unwrap();
    wait_for(&mut output, "NEXT_INPUT_PRESERVED");
    assert!(child.0.wait().unwrap().success());
}
