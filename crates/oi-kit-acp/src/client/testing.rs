use crate::client::AcpAgent;
use agent_client_protocol::schema::v1::{
    AgentCapabilities, CloseSessionRequest, CloseSessionResponse, InitializeRequest,
    InitializeResponse, LoadSessionRequest, LoadSessionResponse, NewSessionRequest,
    NewSessionResponse, PromptRequest, PromptResponse, RequestPermissionRequest, SessionConfigKind,
    SessionConfigOption, SessionModeState, SessionNotification, SessionUpdate,
    SetSessionConfigOptionRequest, SetSessionConfigOptionResponse, SetSessionModeRequest,
    SetSessionModeResponse, StopReason, Usage,
};
use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::{
    on_receive_dispatch, on_receive_request, Agent, ByteStreams, Client, ConnectionTo, Dispatch,
    Error, Handled, Responder,
};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::AsyncReadExt as _;
use tokio::sync::{oneshot, watch, Notify};
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

pub const SESSION_ID: &str = "mock-session";

/// `observer` sees every notification of the active session before the client handles it.
pub async fn connect_observed(
    outgoing: impl futures::AsyncWrite + Send + 'static,
    incoming: impl futures::AsyncRead + Send + 'static,
    observer: impl Fn(&SessionNotification) + Send + Sync + 'static,
) -> anyhow::Result<AcpAgent> {
    AcpAgent::connect_observed(outgoing, incoming, Some(Box::new(observer))).await
}

type Log = Vec<(String, serde_json::Value)>;

pub enum Step {
    Update(SessionUpdate),
    UpdateFor(&'static str, SessionUpdate),
    /// The answer is logged under `session/request_permission`.
    Permission(RequestPermissionRequest),
    /// All of them are sent before the first answer is waited for.
    Permissions(Vec<RequestPermissionRequest>),
    /// Opens when the sender fires or is dropped.
    Gate(oneshot::Receiver<()>),
    End(StopReason, Option<Usage>),
    Fail(Error),
}

/// A scripted ACP agent. `session/new` and `session/load` both answer with `modes` and
/// `config_options`, after sending `opening_updates`. `session/set_config_option` changes
/// the current value until the next `session/load` and answers with the whole list.
#[derive(Default)]
pub struct MockAgent {
    pub capabilities: AgentCapabilities,
    pub modes: Option<SessionModeState>,
    pub config_options: Vec<SessionConfigOption>,
    pub opening_updates: Vec<SessionUpdate>,
    pub load_session_error: Option<Error>,
    pub set_mode_errors: HashMap<String, Error>,
    pub set_config_option_error: Option<Error>,
    /// A request with this method is never answered.
    pub ignores: Option<&'static str>,
    /// The agent dies when it receives this method, which breaks the client's connection.
    pub crashes_on: Option<&'static str>,
    /// One script per prompt, in order. A script that runs out without `End` or `Fail`
    /// ends the turn with `end_turn`; the steps after one of them run with the turn over.
    /// A prompt without a script fails.
    pub prompts: Vec<Vec<Step>>,
}

pub struct MockHandle {
    log: watch::Receiver<Log>,
}

impl MockHandle {
    pub fn received(&self, method: &str) -> Vec<serde_json::Value> {
        self.log
            .borrow()
            .iter()
            .filter(|(logged, _)| logged == method)
            .map(|(_, params)| params.clone())
            .collect()
    }

    /// Every method the agent received, in order.
    pub fn methods(&self) -> Vec<String> {
        let log = self.log.borrow();
        log.iter().map(|(method, _)| method.clone()).collect()
    }

