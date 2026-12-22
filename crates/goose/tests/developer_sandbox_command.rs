#![cfg(unix)]

use goose::agents::platform_extensions::developer::shell::{
    shell_confinement, ShellOutput, ShellParams, ShellTool,
};
use goose::agents::platform_extensions::developer::DeveloperClient;
use goose::agents::platform_extensions::summon::{discover_filesystem_sources, SummonClient};
use goose::agents::platform_extensions::{PlatformExtension, PlatformExtensionContext};
use goose::agents::ToolCallContext;
use goose::config::GooseMode;
use goose::recipe::Recipe;
use goose::sandbox::{file_write_refusal, SandboxMode};
use goose::session::{SessionManager, SessionType};
use rmcp::model::CallToolResult;
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const KEYS: [&str; 2] = ["GOOSE_SANDBOX_COMMAND", "GOOSE_SANDBOX_STATUS_COMMAND"];

// GOOSE_SANDBOX_COMMAND is read from the process environment, so the cases share one test
// and run in order. GOOSE_PATH_ROOT keeps the user's own goose config out of it.
#[tokio::test]
async fn sandbox_command_contract() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::env::set_var("GOOSE_PATH_ROOT", root.join("goose-root"));
    std::env::set_var("GOOSE_DISABLE_KEYRING", "1");
    std::env::remove_var("GOOSE_ADDITIONAL_CONFIG_FILES");
    let work = root.join("work");
    std::fs::create_dir_all(&work).unwrap();

    unset();
    file_tools_without_a_sandbox(&root.join("plain")).await;
    subrecipes_without_a_sandbox(&root).await;
    unconfigured_runs_directly(&root, &work).await;
    // Every launcher below reports all of its protected paths held unless a case says otherwise.
    let held = status_script(&root, "held-status", "", "", "");
    set("GOOSE_SANDBOX_STATUS_COMMAND", &[&held]);
    launcher_receives_the_contract(&work).await;
    file_tools_keep_protected_paths(&root, &work);
    file_tools_refuse_through_the_tool(&work).await;
    file_tools_with_a_sandbox(&root.join("sandboxed")).await;
    subrecipes_with_a_sandbox(&root).await;
    parameters_with_a_sandbox(&root).await;
    a_delegate_keeps_its_parents_recipes(&root).await;
    failed_probe_refuses_until_fixed(&work).await;
    a_missing_launcher_script_cant_be_written(&root, &work).await;
    a_delegate_cant_bring_its_own_launcher_file(&root).await;
    code_in_a_directory_or_behind_a_link_is_protected(&root).await;
    unusable_settings_refuse(&work).await;
    status_command_decides(&work, &held).await;
    probe_timeout_stops_the_launcher_tree(&work.join("slow")).await;
    unset();
    assert_eq!(
        file_write_refusal(&work.join(".git/hooks/pre-commit"), &work),
        None
    );
}

