//! Kory router CLI commands, shared between `kory` top-level / `kory router` subcommands
//! and the internal test CLI runner.

use std::path::{Path, PathBuf};

use clap::{Parser, Subcommand};

use crate::config::Config;

#[derive(Parser, Debug)]
#[command(
    name = "kory",
    version,
    about = "Kory ACP session router over (agent, model) candidates"
)]
pub struct StandaloneRouterCli {
    #[command(subcommand)]
    pub command: RouterCommand,
}

#[derive(Subcommand, Debug, Clone)]
pub enum RouterCommand {
    /// Serve the Kory router as an ACP agent on stdio.
    Serve {
        /// Path to the YAML configuration file.
        #[arg(long)]
        config: Option<PathBuf>,
    },
    #[command(flatten)]
    Sub(RouterSubcommand),
}

#[derive(Subcommand, Debug, Clone)]
pub enum RouterSubcommand {
    /// Resolve explicit config, KORY_ROUTER_CONFIG / ROUTER_ACP_CONFIG, nearest project overlay,
    /// or the user's default file. Prints the selected absolute path.
    ConfigPath {
        #[arg(long)]
        config: Option<PathBuf>,
        #[arg(long)]
        cwd: Option<PathBuf>,
    },
    /// Keep router-owned account usage snapshots current for hosts that also
    /// run provider adapters directly, without an active router conversation.
    UsageMonitor {
        /// Path to the router configuration file. Reloaded before each poll.
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Read sanitized router account status without spawning provider adapters.
    AccountStatus {
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Sign Kory in to one remote server from the project's `.mcp.json`
    /// (OAuth + PKCE in the browser). Every agent family's sessions then share
    /// that sign-in.
    McpLogin {
        /// The server's name in the project's `.mcp.json`.
        server: Option<String>,
        /// Project directory whose `.mcp.json` names the server (default: the
        /// current directory; the nearest file up to the git root is used).
        #[arg(long)]
        project: Option<PathBuf>,
        /// Sign in to this MCP URL directly instead of a project entry.
        #[arg(long)]
        url: Option<String>,
        /// Print the sign-in URL without opening a browser.
        #[arg(long)]
        no_browser: bool,
        /// Host-delegated sign-in, step one: use this redirect URI instead of
        /// a loopback listener and print `{url, expiresAt}` as JSON.
        #[arg(long, conflicts_with = "callback_url")]
        redirect_uri: Option<String>,
        /// Host-delegated sign-in, step two: the full URL the browser was
        /// redirected to. Prints the server's status as JSON.
        #[arg(long)]
        callback_url: Option<String>,
    },
    /// Forget Kory's sign-in for one project MCP server (or `--url`).
    McpLogout {
        server: Option<String>,
        #[arg(long)]
        project: Option<PathBuf>,
        #[arg(long)]
        url: Option<String>,
    },
    /// Print the project's `.mcp.json` servers as JSON: how Kory's
    /// broker handles each one and its sign-in state.
    McpStatus {
        #[arg(long)]
        project: Option<PathBuf>,
        /// Router configuration whose `mcp_credential_command` may serve a
        /// server the router has no sign-in for.
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Call one tool on a project MCP server with Kory's own sign-in and
    /// print the tool's result object as JSON on stdout.
    McpCall {
        /// The server's name in the project's `.mcp.json` (or any name with --url).
        server: String,
        /// The tool to call.
        tool: String,
        /// The tool arguments as one JSON object.
        #[arg(long, default_value = "{}")]
        args: String,
        /// Project directory whose `.mcp.json` names the server (default: the
        /// current directory; the nearest file up to the git root is used).
        #[arg(long)]
        project: Option<PathBuf>,
        /// Call this MCP URL directly instead of a project entry.
        #[arg(long)]
        url: Option<String>,
        /// Bound on the whole call, in milliseconds.
        #[arg(long, default_value_t = 20_000)]
        timeout_ms: u64,
        /// Router configuration whose `mcp_credential_command` supplies a
        /// bearer when the router has no sign-in.
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Print the router configuration as JSON: `{revision, config, effective}`.
    ConfigShow {
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Replace the router configuration with the JSON document on stdin.
    /// Account entries stay as the router wrote them. Prints `{revision,
    /// config}`. Exit status 3 means it changed or is locked: re-read, retry.
    ConfigApply {
        #[arg(long)]
        config: Option<PathBuf>,
        /// Refuse the write unless the file is still at this revision.
        #[arg(long)]
        expect_revision: Option<String>,
        /// Validate and print the result without writing it.
        #[arg(long)]
        dry_run: bool,
    },
    /// Set one account's reserve percentages. Exit status 3: re-read, retry.
    AccountReserve {
        #[arg(long)]
        config: Option<PathBuf>,
        #[arg(long)]
        account: String,
        #[arg(long)]
        weekly: f64,
        #[arg(long)]
        session: f64,
    },
    /// Order one provider's accounts, first drained first. Name every
    /// connected account once. Exit status 3: re-read, retry.
    AccountOrder {
        #[arg(long)]
        config: Option<PathBuf>,
        #[arg(long)]
        provider: String,
        #[arg(long = "account", required = true)]
        accounts: Vec<String>,
    },
    /// Internal: access-only credential hook for a router-owned Grok adapter.
    #[command(hide = true)]
    CredentialToken {
        #[arg(long)]
        provider: String,
        #[arg(long)]
        directory: PathBuf,
        #[arg(long)]
        runtime_directory: PathBuf,
    },
    /// Internal: finish a credential rotation even if its caller disconnects.
    #[command(hide = true)]
    CredentialRepair {
        #[arg(long)]
        provider: String,
        #[arg(long)]
        directory: PathBuf,
        #[arg(long)]
        observed: String,
    },
    /// Send one message to a router session with no ACP client attached and
    /// stream the reply to stdout.
    Prompt {
        #[arg(long)]
        config: Option<PathBuf>,
        /// Router session id (`rtr-…`) or the provider session id one is
        /// pinned to. Omit to open a new session.
        #[arg(long)]
        session: Option<String>,
        /// Working directory for a new or reloaded session (default: cwd).
        #[arg(long)]
        cwd: Option<PathBuf>,
        /// Session mode to apply first, as a client would (e.g. `auto`).
        #[arg(long)]
        mode: Option<String>,
        /// The message to send.
        #[arg(long)]
        message: String,
    },
    /// Internal: stdio<->socket bridge for the delegate MCP server.
    #[command(hide = true)]
    McpDelegate {
        /// Unix-domain socket of the parent router.
        #[arg(long)]
        socket: PathBuf,
        /// Per-session token binding this helper to a router session.
        #[arg(long)]
        token: String,
    },
    /// Validate a configuration file and print the resolved candidates.
    CheckConfig {
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Print a configuration reduced to what differs from Kory's defaults.
    ConfigMinimize {
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Inspect the router session state database (routing decisions + token usage).
    Sessions {
        #[arg(long)]
        config: Option<PathBuf>,
        /// Show the interaction log for a specific router session id.
        #[arg(long)]
        session: Option<String>,
        /// Max sessions to list (default 20).
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Dump the full interaction log for one router session, including tool calls.
    Transcript {
        /// Path to the state DB (router.yaml's `state_file`, tilde-expanded).
        #[arg(long)]
        state: Option<PathBuf>,
        /// The router session id to dump.
        #[arg(long)]
        session: String,
        /// Max log entries to include (default: effectively unbounded).
        #[arg(long, default_value_t = 100_000)]
        limit: usize,
        /// Select one record kind before applying the limit (for example,
        /// managed_background_result to recover completed terminal diagnostics).
        #[arg(long)]
        kind: Option<String>,
    },
    /// Print the state DB's size facts as JSON. Read-only; no row counts.
    StateStats {
        /// Path to the state DB (router.yaml's `state_file`, tilde-expanded).
        #[arg(long)]
        state: Option<PathBuf>,
    },
    /// Rewrite the state DB with a full VACUUM and switch it to incremental auto_vacuum.
    StateCompact {
        /// Path to the state DB (router.yaml's `state_file`, tilde-expanded).
        #[arg(long)]
        state: Option<PathBuf>,
    },
    /// Report adoption of the ordinary scoped delegation directive.
    DelegationReport {
        #[arg(long)]
        config: Option<PathBuf>,
        /// Max prompted sessions to show (summary always covers all retained data).
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Resume a planner run whose router exited by moving its works, holds,
    /// queued operator input and pending wakes into another session's run.
    AdoptRun {
        /// Path to the state DB (router.yaml's `state_file`).
        #[arg(long)]
        state: Option<PathBuf>,
        /// The router session id whose run is adopted.
        #[arg(long)]
        from: String,
        /// The router session id that takes it over.
        #[arg(long)]
        into: String,
        /// Finish an earlier adoption instead: move only split works.
        #[arg(long)]
        split_works: bool,
    },
    /// Send an agent-origin message to any active router session, or inspect
    /// its delivery receipt. `planner-input` remains an alias.
    #[command(name = "send-input", alias = "planner-input")]
    SendInput {
        #[arg(long)]
        state: Option<PathBuf>,
        /// The router session, or a delegate session's state row `<parent>::delegate-<id>`.
        #[arg(long)]
        session: String,
        /// Stable caller-chosen id; retrying the same id never duplicates input.
        #[arg(long, required_unless_present_any = ["list", "drain"])]
        id: Option<String>,
        /// Expected checkout. Required for sending; ignored for status.
        #[arg(long, required_unless_present_any = ["status", "list"])]
        cwd: Option<PathBuf>,
        /// Read a UTF-8 message from this file (use - for stdin).
        #[arg(long, required_unless_present_any = ["status", "list", "delete", "drain"], conflicts_with_all = ["status", "list", "delete", "drain"])]
        message_file: Option<PathBuf>,
        /// Who is sending (e.g. "repair agent").
        #[arg(long = "from", requires = "message_file")]
        sender: Option<String>,
        /// Steer into a running turn at once.
        #[arg(long, requires = "message_file")]
        interrupt: bool,
        /// Send to (or read the status of a message sent to) the agent at this
        /// agent-network address, found through Kory Source. `--session` is the
        /// sender, `--cwd` its checkout, and `--status --id` takes the
        /// `message_id` the send reported.
        #[arg(long, conflicts_with_all = ["list", "delete", "drain", "sender"])]
        to_agent: Option<String>,
        /// Router configuration naming the `agent_networks` (for --to-agent).
        #[arg(long, requires = "to_agent")]
        config: Option<PathBuf>,
        /// Read delivery/acknowledgment metadata without modifying state.
        #[arg(long)]
        status: bool,
        /// List unresolved input metadata, including already-delivered input.
        #[arg(long, conflicts_with_all = ["status", "delete", "drain"])]
        list: bool,
        /// Withdraw --id from delivery/reconciliation (preview unless --apply).
        #[arg(long, conflicts_with_all = ["status", "drain"])]
        delete: bool,
        /// Withdraw unresolved agent inputs (preview unless --apply).
        #[arg(long, conflicts_with_all = ["status", "id"])]
        drain: bool,
        /// Explicitly include human-origin inputs in a withdrawal.
        #[arg(long)]
        include_human: bool,
        #[arg(long)]
        reason: Option<String>,
        /// Apply --delete/--drain; requires --reason. Never interrupts a turn.
        #[arg(long, requires = "reason")]
        apply: bool,
    },
    /// Read router-owned state through the versioned, read-only JSON boundary.
    StateQuery {
        /// Path to the router configuration file.
        #[arg(long)]
        config: Option<PathBuf>,
        #[command(subcommand)]
        query: StateQueryCommand,
    },
    /// Benchmark concurrent state writers. Prints one JSON report.
    #[command(hide = true)]
    StateBench {
        #[arg(long)]
        state: PathBuf,
        #[arg(long, default_value_t = 32)]
        processes: usize,
        #[arg(long, default_value_t = 10)]
        seconds: u64,
        #[arg(long, default_value_t = 8)]
        checkouts: usize,
        #[arg(long, default_value_t = 200)]
        rate: u64,
    },
    /// Internal: one `state-bench` worker process.
    #[command(hide = true)]
    StateBenchWorker {
        #[arg(long)]
        state: PathBuf,
        #[arg(long)]
        cwd: PathBuf,
        #[arg(long)]
        seconds: u64,
        #[arg(long)]
        rate: u64,
        #[arg(long)]
        seed: u64,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub enum StateQueryCommand {
    /// Version 1 of the stable JSON contract.
    V1 {
        #[command(subcommand)]
        query: StateQueryV1,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub enum StateQueryV1 {
    /// Compact work inventory, without loading or interrupting the planner owner.
    PlannerCensus {
        #[arg(long)]
        session: String,
        #[arg(long, default_value_t = 0)]
        offset: usize,
    },
    /// Current parent tool receipts beside the saved resume note, without touching the owner.
    ParentOperations {
        #[arg(long)]
        session: String,
        #[arg(long)]
        min_revision: u64,
    },
    /// Selected durable work records, without resuming or interrupting the owner.
    PlannerWorks {
        #[arg(long)]
        session: String,
        #[arg(long)]
        min_revision: u64,
        #[arg(long, required = true, num_args = 1..)]
        work: Vec<String>,
    },
    /// Session metadata, including its title when one exists.
    Session {
        #[arg(
            long,
            required_unless_present = "downstream",
            conflicts_with = "downstream"
        )]
        session: Option<String>,
        #[arg(long)]
        downstream: Option<String>,
        #[arg(long, requires = "downstream")]
        agent: Option<String>,
    },
    /// A session title without its full metadata record.
    Title {
        #[arg(long)]
        session: String,
    },
    /// Delegate child session panels for one or more parents.
    Delegates {
        #[arg(long, required = true, num_args = 1..)]
        session: Vec<String>,
        #[arg(long)]
        log_limit: Option<usize>,
        #[arg(long)]
        whole_log: Vec<String>,
        #[arg(long)]
        live_only: bool,
    },
    /// Selected session log rows. Pass --kind to select one log kind.
    Logs {
        #[arg(long)]
        session: String,
        #[arg(long, default_value_t = 100)]
        limit: usize,
        #[arg(long)]
        kind: Option<String>,
    },
    /// Usage and savings rows for an epoch-second range.
    Analytics {
        #[arg(long, alias = "from")]
        from_sec: Option<i64>,
        #[arg(long, alias = "to")]
        to_end_sec: Option<i64>,
    },
    /// Aggregate state health, including the configured retention window.
    Health,
    /// Ordinary delegation adoption report as stable JSON.
    DelegationReport {
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Chronological transcript lookup for a router session.
    Transcript {
        #[arg(long)]
        session: String,
        #[arg(long, default_value_t = 100_000)]
        limit: usize,
    },
}

#[cfg(unix)]
pub(crate) async fn termination_signal() {
    use tokio::signal::unix::{SignalKind, signal};
    let mut term = signal(SignalKind::terminate()).ok();
    let mut intr = signal(SignalKind::interrupt()).ok();
    let wait_term = async {
        match term.as_mut() {
            Some(s) => s.recv().await,
            None => std::future::pending().await,
        }
    };
    let wait_intr = async {
        match intr.as_mut() {
            Some(s) => s.recv().await,
            None => std::future::pending().await,
        }
    };
    tokio::select! { _ = wait_term => {}, _ = wait_intr => {} }
}

fn mcp_target(
    project: Option<PathBuf>,
    server: Option<String>,
    url: Option<String>,
) -> anyhow::Result<crate::mcp_oauth::RemoteServer> {
    let project = project.unwrap_or(std::env::current_dir()?);
    crate::mcp_oauth::resolve_target(&project, server.as_deref(), url.as_deref())
        .map_err(|e| anyhow::anyhow!(e))
}

fn resolve_config(explicit: Option<&Path>) -> anyhow::Result<(PathBuf, bool)> {
    let cwd = std::env::current_dir()?;
    let has_env = std::env::var_os(crate::project_config::CONFIG_ENV).is_some()
        || std::env::var_os(crate::project_config::LEGACY_CONFIG_ENV).is_some();
    let path = crate::project_config::select(explicit, &cwd).map_err(anyhow::Error::msg)?;
    Ok((path, explicit.is_some() || has_env))
}

fn load_selected_config(explicit: Option<&Path>) -> anyhow::Result<(PathBuf, Config)> {
    let (path, is_explicit) = resolve_config(explicit)?;
    let cfg = if is_explicit {
        Config::from_file(&path)?
    } else {
        Config::load_or_default(&path)?
    };
    Ok((path, cfg))
}

fn resolve_state_path(state: Option<PathBuf>) -> PathBuf {
    match state {
        Some(path) => crate::config::expand_tilde(&path),
        None => crate::local_state::default_state_file(),
    }
}

fn init_stderr_tracing(default_filter: &str) {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| default_filter.into()),
        )
        .with_writer(std::io::stderr)
        .try_init();
}

pub fn main_entry() -> anyhow::Result<()> {
    crate::transport::raise_open_file_limit();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let cli = StandaloneRouterCli::parse();
    runtime.block_on(execute(cli.command))
}

pub async fn execute(command: RouterCommand) -> anyhow::Result<()> {
    crate::transport::raise_open_file_limit();
    match command {
        RouterCommand::Serve { config } => {
            let (config_path, is_explicit) = resolve_config(config.as_deref())?;
            init_stderr_tracing("kory_router=info,router_acp=info");
            match crate::accounts::adopt_seat_directories(&config_path) {
                Ok(report) => report.iter().for_each(|line| tracing::info!("{line}")),
                Err(err) => tracing::warn!("{err}"),
            }
            match crate::accounts::merge_same_login_accounts(&config_path) {
                Ok(report) => report.iter().for_each(|line| tracing::info!("{line}")),
                Err(err) => tracing::warn!("{err}"),
            }
            let cfg = if is_explicit {
                Config::from_file(&config_path)?
            } else {
                Config::load_or_default(&config_path)?
            };
            crate::local_state::migrate(&cfg);
            export_router_env(&config_path);
            #[cfg(unix)]
            tokio::spawn(async {
                termination_signal().await;
                crate::transport::kill_all_downstreams();
                std::process::exit(130);
            });
            let result = crate::session::serve(cfg, crate::transport::stdio_lines()).await;
            crate::transport::kill_all_downstreams();
            match result {
                Ok(()) => Ok(()),
                Err(e) if crate::transport::is_disconnect(&e) => {
                    tracing::info!("client disconnected; shutting down");
                    Ok(())
                }
                Err(e) => Err(anyhow::anyhow!("router exited with error: {e}")),
            }
        }
        RouterCommand::Sub(sub) => execute_subcommand(sub).await,
    }
}

pub async fn execute_subcommand(command: RouterSubcommand) -> anyhow::Result<()> {
    crate::transport::raise_open_file_limit();
    match command {
        RouterSubcommand::ConfigPath { config, cwd } => {
            let cwd = match cwd {
                Some(cwd) => std::path::absolute(cwd)?,
                None => std::env::current_dir()?,
            };
            let path = crate::project_config::select(config.as_deref(), &cwd)
                .map_err(anyhow::Error::msg)?;
            println!("{}", path.display());
            Ok(())
        }
        RouterSubcommand::AccountStatus { config } => {
            let (_, cfg) = load_selected_config(config.as_deref())?;
            println!("{}", crate::account_usage::status(&cfg));
            Ok(())
        }
        RouterSubcommand::McpLogin {
            server,
            project,
            url,
            no_browser,
            redirect_uri,
            callback_url,
        } => {
            use crate::mcp_oauth;
            let target = mcp_target(project, server, url)?;
            let result = match (redirect_uri, callback_url) {
                (Some(uri), _) => mcp_oauth::login_start(&target, &uri)
                    .await
                    .map(|v| v.to_string()),
                (_, Some(url)) => mcp_oauth::login_finish(&target, &url)
                    .await
                    .map(|v| v.to_string()),
                _ => mcp_oauth::login_interactive(&target, !no_browser).await,
            };
            println!("{}", result.map_err(|e| anyhow::anyhow!(e))?);
            Ok(())
        }
        RouterSubcommand::McpLogout {
            server,
            project,
            url,
        } => {
            let target = mcp_target(project, server, url)?;
            let message = crate::mcp_oauth::logout(&target).map_err(|e| anyhow::anyhow!(e))?;
            println!("{message}");
            Ok(())
        }
        RouterSubcommand::McpStatus { project, config } => {
            let project = project.unwrap_or(std::env::current_dir()?);
            let root = crate::mcp_oauth::store_root();
            let helper = mcp_credential_command(config.as_deref())?;
            println!(
                "{}",
                crate::mcp_oauth::project_status_json(&project, &root, helper.as_ref()).await
            );
            Ok(())
        }
        RouterSubcommand::McpCall {
            server,
            tool,
            args,
            project,
            url,
            timeout_ms,
            config,
        } => {
            let helper = mcp_credential_command(config.as_deref())?;
            let arguments: serde_json::Value = serde_json::from_str(&args)
                .ok()
                .filter(serde_json::Value::is_object)
                .ok_or_else(|| anyhow::anyhow!("--args must be one JSON object"))?;
            let target = mcp_target(project, Some(server), url)?;
            let root = crate::mcp_oauth::store_root();
            let outcome = crate::mcp_broker::call_tool(
                &root,
                helper,
                &target,
                &tool,
                &arguments,
                std::time::Duration::from_millis(timeout_ms),
            )
            .await;
            match outcome {
                Ok(call) => {
                    println!("{}", call.result);
                    if call.is_error {
                        std::process::exit(4);
                    }
                    Ok(())
                }
                Err(failure) => {
                    eprintln!("kory mcp-call: {}", failure.message());
                    std::process::exit(failure.exit_code());
                }
            }
        }
        RouterSubcommand::ConfigShow { config } => {
            let (path, _) = resolve_config(config.as_deref())?;
            admin_output(crate::config_admin::show(&path))
        }
        RouterSubcommand::ConfigApply {
            config,
            expect_revision,
            dry_run,
        } => {
            let (path, _) = resolve_config(config.as_deref())?;
            let mut input = String::new();
            std::io::Read::read_to_string(&mut std::io::stdin(), &mut input)?;
            let proposed: serde_json::Value = serde_json::from_str(&input)?;
            admin_output(crate::config_admin::apply(
                &path,
                proposed,
                expect_revision.as_deref(),
                dry_run,
            ))
        }
        RouterSubcommand::AccountReserve {
            config,
            account,
            weekly,
            session,
        } => {
            let (path, _) = resolve_config(config.as_deref())?;
            let result = crate::config_admin::set_reserve(&path, &account, weekly, session);
            if let Ok(shown) = &result
                && let Some(shadow) = shown.get("shadowedBy")
            {
                eprintln!(
                    "warning: {} sets {account}'s reserve_capacity to {}; a router started in \
                     this directory reads that file, so this change does not apply there",
                    shadow["path"].as_str().unwrap_or("a project overlay"),
                    shadow["reserveCapacity"]
                );
            }
            admin_output(result)
        }
        RouterSubcommand::AccountOrder {
            config,
            provider,
            accounts,
        } => {
            let (path, _) = resolve_config(config.as_deref())?;
            admin_output(crate::config_admin::set_order(&path, &provider, &accounts))
        }
        RouterSubcommand::CredentialToken {
            provider,
            directory,
            runtime_directory,
        } => {
            let token = crate::credentials::token_for_helper(
                &provider,
                &directory,
                std::env::var("GROK_AUTH_EXPIRED").as_deref() == Ok("1"),
                &runtime_directory,
            )
            .await
            .map_err(anyhow::Error::msg)?;
            println!("{token}");
            Ok(())
        }
        RouterSubcommand::CredentialRepair {
            provider,
            directory,
            observed,
        } => {
            let result = crate::credentials::repair_for_helper(&provider, &directory, &observed)
                .await
                .map_err(anyhow::Error::msg)?;
            anyhow::ensure!(
                result == crate::credentials::RepairOutcome::Repaired,
                "Credential repair unavailable"
            );
            Ok(())
        }
        RouterSubcommand::UsageMonitor { config } => {
            let (config_path, _) = resolve_config(config.as_deref())?;
            init_stderr_tracing("kory_router=info,router_acp=info");
            #[cfg(unix)]
            {
                tokio::select! {
                    result = crate::usage::monitor(config_path) => result,
                    _ = termination_signal() => Ok(()),
                }
            }
            #[cfg(not(unix))]
            crate::usage::monitor(config_path).await
        }
        RouterSubcommand::Prompt {
            config,
            session,
            cwd,
            mode,
            message,
        } => {
            let (config_path, is_explicit) = resolve_config(config.as_deref())?;
            init_stderr_tracing("kory_router=warn,router_acp=warn");
            match crate::accounts::adopt_seat_directories(&config_path) {
                Ok(report) => report.iter().for_each(|line| tracing::info!("{line}")),
                Err(err) => tracing::warn!("{err}"),
            }
            match crate::accounts::merge_same_login_accounts(&config_path) {
                Ok(report) => report.iter().for_each(|line| tracing::info!("{line}")),
                Err(err) => tracing::warn!("{err}"),
            }
            let cfg = if is_explicit {
                Config::from_file(&config_path)?
            } else {
                Config::load_or_default(&config_path)?
            };
            crate::local_state::migrate(&cfg);
            export_router_env(&config_path);
            let cwd = match cwd {
                Some(cwd) => cwd,
                None => std::env::current_dir()?,
            };
            let result = crate::headless::run(
                cfg,
                crate::headless::PromptOptions {
                    session,
                    cwd,
                    message,
                    mode,
                },
            )
            .await;
            crate::transport::kill_all_downstreams();
            match result {
                Ok(Some(stop)) => {
                    eprintln!("kory: turn ended ({stop:?})");
                    Ok(())
                }
                Ok(None) => std::process::exit(130),
                Err(e) => Err(anyhow::anyhow!("prompt failed: {e}")),
            }
        }
        RouterSubcommand::McpDelegate { socket, token } => {
            crate::delegate_mcp::run_helper(&socket, &token)
                .await
                .map_err(|e| anyhow::anyhow!("mcp-delegate bridge failed: {e}"))
        }
        RouterSubcommand::ConfigMinimize { config } => {
            let (path, _) = resolve_config(config.as_deref())?;
            let raw = std::fs::read_to_string(&path)?;
            print!("{}", Config::minimize_yaml(&raw)?);
            Ok(())
        }
        RouterSubcommand::CheckConfig { config } => {
            let (_, cfg) = load_selected_config(config.as_deref())?;
            let scores =
                crate::candidate::ScoreTable::configured(&cfg).map_err(anyhow::Error::msg)?;
            let cfg = crate::model_discovery::cached_view(cfg, scores);
            println!("configuration OK: {} agent(s)", cfg.agents.len());
            println!("{}", crate::model_catalog::status_line(&cfg));
            for id in cfg.declared_candidates() {
                let manual = if cfg.auto_eligible(&id) {
                    ""
                } else {
                    "  (explicit selection only)"
                };
                let pinned = match cfg.pinned_version(&id) {
                    Some(version) => format!("  → pinned version {}", version.api_model),
                    None => String::new(),
                };
                let provisional = match cfg.model_config(&id).and_then(|m| m.provisional.as_ref()) {
                    Some(p) => format!("  (provisional: {}'s numbers)", p.inherited_from),
                    None => String::new(),
                };
                println!("  candidate: {id}{manual}{pinned}{provisional}");
            }
            Ok(())
        }
        RouterSubcommand::Sessions {
            config,
            session,
            limit,
        } => {
            let (_, cfg) = load_selected_config(config.as_deref())?;
            let state = crate::state::StateStore::load(&cfg.state_file, cfg.retention());
            match session {
                Some(sid) => {
                    let Some(s) = state.get(&sid) else {
                        anyhow::bail!("no such session: {sid}");
                    };
                    println!("session {sid}");
                    println!("  candidate : {}/{}", s.agent, s.model);
                    println!(
                        "  kind      : {}{}",
                        s.kind,
                        s.parent_session_id
                            .map(|p| format!(" (parent {p})"))
                            .unwrap_or_default()
                    );
                    if let Some(prior) = &s.prior_session_id {
                        println!("  switched  : from downstream session {prior}");
                    }
                    if let Some(l) = &s.run_label {
                        println!("  run_label : {l}");
                    }
                    if let Some(t) = &s.title {
                        println!("  title     : {t}");
                    }
                    println!(
                        "  tokens    : in {} / out {} / total {} · context {}",
                        s.tokens_input, s.tokens_output, s.tokens_total, s.context_used
                    );
                    if s.llm_requests_total > 0 {
                        println!(
                            "  requests  : {} LLM calls · API-equivalent cost ${:.6}",
                            s.llm_requests_total, s.llm_request_cost_usd
                        );
                    }
                    if let Some(r) = &s.routing {
                        println!(
                            "  why       : {}",
                            r.get("reason").and_then(|v| v.as_str()).unwrap_or("—")
                        );
                    }
                    println!("  --- log ---");
                    for e in state.log_for(&sid, limit.max(1)) {
                        let est = if e.tokens_estimated { "~" } else { "" };
                        println!(
                            "  [{}/{}] {}  (in {}{est} / out {}{est})",
                            e.role,
                            e.kind,
                            e.summary.replace('\n', " "),
                            e.tokens_input,
                            e.tokens_output
                        );
                    }
                }
                None => {
                    let mut rows = state.all();
                    rows.truncate(limit.max(1));
                    println!("{} session(s) (newest first):", rows.len());
                    for (id, s) in rows {
                        let tree = if s.parent_session_id.is_some() {
                            "  └─ "
                        } else {
                            ""
                        };
                        println!(
                            "{tree}{id}  {}/{}  [{}]  tok {}  {}",
                            s.agent,
                            s.model,
                            s.kind,
                            s.tokens_total,
                            s.title.as_deref().unwrap_or("")
                        );
                    }
                }
            }
            Ok(())
        }
        RouterSubcommand::Transcript {
            state,
            session,
            limit,
            kind,
        } => {
            let never_prune = crate::state::Retention {
                max_age: std::time::Duration::MAX,
            };
            let path = resolve_state_path(state);
            let state =
                crate::state::StateStore::open_readonly(&path, never_prune).map_err(|e| {
                    anyhow::anyhow!("cannot open router state {} read-only: {e}", path.display())
                })?;
            let file = state.file_for(&session);
            let kinds: Vec<&str> = kind.as_deref().into_iter().collect();
            let entries = match state.try_log_for(&session, limit.max(1), &kinds) {
                Ok(Some(entries)) => entries,
                Ok(None) => anyhow::bail!(
                    "no state file for session {session}: {} does not exist (wrong --state \
                     path, or the session never existed)",
                    file.display()
                ),
                Err(e) => {
                    anyhow::bail!("cannot read session {session} from {}: {e}", file.display())
                }
            };
            if entries.is_empty() {
                if let Some(kind) = kind {
                    println!(
                        "no {kind} records for session {session} in {}",
                        path.display()
                    );
                } else {
                    println!(
                        "no log entries for session {session} in {} (wrong --state path, or the \
                     session was pruned/never existed)",
                        path.display()
                    );
                }
                return Ok(());
            }
            println!(
                "transcript for session {session} ({} entries):\n",
                entries.len()
            );
            for e in entries {
                let est = if e.tokens_estimated { "~" } else { "" };
                let model = e.model.as_deref().unwrap_or("");
                println!(
                    "[{}/{}{}] {}  (in {}{est} / out {}{est})",
                    e.role,
                    e.kind,
                    if model.is_empty() {
                        String::new()
                    } else {
                        format!(" {model}")
                    },
                    e.summary.replace('\n', " "),
                    e.tokens_input,
                    e.tokens_output
                );
                if let Some(detail) = &e.detail {
                    println!("    detail: {detail}");
                }
            }
            Ok(())
        }
        RouterSubcommand::SendInput {
            state,
            session,
            id,
            cwd,
            message_file,
            sender,
            interrupt,
            to_agent,
            config,
            status,
            list,
            delete,
            drain,
            include_human,
            reason,
            apply,
        } => {
            use crate::{planner_input, session_input};
            let explicit_state = state.is_some();
            let path = resolve_state_path(state);
            if let Some(to) = to_agent {
                let (_, cfg) = load_selected_config(config.as_deref())?;
                let path = if explicit_state {
                    path
                } else {
                    crate::config::expand_tilde(&cfg.state_file)
                };
                let cwd = cwd.ok_or_else(|| anyhow::anyhow!("--to-agent requires --cwd"))?;
                let id = id.as_deref().expect("clap requires id");
                let report = if status {
                    crate::agent_network::remote_status(&cfg, &cwd, &to, id).await
                } else {
                    use std::io::Read;
                    let file = message_file.expect("clap requires a message file");
                    let reader: Box<dyn Read> = if file.as_os_str() == "-" {
                        Box::new(std::io::stdin())
                    } else {
                        Box::new(std::fs::File::open(file)?)
                    };
                    let mut message = String::new();
                    reader.take(65537).read_to_string(&mut message)?;
                    crate::agent_network::send_remote(
                        &cfg, &path, &session, &cwd, &to, id, &message, interrupt,
                    )
                    .await
                }
                .map_err(anyhow::Error::msg)?;
                println!("{}", serde_json::to_string_pretty(&report)?);
                return Ok(());
            }
            let retention = crate::state::Retention {
                max_age: std::time::Duration::MAX,
            };
            anyhow::ensure!(
                !(apply || include_human || reason.is_some()) || delete || drain,
                "--apply, --include-human and --reason require --delete or --drain"
            );
            let planner = |store: &crate::state::StateStore| {
                anyhow::ensure!(store.get(&session).is_some(), "router session missing");
                session_input::planner_session(store, &session).map_err(anyhow::Error::msg)
            };
            let report = if list || delete || drain {
                let store = if apply {
                    anyhow::ensure!(
                        !crate::state::StateStore::state_absent(&path),
                        "router state does not exist"
                    );
                    crate::state::StateStore::load(&path, retention)
                } else {
                    crate::state::StateStore::open_readonly(&path, retention)?
                };
                let planner = planner(&store)?;
                if list {
                    if planner {
                        serde_json::to_value(
                            planner_input::list(&store, &session).map_err(anyhow::Error::msg)?,
                        )?
                    } else {
                        serde_json::to_value(
                            session_input::list(&store, &session).map_err(anyhow::Error::msg)?,
                        )?
                    }
                } else {
                    let cwd = cwd.expect("clap requires cwd");
                    let reason = reason.as_deref().unwrap_or("");
                    if planner {
                        serde_json::to_value(
                            planner_input::withdraw(
                                &store,
                                &session,
                                &cwd,
                                id.as_deref(),
                                include_human,
                                reason,
                                apply,
                            )
                            .map_err(anyhow::Error::msg)?,
                        )?
                    } else {
                        serde_json::to_value(
                            session_input::withdraw(
                                &store,
                                &session,
                                &cwd,
                                id.as_deref(),
                                include_human,
                                reason,
                                apply,
                            )
                            .map_err(anyhow::Error::msg)?,
                        )?
                    }
                }
            } else if status {
                let store = crate::state::StateStore::open_readonly(&path, retention)?;
                let id = id.as_deref().expect("clap requires id");
                if planner(&store)? {
                    serde_json::to_value(
                        planner_input::status(&store, &session, id).map_err(anyhow::Error::msg)?,
                    )?
                } else {
                    serde_json::to_value(
                        session_input::status(&store, &session, id).map_err(anyhow::Error::msg)?,
                    )?
                }
            } else {
                use std::io::Read;
                let file = message_file.expect("clap requires a message file");
                let reader: Box<dyn Read> = if file.as_os_str() == "-" {
                    Box::new(std::io::stdin())
                } else {
                    Box::new(std::fs::File::open(file)?)
                };
                let mut message = String::new();
                reader.take(65537).read_to_string(&mut message)?;
                anyhow::ensure!(
                    !crate::state::StateStore::state_absent(&path),
                    "router state does not exist"
                );
                let store = crate::state::StateStore::load(&path, retention);
                let cwd = cwd.expect("clap requires cwd");
                let id = id.as_deref().expect("clap requires id");
                if planner(&store)? {
                    serde_json::to_value(
                        planner_input::send_from(
                            &store,
                            &session,
                            &cwd,
                            id,
                            &message,
                            sender.as_deref(),
                            interrupt,
                        )
                        .map_err(anyhow::Error::msg)?,
                    )?
                } else {
                    serde_json::to_value(
                        session_input::send_from(
                            &store,
                            &session,
                            &cwd,
                            id,
                            &message,
                            sender.as_deref(),
                            interrupt,
                        )
                        .map_err(anyhow::Error::msg)?,
                    )?
                }
            };
            println!("{}", serde_json::to_string_pretty(&report)?);
            Ok(())
        }
        RouterSubcommand::AdoptRun {
            state,
            from,
            into,
            split_works,
        } => {
            let never_prune = crate::state::Retention {
                max_age: std::time::Duration::MAX,
            };
            let path = resolve_state_path(state);
            let store = crate::state::StateStore::load(&path, never_prune);
            let report = if split_works {
                crate::planner_adopt::readopt_split_works(&store, &from, &into)
            } else {
                crate::planner_adopt::adopt(&store, &from, &into)
            }
            .map_err(anyhow::Error::msg)?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            eprintln!("kory · {}", report.summary());
            Ok(())
        }
        RouterSubcommand::StateStats { state } => {
            let path = resolve_state_path(state);
            let stats = crate::maintenance::stats(&path)?;
            println!("{}", serde_json::to_string_pretty(&stats)?);
            Ok(())
        }
        RouterSubcommand::StateCompact { state } => {
            let path = resolve_state_path(state);
            let (before, after) = crate::maintenance::compact(&path)?;
            println!(
                "compacted {}: {before} -> {after} bytes (file + WAL); auto_vacuum is incremental",
                path.display()
            );
            Ok(())
        }
        RouterSubcommand::DelegationReport { config, limit } => {
            let (_, cfg) = load_selected_config(config.as_deref())?;
            let state = crate::state::StateStore::load(&cfg.state_file, cfg.retention());
            let report = state.delegation_report(limit);

            println!(
                "ordinary delegation adoption report ({} prompted sessions)\n",
                report.prompted_sessions
            );
            for session in &report.sessions {
                println!(
                    "{}  {}/{}  injections {} | delegates {} | native bypasses {}",
                    &session.router_session_id[..session.router_session_id.len().min(20)],
                    session.agent,
                    session.model,
                    session.directive_injections,
                    session.delegates,
                    session.native_bypass_calls,
                );
            }
            println!("\n── summary ──");
            println!("  prompted sessions      : {}", report.prompted_sessions);
            println!("  directive injections   : {}", report.directive_injections);
            let adoption_percent = report
                .sessions_that_delegated
                .saturating_mul(100)
                .checked_div(report.prompted_sessions)
                .unwrap_or(0);
            println!(
                "  sessions that delegated: {} ({}%)",
                report.sessions_that_delegated, adoption_percent
            );
            println!("  native bypass calls    : {}", report.native_bypass_calls);
            println!(
                "  cost: parents ${:.2} + delegates ${:.2} = ${:.2}",
                report.parent_cost_usd,
                report.delegate_cost_usd,
                report.parent_cost_usd + report.delegate_cost_usd
            );
            Ok(())
        }
        RouterSubcommand::StateQuery { config, query } => {
            let (_, cfg) = load_selected_config(config.as_deref())?;
            let StateQueryCommand::V1 { query } = query;
            if matches!(query, StateQueryV1::Health)
                && crate::state::StateStore::state_absent(&cfg.state_file)
            {
                println!(
                    "{}",
                    serde_json::to_string(&serde_json::json!({
                        "version": crate::state::STATE_QUERY_VERSION,
                        "command": "health",
                        "data": {"stateExists": false},
                    }))?
                );
                return Ok(());
            }
            let store = crate::state::StateStore::open_readonly(&cfg.state_file, cfg.retention())?;
            let (command, data) = match query {
                StateQueryV1::PlannerCensus { session, offset } => {
                    let (revision, document) = store
                        .planner_run(&session)
                        .map_err(anyhow::Error::msg)?
                        .ok_or_else(|| anyhow::anyhow!("planner run is absent"))?;
                    let mut page =
                        crate::planner_workflow::persisted_work_census(revision, document, offset)
                            .map_err(anyhow::Error::msg)?;
                    page["session_id"] = serde_json::json!(session);
                    ("planner_census", page)
                }
                StateQueryV1::ParentOperations {
                    session,
                    min_revision,
                } => (
                    "parent_operations",
                    store
                        .parent_operations(&session, min_revision)
                        .map_err(anyhow::Error::msg)?,
                ),
                StateQueryV1::PlannerWorks {
                    session,
                    min_revision,
                    work,
                } => {
                    let (revision, document) = store
                        .planner_run(&session)
                        .map_err(anyhow::Error::msg)?
                        .ok_or_else(|| anyhow::anyhow!("planner run is absent"))?;
                    if revision < min_revision {
                        return Err(anyhow::anyhow!("planner state predates the host request"));
                    }
                    let mut selected = serde_json::Map::new();
                    for id in work {
                        let value = document
                            .get("works")
                            .and_then(|works| works.get(&id))
                            .ok_or_else(|| anyhow::anyhow!("selected planner work is absent"))?;
                        selected.insert(id, value.clone());
                    }
                    (
                        "planner_works",
                        serde_json::json!({
                            "session_id": session, "run_revision": revision, "selected_works": selected,
                            "run_status": document.get("status"),
                            "owner": document.get("owner"),
                            "superseded_by": document.get("superseded_by"),
                        }),
                    )
                }
                StateQueryV1::Session {
                    session,
                    downstream,
                    agent,
                } => {
                    let session = match downstream {
                        Some(downstream) => store.find_by_downstream(agent.as_deref(), &downstream),
                        None => session,
                    };
                    (
                        "session",
                        serde_json::json!({"session": session.and_then(|id| store.session_metadata(&id))}),
                    )
                }
                StateQueryV1::Title { session } => (
                    "title",
                    serde_json::json!({"session_id": session, "title": store.session_metadata(&session).and_then(|record| record.session.title)}),
                ),
                StateQueryV1::Delegates {
                    session,
                    log_limit,
                    whole_log,
                    live_only,
                } => (
                    "delegates",
                    serde_json::json!({"children": store.delegate_children(
                        &session,
                        &crate::state::DelegateLogs {
                            recent: log_limit,
                            whole: whole_log,
                            live_only,
                        },
                    )?}),
                ),
                StateQueryV1::Logs {
                    session,
                    limit,
                    kind,
                } => (
                    "logs",
                    serde_json::json!({"session_id": session, "kind": kind, "entries": store.selected_logs(&session, limit, kind.as_deref())?}),
                ),
                StateQueryV1::Analytics {
                    from_sec,
                    to_end_sec,
                } => (
                    "analytics",
                    serde_json::to_value(store.analytics(crate::state::AnalyticsRange {
                        from_sec,
                        to_end_sec,
                    })?)?,
                ),
                StateQueryV1::Health => ("health", serde_json::to_value(store.health()?)?),
                StateQueryV1::DelegationReport { limit } => (
                    "delegation_report",
                    serde_json::to_value(store.delegation_report(limit))?,
                ),
                StateQueryV1::Transcript { session, limit } => (
                    "transcript",
                    serde_json::json!({"session_id": session, "entries": store.transcript(&session, limit)?}),
                ),
            };
            println!(
                "{}",
                serde_json::to_string(&serde_json::json!({
                    "version": crate::state::STATE_QUERY_VERSION,
                    "command": command,
                    "data": data,
                }))?
            );
            Ok(())
        }
        RouterSubcommand::StateBench {
            state,
            processes,
            seconds,
            checkouts,
            rate,
        } => {
            let report = crate::state_bench::run(
                &crate::config::expand_tilde(&state),
                processes,
                seconds,
                checkouts,
                rate,
            )?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            Ok(())
        }
        RouterSubcommand::StateBenchWorker {
            state,
            cwd,
            seconds,
            rate,
            seed,
        } => {
            let report = crate::state_bench::worker(&state, &cwd, seconds, rate, seed)?;
            println!("{}", serde_json::to_string(&report)?);
            Ok(())
        }
    }
}

fn export_router_env(config: &Path) {
    crate::transport::set_router_env(crate::transport::build_router_env(Some(config)));
}

fn admin_output(
    result: Result<serde_json::Value, crate::config_admin::AdminError>,
) -> anyhow::Result<()> {
    match result {
        Ok(value) => {
            println!("{value}");
            Ok(())
        }
        Err(crate::config_admin::AdminError::Conflict(message)) => {
            eprintln!("{message}");
            std::process::exit(3);
        }
        Err(err) => Err(anyhow::anyhow!("{err}")),
    }
}

fn mcp_credential_command(
    config: Option<&Path>,
) -> anyhow::Result<Option<crate::config::McpCredentialCommand>> {
    let Some(path) = config else {
        return Ok(None);
    };
    let cfg = crate::config::Config::from_file(path)
        .map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
    Ok(cfg.mcp_credential_command)
}