    pub async fn wait_for(&self, method: &str, count: usize) {
        let mut log = self.log.clone();
        let arrived =
            log.wait_for(|log| log.iter().filter(|(logged, _)| logged == method).count() >= count);
        tokio::time::timeout(Duration::from_secs(10), arrived)
            .await
            .unwrap_or_else(|_| panic!("the mock agent did not receive {count} {method}"))
            .expect("the mock agent is gone");
    }
}

impl MockAgent {
    pub fn start(
        self,
    ) -> (
        MockHandle,
        impl futures::AsyncWrite + Send + 'static,
        impl futures::AsyncRead + Send + 'static,
    ) {
        let (client_read, agent_write) = tokio::io::duplex(64 * 1024);
        let (agent_read, client_write) = tokio::io::duplex(64 * 1024);
        let (log, log_rx) = watch::channel(Log::new());

        // Its own thread, so the agent keeps answering while a test blocks, as it does
        // when it drops a client that joins its connection thread.
        std::thread::spawn(move || {
            let crash = Arc::new(Notify::new());
            tokio::runtime::Builder::new_current_thread()
                .build()
                .expect("failed to build the mock agent runtime")
                .block_on(async {
                    tokio::select! {
                        _ = self.serve(
                            log,
                            crash.clone(),
                            ByteStreams::new(agent_write.compat_write(), agent_read.compat()),
                        ) => {}
                        _ = crash.notified() => {}
                    }
                });
        });

        (
            MockHandle { log: log_rx },
            client_write.compat_write(),
            // Read once the agent is gone. It is not a message, so the client's connection
            // breaks where a plain end of input would close it.
            client_read.chain(&b"\xff\n"[..]).compat(),
        )
    }