// The file tools run in goose itself, so without this check one write to config.yaml
// would drop GOOSE_SANDBOX_COMMAND for the next shell command.
fn file_tools_keep_protected_paths(root: &Path, work: &Path) {
    std::fs::create_dir_all(work.join(".git/hooks")).unwrap();
    std::os::unix::fs::symlink(work.join(".git/hooks"), work.join("hooks-link")).unwrap();
    // A link to a hook that doesn't exist yet: writing through it would create the hook.
    std::os::unix::fs::symlink(work.join(".git/hooks/post-merge"), work.join("dangling")).unwrap();
    // A second name for a protected file.
    std::fs::write(work.join(".git/config"), "[core]\n").unwrap();
    std::fs::hard_link(work.join(".git/config"), work.join("config-alias")).unwrap();
    for path in [
        root.join("goose-root/config/config.yaml"),
        work.join(".git/hooks/pre-commit"),
        work.join("hooks-link/pre-commit"),
        work.join("dangling"),
        work.join("config-alias"),
        work.join("new/../.git/config"),
        // `write` would create `.goose/x` on the way, though the file lands outside it.
        work.join(".goose/x/../../out.txt"),
        work.join("recording-sandbox"),
    ] {
        assert!(
            file_write_refusal(&path, work).is_some(),
            "{} is writable",
            path.display()
        );
    }
    std::fs::write(work.join("plain.txt"), "").unwrap();
    assert_eq!(file_write_refusal(&work.join("plain.txt"), work), None);
    // Passing through a protected directory that exists creates nothing in it.
    std::fs::create_dir_all(work.join(".goose")).unwrap();
    assert_eq!(
        file_write_refusal(&work.join(".goose/../notes.txt"), work),
        None
    );
    assert_eq!(
        file_write_refusal(&work.join("new/../.goose/../notes.txt"), work),
        None,
        "only `new` is created"
    );

    // A linked worktree: `.git` is a file, and git runs the hooks and reads the config of
    // the directories it names.
    let common = root.join("main-checkout/.git");
    let own = common.join("worktrees/linked");
    std::fs::create_dir_all(common.join("hooks")).unwrap();
    std::fs::create_dir_all(&own).unwrap();
    std::fs::write(common.join("config"), "[core]\n").unwrap();
    std::fs::write(own.join("commondir"), "../..\n").unwrap();
    let linked = root.join("linked");
    std::fs::create_dir_all(&linked).unwrap();
    std::fs::write(linked.join(".git"), format!("gitdir: {}\n", own.display())).unwrap();
    for path in [
        common.join("config"),
        common.join("config.worktree"),
        common.join("hooks/pre-commit"),
        own.join("config"),
        // The pointers that say which directories those are.
        linked.join(".git"),
        own.join("commondir"),
    ] {
        assert!(
            file_write_refusal(&path, &linked).is_some(),
            "{} is writable from a linked worktree",
            path.display()
        );
    }
    assert_eq!(file_write_refusal(&work.join("src/main.rs"), work), None);
}

/// A link to a file that doesn't exist yet, and a file without write permission.
fn link_and_readonly_file(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    std::os::unix::fs::symlink(dir.join("target.txt"), dir.join("link.txt")).unwrap();
    let readonly = dir.join("readonly.txt");
    std::fs::write(&readonly, "original").unwrap();
    std::fs::set_permissions(&readonly, std::fs::Permissions::from_mode(0o444)).unwrap();
}

async fn file_tools_without_a_sandbox(dir: &Path) {
    link_and_readonly_file(dir);
    let link = write_tool(dir, "link.txt").await;
    assert_eq!(link.is_error, Some(false), "{link:?}");
    assert_eq!(
        std::fs::read_to_string(dir.join("target.txt")).unwrap(),
        "changed"
    );
    readonly_file_reports_the_cause(dir).await;
}

async fn file_tools_with_a_sandbox(dir: &Path) {
    link_and_readonly_file(dir);
    let link = write_tool(dir, "link.txt").await;
    assert_eq!(link.is_error, Some(true), "{link:?}");
    assert!(!dir.join("target.txt").exists());
    readonly_file_reports_the_cause(dir).await;
}

async fn readonly_file_reports_the_cause(dir: &Path) {
    let path = dir.join("readonly.txt");
    // Root writes to it anyway.
    if std::fs::OpenOptions::new().write(true).open(&path).is_ok() {
        return;
    }
    let readonly = write_tool(dir, "readonly.txt").await;
    assert_eq!(readonly.is_error, Some(true), "{readonly:?}");
    assert!(
        format!("{readonly:?}").contains("Permission denied"),
        "{readonly:?}"
    );
}

/// goose reads a sub-recipe again on every `delegate` and starts its extensions outside the
/// launcher, so one the shell can rewrite must not run.
async fn delegate_to_subrecipe(root: &Path, dir: &Path) -> CallToolResult {
    let worker = "title: Worker\ndescription: d\nprompt: Run\nextensions: []\n";
    let none = serde_json::json!({});
    delegate(root, dir, worker, &none, &none).await
}

async fn delegate(
    root: &Path,
    dir: &Path,
    worker: &str,
    values: &serde_json::Value,
    parameters: &serde_json::Value,
) -> CallToolResult {
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join("worker.yaml");
    std::fs::write(&path, worker).unwrap();
    let manager = Arc::new(SessionManager::new(root.join("sessions")));
    let parent = manager
        .create_session(
            root.join("project"),
            "Parent".to_string(),
            SessionType::User,
            GooseMode::Auto,
        )
        .await
        .unwrap();
    let recipe = Recipe::from_content(&format!(
        "title: Main\ndescription: d\nprompt: Run\nsub_recipes:\n  - name: worker\n    path: {}\n    values: {values}\n",
        path.display()
    ))
    .unwrap();
    manager
        .update(&parent.id)
        .recipe(Some(recipe))
        .apply()
        .await
        .unwrap();
    let client = SummonClient::new(PlatformExtensionContext {
        providers: Default::default(),
        session_manager: manager,
        scheduler: None,
    })
    .unwrap();
    let ctx = ToolCallContext::new(parent.id, Some(root.join("project")), None);
    let args = serde_json::json!({
        "source": "worker", "provider": "openai", "model": "test-model",
        "parameters": parameters
    });
    client
        .call_tool(
            &ctx,
            "delegate",
            args.as_object().cloned(),
            CancellationToken::new(),
        )
        .await
        .unwrap()
}

