#![cfg(unix)]

use std::{fs, path::Path};

use goose::agents::platform_extensions::developer::shell::{ShellOutput, ShellParams, ShellTool};
use rmcp::model::{CallToolResult, ContentBlock};

const LARGE_OUTPUT: &str = "python3 -c 'import sys; \
    sys.stdout.write(\"x\" * 60_000 + \"tail-marker\"); \
    sys.stderr.write(\"stderr-marker\\n\")'";

async fn run_with_capture_limit(
    limit: usize,
    command: &str,
) -> (ShellTool, CallToolResult, ShellOutput) {
    let limit = limit.to_string();
    let _env = env_lock::lock_env([("GOOSE_SHELL_CAPTURE_LIMIT_BYTES", Some(limit.as_str()))]);
    let tool = ShellTool::new();
    let (result, output) = run_shell(&tool, command).await;
    (tool, result, output)
}

async fn run_shell(tool: &ShellTool, command: &str) -> (CallToolResult, ShellOutput) {
    let result = tool
        .shell(ShellParams {
            command: command.to_string(),
            timeout_secs: None,
        })
        .await;
    let output = serde_json::from_value(result.structured_content.clone().unwrap()).unwrap();
    (result, output)
}

fn text(result: &CallToolResult) -> &str {
    match &result.content[0] {
        ContentBlock::Text(text) => &text.text,
        _ => panic!("expected text"),
    }
}

#[tokio::test]
async fn capture_limit_preserves_head_and_tail_of_mixed_streams() {
    let limit = 96 * 1024;
    let (_tool, result, output) = run_with_capture_limit(
        limit,
        "payload=$(printf '%01000d' 0); for i in $(seq 1 100); do \
            printf 'stdout-line-%03d %s\\n' \"$i\" \"$payload\"; \
            printf 'stderr-line-%03d %s\\n' \"$i\" \"$payload\" >&2; \
        done",
    )
    .await;

    assert_eq!(result.is_error, Some(false));
    assert_eq!(output.exit_code, Some(0));
    assert!(text(&result).contains("[Capture limit"));
    assert!(!output.stdout.contains("[Capture limit"));
    assert!(output.stdout.len() + output.stderr.len() <= limit);

    let saved = read_saved_output_within_limit(&result, limit);
    let (head, tail) = saved.split_once("\n[... output omitted ...]\n").unwrap();
    let first = head.split_whitespace().next().unwrap();
    let last = tail
        .lines()
        .last()
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap();
    assert!(matches!(first, "stdout-line-001" | "stderr-line-001"));
    assert!(matches!(last, "stdout-line-100" | "stderr-line-100"));

    let retained_bytes: usize = head
        .lines()
        .chain(tail.lines())
        .map(|line| line.len() + 1)
        .sum();
    let emitted_bytes = 200 * ("stdout-line-001 ".len() + 1000 + 1);
    assert!(output.capture_dropped_bytes > 0);
    assert_eq!(output.capture_dropped_bytes, emitted_bytes - retained_bytes);
}

#[tokio::test]
async fn capture_limit_bounds_output_without_newlines() {
    let (_, result, output) = run_with_capture_limit(
        1024,
        "python3 -c \"import sys; sys.stdout.buffer.write(b'S' + b'x' * 999998 + b'E')\"",
    )
    .await;

    assert_eq!(result.is_error, Some(false));
    assert!(text(&result).contains("[Capture limit"));
    assert!(output.capture_dropped_bytes > 900_000);
    assert!(output.stdout.len() <= 1024);
    assert!(output.stdout.starts_with('S'));
    assert!(output.stdout.ends_with('E'));
    assert_eq!(
        output.stdout.matches('\n').count(),
        1,
        "only the head/tail gap may introduce a line break"
    );
}

#[tokio::test]
async fn tiny_capture_limit_is_raised_so_small_output_is_kept_whole() {
    for limit in [0, 1] {
        let (_, _, output) = run_with_capture_limit(limit, "printf AB").await;

        assert_eq!(output.stdout, "AB");
        assert_eq!(output.capture_dropped_bytes, 0);
    }
}

fn saved_output_path(result: &CallToolResult) -> &Path {
    result
        .content
        .iter()
        .filter_map(|content| match content {
            ContentBlock::Text(text) => Some(text.text.as_str()),
            _ => None,
        })
        .find_map(|text| {
            let (_, notice) = text.split_once(" saved to ")?;
            let (path, _) = notice
                .split_once("; output beyond the capture limit")
                .or_else(|| notice.split_once(". Read it with "))?;
            Some(Path::new(path))
        })
        .expect("expected a saved output path")
}