    async fn serve(
        self,
        log: watch::Sender<Log>,
        crash: Arc<Notify>,
        transport: impl agent_client_protocol::ConnectTo<Agent> + 'static,
    ) -> Result<(), Error> {
        let MockAgent {
            capabilities,
            modes,
            config_options,
            opening_updates,
            load_session_error,
            set_mode_errors,
            set_config_option_error,
            ignores,
            crashes_on,
            prompts,
        } = self;
        let current_options = Arc::new(Mutex::new(config_options.clone()));
        let mut prompts = VecDeque::from(prompts);

        Agent
            .builder()
            .name("mock-agent")
            .on_receive_dispatch(
                {
                    let log = log.clone();
                    async move |message: Dispatch, _cx| {
                        if let Dispatch::Request(received, _) | Dispatch::Notification(received) =
                            &message
                        {
                            log.send_modify(|log| {
                                log.push((received.method.clone(), received.params.clone()))
                            });
                            let method = Some(received.method.as_str());
                            if method == crashes_on {
                                crash.notify_one();
                            }
                            if method == crashes_on || method == ignores {
                                return Ok(Handled::Yes);
                            }
                        }
                        Ok(Handled::No {
                            message,
                            retry: false,
                        })
                    }
                },
                on_receive_dispatch!(),
            )
            .on_receive_request(
                async move |_: InitializeRequest, responder, _cx| {
                    responder.respond(
                        InitializeResponse::new(ProtocolVersion::V1)
                            .agent_capabilities(capabilities.clone()),
                    )
                },
                on_receive_request!(),
            )
            .on_receive_request(
                {
                    let modes = modes.clone();
                    let config_options = config_options.clone();
                    let opening_updates = opening_updates.clone();
                    async move |_: NewSessionRequest, responder, cx: ConnectionTo<Client>| {
                        for update in opening_updates.clone() {
                            cx.send_notification(SessionNotification::new(SESSION_ID, update))?;
                        }
                        responder.respond(
                            NewSessionResponse::new(SESSION_ID)
                                .modes(modes.clone())
                                .config_options(config_options.clone()),
                        )
                    }
                },
                on_receive_request!(),
            )
            .on_receive_request(
                {
                    let current_options = current_options.clone();
                    async move |request: LoadSessionRequest, responder, cx: ConnectionTo<Client>| {
                        for update in opening_updates.clone() {
                            cx.send_notification(SessionNotification::new(
                                request.session_id.clone(),
                                update,
                            ))?;
                        }
                        if let Some(error) = load_session_error.clone() {
                            return responder.respond_with_error(error);
                        }
                        *current_options.lock().unwrap() = config_options.clone();
                        responder.respond(
                            LoadSessionResponse::new()
                                .modes(modes.clone())
                                .config_options(config_options.clone()),
                        )
                    }
                },
                on_receive_request!(),
            )
            .on_receive_request(
                async |_: CloseSessionRequest, responder, _cx| {
                    responder.respond(CloseSessionResponse::new())
                },
                on_receive_request!(),
            )
            .on_receive_request(
                async move |request: SetSessionModeRequest, responder, _cx| {
                    if let Some(error) = set_mode_errors.get(request.mode_id.0.as_ref()) {
                        return responder.respond_with_error(error.clone());
                    }
                    responder.respond(SetSessionModeResponse::new())
                },
                on_receive_request!(),
            )
            .on_receive_request(
                async move |request: SetSessionConfigOptionRequest, responder, _cx| {
                    if let Some(error) = set_config_option_error.clone() {
                        return responder.respond_with_error(error);
                    }
                    let mut current_options = current_options.lock().unwrap();
                    let option = current_options
                        .iter_mut()
                        .find(|option| option.id == request.config_id);
                    if let (Some(SessionConfigKind::Select(select)), Some(value)) = (
                        option.map(|option| &mut option.kind),
                        request.value.as_value_id(),
                    ) {
                        select.current_value = value.clone();
                    }
                    responder.respond(SetSessionConfigOptionResponse::new(current_options.clone()))
                },
                on_receive_request!(),
            )
            .on_receive_request(
                async move |request: PromptRequest, responder, cx: ConnectionTo<Client>| {
                    let Some(script) = prompts.pop_front() else {
                        return responder.respond_with_error(
                            Error::internal_error().data("the mock agent has no script left"),
                        );
                    };
                    cx.spawn(run_script(
                        script,
                        request,
                        responder,
                        cx.clone(),
                        log.clone(),
                    ))
                },
                on_receive_request!(),
            )
            .connect_to(transport)
            .await
    }
}

async fn run_script(
    script: Vec<Step>,
    request: PromptRequest,
    responder: Responder<PromptResponse>,
    cx: ConnectionTo<Client>,
    log: watch::Sender<Log>,
) -> Result<(), Error> {
    let mut responder = Some(responder);
    let mut turn = || responder.take().expect("the script ended its turn twice");
    for step in script {
        match step {
            Step::Update(update) => {
                cx.send_notification(SessionNotification::new(request.session_id.clone(), update))?
            }
            Step::UpdateFor(session_id, update) => {
                cx.send_notification(SessionNotification::new(session_id, update))?
            }
            Step::Permission(permission) => ask(&cx, &log, vec![permission]).await?,
            Step::Permissions(permissions) => ask(&cx, &log, permissions).await?,
            Step::Gate(gate) => {
                let _ = gate.await;
            }
            Step::End(stop_reason, usage) => {
                turn().respond(PromptResponse::new(stop_reason).usage(usage))?
            }
            Step::Fail(error) => turn().respond_with_error(error)?,
        }
    }
    match responder {
        Some(responder) => responder.respond(PromptResponse::new(StopReason::EndTurn)),
        None => Ok(()),
    }
}

async fn ask(
    cx: &ConnectionTo<Client>,
    log: &watch::Sender<Log>,
    permissions: Vec<RequestPermissionRequest>,
) -> Result<(), Error> {
    let sent: Vec<_> = permissions
        .into_iter()
        .map(|permission| cx.send_request(permission))
        .collect();
    for request in sent {
        let answer = request.block_task().await?;
        log.send_modify(|log| {
            log.push((
                "session/request_permission".to_string(),
                serde_json::to_value(answer).expect("a permission answer is JSON"),
            ))
        });
    }
    Ok(())
}