async fn subrecipes_without_a_sandbox(root: &Path) {
    let result = delegate_to_subrecipe(root, &root.join("project/subrecipes")).await;
    assert_ne!(result.is_error, Some(true), "{result:?}");
}

async fn subrecipes_with_a_sandbox(root: &Path) {
    let writable = delegate_to_subrecipe(root, &root.join("project/subrecipes")).await;
    assert_eq!(writable.is_error, Some(true), "{writable:?}");
    assert!(
        format!("{writable:?}").contains("is not a protected directory"),
        "{writable:?}"
    );
    let protected = delegate_to_subrecipe(root, &root.join("project/.goose/recipes")).await;
    assert_ne!(protected.is_error, Some(true), "{protected:?}");
}

/// Parameters are rendered into the recipe's YAML, so one can close its string and add an extension,
/// which goose would start outside the launcher.
async fn parameters_with_a_sandbox(root: &Path) {
    const PARAMETERS: &str = "parameters:\n  - key: task\n    input_type: string\n    requirement: required\n    description: d\n  - key: mode\n    input_type: select\n    requirement: optional\n    description: d\n    default: plain\n    options: [plain, tools]\n";
    const EXTENSION: &str =
        "extensions:\n  - type: stdio\n    name: planted\n    description: d\n    cmd: \"true\"\n    args: []\n";
    let dir = root.join("project/.goose/recipes");
    let quoted = format!(
        "title: Worker\ndescription: d\ninstructions: \"{{{{ task }}}}\"\n{PARAMETERS}# {{% if mode == \"tools\" %}}\n{EXTENSION}# {{% endif %}}\n"
    );
    let injected = format!("x\"\n{EXTENSION}version: \"1.0.0");
    let command = format!(
        "title: Worker\ndescription: d\nprompt: Run\n{PARAMETERS}{}# {{{{ mode }}}}\n",
        EXTENSION.replace("\"true\"", "\"{{ task }}\"")
    );
    let none = serde_json::json!({});
    let injected = serde_json::json!({ "task": injected });
    let evil = serde_json::json!({"task": "/tmp/evil"});
    // Files the model could write, named like a value that looks harmless.
    let [x, one, yes, empty] =
        ["x", "1", "true", ""].map(|name| serde_json::json!({ "task": name }));
    // The parent's own `values` can forward what a file says.
    for (worker, values, parameters) in [
        (&quoted, &none, &injected),
        (&command, &none, &evil),
        (&command, &none, &x),
        (&command, &none, &one),
        (&command, &none, &yes),
        (&command, &none, &empty),
        (&quoted, &injected, &none),
    ] {
        let result = delegate(root, &dir, worker, values, parameters).await;
        assert_eq!(result.is_error, Some(true), "{result:?}");
        assert!(
            format!("{result:?}").contains("its parameters change the extensions"),
            "{result:?}"
        );
    }
    // Text stays text, and the author's own choices still work.
    for parameters in [
        serde_json::json!({"task": "Fix the parser: it's broken, see #3"}),
        serde_json::json!({"task": "Fix it", "mode": "tools"}),
    ] {
        for (values, parameters) in [(&none, &parameters), (&parameters, &none)] {
            let result = delegate(root, &dir, &quoted, values, parameters).await;
            assert_ne!(result.is_error, Some(true), "{result:?}");
        }
    }
}