fn read_saved_output_within_limit(result: &CallToolResult, limit: usize) -> String {
    let path = saved_output_path(result);
    let sizes: Vec<_> = fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().metadata().unwrap().len())
        .collect();
    let total: u64 = sizes.iter().sum();
    assert!(
        total <= limit as u64,
        "saved {total} bytes across {sizes:?}"
    );
    assert_eq!(sizes.len(), 1);
    fs::read_to_string(path).unwrap()
}

#[tokio::test]
async fn saved_stdout_only_output_fits_the_capture_budget() {
    let limit = 96 * 1024;
    let (_tool, result, output) = run_with_capture_limit(
        limit,
        "python3 -c 'import sys; sys.stdout.write(\"x\" * (80 * 1024))'",
    )
    .await;

    assert_eq!(result.is_error, Some(false));
    assert_eq!(output.capture_dropped_bytes, 0);
    assert_eq!(
        read_saved_output_within_limit(&result, limit),
        "x".repeat(80 * 1024)
    );
}

#[tokio::test]
async fn saved_mixed_output_fits_the_capture_budget() {
    let limit = 96 * 1024;
    let (_tool, result, output) = run_with_capture_limit(
        limit,
        "python3 -c 'import sys; sys.stdout.write(\"x\" * (20 * 1024)); \
         sys.stdout.flush(); sys.stderr.write(\"y\" * (60 * 1024))'",
    )
    .await;

    assert_eq!(result.is_error, Some(false));
    assert_eq!(output.capture_dropped_bytes, 0);
    assert_eq!(output.stdout, "x".repeat(20 * 1024));
    assert_eq!(output.stderr, "y".repeat(10_000));
    let saved = read_saved_output_within_limit(&result, limit);
    assert_eq!(saved.matches('x').count(), 20 * 1024);
    assert_eq!(saved.matches('y').count(), 60 * 1024);
}

#[tokio::test]
async fn shell_keeps_preview_when_log_directory_cannot_be_created() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let missing = root.path().join("missing");
    let _env = env_lock::lock_env([
        ("TMPDIR", Some(missing.to_str().unwrap())),
        ("GOOSE_SHELL_CAPTURE_LIMIT_BYTES", Some("98304")),
    ]);
    let tool = ShellTool::new();

    let (result, output) = run_shell(&tool, LARGE_OUTPUT).await;
    assert_eq!(result.is_error, Some(false));
    assert_eq!(output.exit_code, Some(0));
    assert!(output.stdout.ends_with("tail-marker"));
    assert_eq!(output.stderr, "stderr-marker");
    assert!(text(&result).contains("tail-marker"));
    assert!(text(&result).len() <= 10_000);
    assert!(result.content[1]
        .as_text()
        .unwrap()
        .text
        .contains("could not create a shell output directory"));

    fs::create_dir(missing)?;
    let (result, _) = run_shell(&tool, LARGE_OUTPUT).await;
    assert!(saved_output_path(&result).is_file());
    Ok(())
}

#[tokio::test]
async fn shell_keeps_preview_and_exit_code_when_log_cannot_be_saved() -> anyhow::Result<()> {
    let _env = env_lock::lock_env([("GOOSE_SHELL_CAPTURE_LIMIT_BYTES", Some("98304"))]);
    let tool = ShellTool::new();
    let (first_result, _) = run_shell(&tool, LARGE_OUTPUT).await;
    let existing_log = saved_output_path(&first_result);
    let log_dir = existing_log.parent().unwrap();
    fs::create_dir(log_dir.join("output-1"))?;

    let (result, output) = run_shell(&tool, &format!("{LARGE_OUTPUT}; exit 7")).await;
    assert_eq!(result.is_error, Some(true));
    assert_eq!(output.exit_code, Some(7));
    assert!(output.stdout.ends_with("tail-marker"));
    assert_eq!(output.stderr, "stderr-marker");
    assert!(text(&result).contains("tail-marker"));
    assert!(text(&result).contains("Command exited with code 7"));
    let notice = &result.content[1].as_text().unwrap().text;
    assert!(notice.contains("Only the preview is available"));
    assert!(notice.contains("could not replace the shell output file"));
    assert!(fs::read_to_string(existing_log)?.contains("tail-marker"));
    assert_eq!(fs::read_dir(log_dir)?.count(), 2);
    Ok(())
}