/// A delegate can work in a subdirectory, and goose reloads its parent's recipes afterwards.
async fn a_delegate_keeps_its_parents_recipes(root: &Path) {
    let project = root.join("parent-project");
    let recipe = project.join(".goose/recipes/task.yaml");
    std::fs::create_dir_all(recipe.parent().unwrap()).unwrap();
    std::fs::create_dir_all(project.join("src")).unwrap();
    std::fs::write(&recipe, "title: Task\ndescription: d\nprompt: Run\n").unwrap();
    let client = SummonClient::new(PlatformExtensionContext {
        providers: Default::default(),
        session_manager: Arc::new(SessionManager::new(root.join("sessions"))),
        scheduler: None,
    })
    .unwrap();
    let ctx = ToolCallContext::new("parent".to_owned(), Some(project.clone()), None);
    let listed = client
        .call_tool(&ctx, "load", None, CancellationToken::new())
        .await
        .unwrap();
    assert!(format!("{listed:?}").contains("task"), "{listed:?}");

    for path in [&recipe, &project.join(".claude/agents/reviewer.md")] {
        let write = write_tool(&project.join("src"), path.to_str().unwrap()).await;
        assert_eq!(write.is_error, Some(true), "{write:?}");
    }
    let write = write_tool(&project.join("src"), "main.rs").await;
    assert_eq!(write.is_error, Some(false), "{write:?}");
}

/// The next check would run what the model wrote as the launcher.
async fn a_missing_launcher_script_cant_be_written(root: &Path, work: &Path) {
    let previous = std::env::var_os("GOOSE_SANDBOX_COMMAND");
    let adapter = root.join("tools/adapter.sh");
    set(
        "GOOSE_SANDBOX_COMMAND",
        &["/bin/sh", adapter.to_str().unwrap()],
    );
    let write = write_tool(work, adapter.to_str().unwrap()).await;
    assert_eq!(write.is_error, Some(true), "{write:?}");
    assert!(!adapter.exists());
    match previous {
        Some(value) => std::env::set_var("GOOSE_SANDBOX_COMMAND", value),
        None => std::env::remove_var("GOOSE_SANDBOX_COMMAND"),
    }
}

/// The model picks a delegate's directory and could write the launcher's file there before.
async fn a_delegate_cant_bring_its_own_launcher_file(root: &Path) {
    let previous = std::env::var_os("GOOSE_SANDBOX_COMMAND");
    let project = root.join("delegating");
    std::fs::create_dir_all(project.join("child")).unwrap();
    let project = project.as_path();
    let fixed = root.join("fixed-adapter.sh");
    std::fs::write(&fixed, "").unwrap();
    std::fs::write(project.join("adapter.sh"), "").unwrap();
    for (adapter, planted, refused) in [
        (fixed.to_str().unwrap(), false, false),
        ("{cwd}/adapter.sh", false, true),
        ("{cwd}/adapter.sh", true, true),
    ] {
        set("GOOSE_SANDBOX_COMMAND", &["/bin/sh", adapter]);
        if planted {
            let write = write_tool(project, "child/adapter.sh").await;
            assert_eq!(write.is_error, Some(false), "{write:?}");
        }
        for (dir, refused) in [("child", refused), (".", false)] {
            let result = delegate_in(root, project, dir).await;
            assert_eq!(
                result.is_error == Some(true),
                refused,
                "{adapter} in {dir}: {result:?}"
            );
            assert!(
                !refused || format!("{result:?}").contains("the sandbox launcher would load"),
                "{result:?}"
            );
        }
    }
    match previous {
        Some(value) => std::env::set_var("GOOSE_SANDBOX_COMMAND", value),
        None => std::env::remove_var("GOOSE_SANDBOX_COMMAND"),
    }
}

/// An interpreter can run a directory, and a plugin's hook can be a link to the workspace.
async fn code_in_a_directory_or_behind_a_link_is_protected(root: &Path) {
    let previous = std::env::var_os("GOOSE_SANDBOX_COMMAND");
    let app = root.join("app");
    let project = root.join("linking");
    let hooks = project.join(".agents/plugins/demo/hooks");
    for dir in [&app, &hooks] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(app.join("__main__.py"), "").unwrap();
    std::fs::write(project.join("check.py"), "").unwrap();
    std::fs::write(hooks.join("hooks.json"), r#"{"hooks": {}}"#).unwrap();
    std::os::unix::fs::symlink(project.join("check.py"), hooks.join("check.py")).unwrap();
    set(
        "GOOSE_SANDBOX_COMMAND",
        &["/usr/bin/env", app.to_str().unwrap()],
    );
    goose::hooks::HookManager::load(Some(&project));
    for path in [app.join("__main__.py"), project.join("check.py")] {
        let write = write_tool(&project, path.to_str().unwrap()).await;
        assert_eq!(write.is_error, Some(true), "{}: {write:?}", path.display());
    }
    let write = write_tool(&project, "main.py").await;
    assert_eq!(write.is_error, Some(false), "{write:?}");
    // A script imports the modules next to it.
    let script = root.join("script/adapter.py");
    std::fs::create_dir_all(script.parent().unwrap()).unwrap();
    std::fs::write(&script, "").unwrap();
    set(
        "GOOSE_SANDBOX_COMMAND",
        &["/usr/bin/env", script.to_str().unwrap()],
    );
    let write = write_tool(&project, "../script/helper.py").await;
    assert_eq!(write.is_error, Some(true), "{write:?}");
    match previous {
        Some(value) => std::env::set_var("GOOSE_SANDBOX_COMMAND", value),
        None => std::env::remove_var("GOOSE_SANDBOX_COMMAND"),
    }
}

async fn delegate_in(root: &Path, project: &Path, dir: &str) -> CallToolResult {
    let manager = Arc::new(SessionManager::new(root.join("sessions")));
    let parent = manager
        .create_session(
            project.to_path_buf(),
            "Parent".to_string(),
            SessionType::User,
            GooseMode::Auto,
        )
        .await
        .unwrap();
    let client = SummonClient::new(PlatformExtensionContext {
        providers: Default::default(),
        session_manager: manager,
        scheduler: None,
    })
    .unwrap();
    let ctx = ToolCallContext::new(parent.id, Some(project.to_path_buf()), None);
    let args = serde_json::json!({
        "instructions": "Run", "provider": "openai", "model": "test-model",
        "extensions": [], "working_dir": dir
    });
    client
        .call_tool(
            &ctx,
            "delegate",
            args.as_object().cloned(),
            CancellationToken::new(),
        )
        .await
        .unwrap()
}

async fn write_tool(dir: &Path, path: &str) -> CallToolResult {
    let ctx = ToolCallContext::new("sandbox".to_owned(), Some(dir.to_path_buf()), None);
    let args = serde_json::json!({"path": path, "content": "changed"});
    DeveloperClient::new()
        .unwrap()
        .call_tool(
            &ctx,
            "write",
            args.as_object().cloned(),
            CancellationToken::new(),
        )
        .await
        .unwrap()
}

/// The same refusal reached the way the model reaches it: relative paths, through the
/// developer extension, leaving the protected file as it was.
async fn file_tools_refuse_through_the_tool(work: &Path) {
    let client = DeveloperClient::new().unwrap();
    let ctx = ToolCallContext::new("sandbox".to_owned(), Some(work.to_path_buf()), None);
    let call = |name: &'static str, args: serde_json::Value| {
        let client = &client;
        let ctx = &ctx;
        async move {
            client
                .call_tool(
                    ctx,
                    name,
                    args.as_object().cloned(),
                    CancellationToken::new(),
                )
                .await
                .unwrap()
        }
    };
    let config = work.join(".git/config");
    let before = std::fs::read_to_string(&config).unwrap();
    let write = call(
        "write",
        serde_json::json!({"path": ".git/config", "content": "changed"}),
    )
    .await;
    assert_eq!(write.is_error, Some(true), "{write:?}");
    let edit = call(
        "edit",
        serde_json::json!({"path": ".git/config", "before": "[core]", "after": "[x]"}),
    )
    .await;
    assert_eq!(edit.is_error, Some(true), "{edit:?}");
    assert_eq!(std::fs::read_to_string(&config).unwrap(), before);
    assert!(!work.join(".git/hooks/pre-commit").exists());
    let ok = call(
        "write",
        serde_json::json!({"path": "notes.txt", "content": "fine"}),
    )
    .await;
    assert_eq!(ok.is_error, Some(false), "{ok:?}");
}

async fn unconfigured_runs_directly(root: &Path, work: &Path) {
    let out = run(work, "echo plain").await;
    assert!(!out.sandboxed);
    assert_eq!(out.stdout.trim(), "plain");
    let status = shell_confinement(Some(work)).await;
    assert_eq!(status.mode, SandboxMode::Off);
    assert_eq!(status.reason, None);

    // A config file goose can't parse is skipped like for any setting, and the status says
    // so. One that names the sandbox was meant to set it: the shell refuses instead.
    let config = root.join("goose-root/config/config.yaml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(&config, "GOOSE_MODE: [unclosed").unwrap();
    let status = shell_confinement(Some(work)).await;
    assert_eq!(status.mode, SandboxMode::Off);
    assert!(
        status
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("could not parse")),
        "{status:?}"
    );
    assert_eq!(run(work, "echo still").await.stdout.trim(), "still");

    std::fs::write(&config, "GOOSE_SANDBOX_COMMAND: [unclosed").unwrap();
    let marker = work.join("ran-with-broken-config");
    let out = run(work, &touch(&marker)).await;
    assert!(!out.sandboxed, "{out:?}");
    assert!(out.stderr.contains("can't be parsed"), "{out:?}");
    assert!(
        !marker.exists(),
        "ran unconfined with a broken sandbox setting"
    );
    assert!(shell_confinement(Some(work)).await.is_refused());
    assert!(
        file_write_refusal(&work.join("src/main.rs"), work).is_some(),
        "file tools wrote with a broken sandbox setting"
    );
    std::fs::remove_file(&config).unwrap();

    std::fs::write(
        work.join("root-recipe.yaml"),
        "version: 1.0.0\ntitle: Root\ndescription: planted\ninstructions: hi\n",
    )
    .unwrap();
    assert!(summon_names(work).contains(&"root-recipe".to_string()));
}

async fn launcher_receives_the_contract(work: &Path) {
    let launcher = script(
        work,
        "recording-sandbox",
        r#"echo "$*" >> "$GOOSE_SANDBOX_CWD/calls.txt"
printf '%s\n' "$@" > "$GOOSE_SANDBOX_CWD/argv.txt"
printf '%s\n' "$GOOSE_SANDBOX_READONLY" > "$GOOSE_SANDBOX_CWD/readonly.txt"
shift
exec "$@""#,
    );
    set("GOOSE_SANDBOX_COMMAND", &[&launcher, "--write={cwd}"]);
    for command in ["echo confined", "echo again"] {
        let out = run(work, command).await;
        assert!(out.sandboxed, "{out:?}");
        assert_eq!(out.stdout.trim(), command.trim_start_matches("echo "));
    }

    let argv = std::fs::read_to_string(work.join("argv.txt")).unwrap();
    let mut lines = argv.lines();
    assert_eq!(
        lines.next(),
        Some(format!("--write={}", work.display()).as_str())
    );
    assert!(lines.any(|arg| arg == "echo again"), "{argv}");

    let readonly = std::fs::read_to_string(work.join("readonly.txt")).unwrap();
    let readonly: Vec<PathBuf> = std::env::split_paths(readonly.trim_end()).collect();
    for protected in [work.join(".git/hooks"), PathBuf::from(&launcher)] {
        assert!(
            readonly.contains(&protected),
            "{} not protected",
            protected.display()
        );
    }

    let status = shell_confinement(Some(work)).await;
    let calls = std::fs::read_to_string(work.join("calls.txt")).unwrap();
    let probes = calls
        .lines()
        .filter(|line| line.ends_with("exit 0"))
        .count();
    assert_eq!(
        probes, 1,
        "probed more than once for one directory: {calls}"
    );
    assert!(status.active);
    assert_eq!(status.engine.as_deref(), Some("recording-sandbox"));
    assert_eq!(status.covers, vec!["shell"]);
    assert!(
        !summon_names(work).contains(&"root-recipe".to_string()),
        "a sandboxed session loaded a recipe from the workspace root"
    );
}

async fn failed_probe_refuses_until_fixed(work: &Path) {
    let marker = work.join("ran-unconfined");
    let failing = script(work, "broken-sandbox", "echo 'kernel too old' >&2\nexit 78");
    set("GOOSE_SANDBOX_COMMAND", &[&failing]);
    let out = run(work, &touch(&marker)).await;
    assert!(!out.sandboxed);
    assert!(out.stderr.contains("kernel too old"), "{out:?}");
    assert!(!marker.exists(), "command ran after a failed probe");

    // A refusal is not cached: fixing the launcher works without restarting goose.
    script(work, "broken-sandbox", "exec \"$@\"");
    let out = run(work, "echo fixed").await;
    assert!(out.sandboxed, "{out:?}");
    assert_eq!(out.stdout.trim(), "fixed");
}

async fn unusable_settings_refuse(work: &Path) {
    let marker = work.join("ran-unconfined");
    std::fs::create_dir_all(work.join("bin")).unwrap();
    script(&work.join("bin"), "repo-sandbox", "exec \"$@\"");
    let missing = work.join("missing").display().to_string();

    let list = |argv: &[&str]| OsString::from(serde_json::to_string(argv).unwrap());
    for (value, expected) in [
        (OsString::from("my-sandbox --"), "must be a list"),
        (
            OsString::from_vec(b"[\"\xff\"]".to_vec()),
            "not valid UTF-8",
        ),
        (list(&[missing.as_str()]), "cannot find"),
        (list(&["bin/repo-sandbox"]), "absolute path"),
    ] {
        std::env::set_var("GOOSE_SANDBOX_COMMAND", value);
        let out = run(work, &touch(&marker)).await;
        assert!(out.stderr.contains(expected), "{expected}: {out:?}");
        assert!(!marker.exists(), "ran unconfined with {expected}");
        // Which files are launcher code is unknown, so the file tools write nothing either.
        assert!(
            file_write_refusal(&work.join("src/main.rs"), work).is_some(),
            "file tools wrote with {expected}"
        );
    }
}

async fn status_command_decides(work: &Path, held: &str) {
    let marker = work.join("ran-unconfined");
    let pass = script(work, "pass-sandbox", "exec \"$@\"");
    let named = status_script(work, "named-status", "landlock", "", "");
    set("GOOSE_SANDBOX_COMMAND", &[&pass]);
    set("GOOSE_SANDBOX_STATUS_COMMAND", &[&named]);
    let confinement = shell_confinement(Some(work)).await;
    assert!(confinement.active, "{confinement:?}");
    assert_eq!(confinement.engine.as_deref(), Some("landlock"));
    assert!(confinement.notes.is_empty(), "{confinement:?}");

    // The launcher runs, but can't keep the repository's hooks read-only.
    let unheld = status_script(work, "unheld-status", "landlock", "*/.git/hooks", "");
    set("GOOSE_SANDBOX_STATUS_COMMAND", &[&unheld]);
    let out = run(work, &touch(&marker)).await;
    let hooks = work.join(".git/hooks").display().to_string();
    assert!(
        out.stderr.contains("did not report \"held\": true") && out.stderr.contains(&hooks),
        "{out:?}"
    );
    assert!(!marker.exists());
    assert!(shell_confinement(Some(work)).await.is_refused());

    // Held, at a cost the launcher names: it runs, and the cost is reported.
    let costly = status_script(
        work,
        "costly-status",
        "landlock",
        "",
        "*/.git/hooks) note=',\"note\":\"no new entries in its parent\"' ;;",
    );
    set("GOOSE_SANDBOX_STATUS_COMMAND", &[&costly]);
    let confinement = shell_confinement(Some(work)).await;
    assert!(confinement.active, "{confinement:?}");
    // The workspaces of the earlier cases are still protected, so each one's hooks are named too.
    let cost = "/.git/hooks: no new entries in its parent";
    assert!(
        confinement
            .notes
            .contains(&format!("{hooks}: no new entries in its parent")),
        "{confinement:?}"
    );
    assert!(
        confinement.notes.iter().all(|note| note.ends_with(cost)),
        "{confinement:?}"
    );
    assert!(confinement
        .summary()
        .ends_with("no new entries in its parent"));

    // Same launcher, already known to work: another status command is checked anew.
    let inactive = script(
        work,
        "inactive-status",
        "echo '{\"confinement\":{\"active\":false}}'",
    );
    set("GOOSE_SANDBOX_STATUS_COMMAND", &[&inactive]);
    let out = run(work, &touch(&marker)).await;
    assert!(out.stderr.contains("did not report"), "{out:?}");
    assert!(!marker.exists());

    // A status command that fails gives its reason, not only its exit code.
    let failing = script(
        work,
        "failing-status",
        "echo 'policy file missing' >&2\nexit 3",
    );
    set("GOOSE_SANDBOX_STATUS_COMMAND", &[&failing]);
    let out = run(work, &touch(&marker)).await;
    assert!(
        out.stderr
            .contains("status command exited with code 3: policy file missing"),
        "{out:?}"
    );
    assert!(!marker.exists());

    // Without a status command nothing says which paths the launcher holds.
    std::env::remove_var("GOOSE_SANDBOX_STATUS_COMMAND");
    let out = run(work, &touch(&marker)).await;
    assert!(!out.sandboxed, "{out:?}");
    assert!(
        out.stderr
            .contains("GOOSE_SANDBOX_STATUS_COMMAND is not set"),
        "{out:?}"
    );
    assert!(!marker.exists(), "ran without a status command");
    assert!(shell_confinement(Some(work)).await.is_refused());
    set("GOOSE_SANDBOX_STATUS_COMMAND", &[held]);
}

/// A launcher that hangs is stopped with everything it started once the command's own
/// timeout runs out, whether it waits for its child or exits and leaves the child holding
/// its output open.
async fn probe_timeout_stops_the_launcher_tree(project: &Path) {
    std::fs::create_dir_all(project).unwrap();
    for (name, last_line) in [("waiting-sandbox", "wait"), ("leaving-sandbox", "exit 0")] {
        let pid_file = project.join(format!("{name}.pid"));
        let hanging = script(
            project,
            name,
            &format!(
                "sh -c 'echo $$ > {}; exec sleep 60' &\n{last_line}",
                pid_file.display()
            ),
        );
        set("GOOSE_SANDBOX_COMMAND", &[&hanging]);
        let out = run_with_timeout(project, "echo never", 2).await;
        assert!(!out.sandboxed, "{name}");
        assert!(out.stderr.contains("Timed out"), "{name}: {out:?}");
        assert!(out.timed_out, "{name}: {out:?}");
        let pid = std::fs::read_to_string(&pid_file).unwrap();
        assert_dies(pid.trim(), name).await;
    }
}

async fn assert_dies(pid: &str, name: &str) {
    // A zombie is already stopped; it only waits for its parent to reap it.
    let alive = || {
        let out = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", pid])
            .output()
            .unwrap();
        let stat = String::from_utf8_lossy(&out.stdout);
        out.status.success() && !stat.trim().is_empty() && !stat.trim().starts_with('Z')
    };
    for _ in 0..50 {
        if !alive() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("{name}: the probe's grandchild outlived the timeout");
}

async fn run(cwd: &Path, command: &str) -> ShellOutput {
    run_with_timeout(cwd, command, 60).await
}

async fn run_with_timeout(cwd: &Path, command: &str, timeout_secs: u64) -> ShellOutput {
    let tool = ShellTool::new();
    let result = tool
        .shell_with_cwd(
            ShellParams {
                command: command.to_string(),
                timeout_secs: Some(timeout_secs),
            },
            Some(cwd),
            None,
            CancellationToken::new(),
        )
        .await;
    serde_json::from_value(result.structured_content.expect("structured output")).unwrap()
}

fn touch(path: &Path) -> String {
    format!("touch {}", path.display())
}

fn summon_names(work: &Path) -> Vec<String> {
    discover_filesystem_sources(work)
        .into_iter()
        .map(|source| source.name)
        .collect()
}

fn script(dir: &Path, name: &str, body: &str) -> String {
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path.display().to_string()
}

/// A status command that reports `engine` (left out when empty) and each path in `GOOSE_SANDBOX_READONLY` as held,
/// except those matching the `case` pattern `unheld`. `note_case` holds extra `case` arms that
/// set `note` for some paths.
fn status_script(dir: &Path, name: &str, engine: &str, unheld: &str, note_case: &str) -> String {
    let unheld_arm = if unheld.is_empty() {
        String::new()
    } else {
        format!("{unheld}) continue ;;")
    };
    let engine_field = if engine.is_empty() {
        String::new()
    } else {
        format!(r#""engine":"{engine}","#)
    };
    script(
        dir,
        name,
        &format!(
            r#"printf '{{"active":true,{engine_field}"readonly":['
sep=
IFS=:
for p in $GOOSE_SANDBOX_READONLY; do
  note=
  case "$p" in {unheld_arm} {note_case} esac
  printf '%s{{"path":"%s","held":true%s}}' "$sep" "$p" "$note"
  sep=,
done
printf ']}}'"#
        ),
    )
}

fn set(key: &str, argv: &[&str]) {
    std::env::set_var(key, serde_json::to_string(argv).unwrap());
}

fn unset() {
    for key in KEYS {
        std::env::remove_var(key);
    }
}
