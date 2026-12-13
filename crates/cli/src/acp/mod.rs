//! ACP v1 agent mode (roadmap §20 P1): `hf acp` speaks JSON-RPC 2.0 over
//! stdio so any ACP client — Zed, T3 Code, Orca, JetBrains, a GUI shell —
//! can drive hf. hf stays the "driven agent" (§22): the client owns the
//! interface, hf owns the loop, the tools, and the sessions.
//!
//! Threading: hf's turn future is non-`Send` (the runtime carries a `Cell`),
//! while every SDK handler must be `Send`. The two worlds meet over channels:
//! handlers talk to a dedicated hf thread (its own current-thread runtime,
//! owning all session runtimes) and a connection-side forwarder task turns hf
//! events into outbound `session/update` notifications and
//! `session/request_permission` requests. `stdout` carries JSON-RPC only —
//! logs go to stderr (the hard constraint of §20).

pub(crate) mod map;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use agent_client_protocol::v1::schema::{
    self as v1, AgentCapabilities, AvailableCommand, AvailableCommandInput,
    AvailableCommandsUpdate, CancelNotification, ContentBlock as AcpContentBlock,
    CurrentModeUpdate, InitializeRequest, InitializeResponse, LoadSessionRequest,
    LoadSessionResponse, McpCapabilities, McpServer, NewSessionRequest, NewSessionResponse,
    PermissionOption, PermissionOptionKind, PromptCapabilities, PromptRequest, PromptResponse,
    RequestPermissionOutcome, RequestPermissionRequest, SessionConfigOption,
    SessionConfigOptionCategory, SessionConfigSelectOption, SessionId, SessionMode,
    SessionModeState, SessionNotification, SessionUpdate, SetSessionConfigOptionRequest,
    SetSessionConfigOptionResponse, SetSessionModeRequest, SetSessionModeResponse, StopReason,
    TextContent, ToolCall, ToolCallStatus, ToolCallUpdate, ToolCallUpdateFields, ToolKind,
    UnstructuredCommandInput,
};
use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::{Agent, Client, ConnectTo, Lines, Responder, V1};
use provider::ProviderCatalog;
use runtime::{PermissionPromptDecision, PermissionPrompter, PermissionRequest};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::config::McpServerConfig;
use crate::storage::{self, SessionShared};
use crate::ProviderSelection;

/// hf's permission modes, as ACP session modes: the client sees them at
/// session setup and can switch with `session/set_mode`.
const ACP_MODES: [&str; 3] = ["read-only", "workspace-write", "full"];
/// The mode a new ACP session starts in.
const ACP_DEFAULT_MODE: &str = "workspace-write";

/// One hf side of an ACP session: everything non-`Send` lives on the hf
/// thread, keyed by the session id the client sees.
struct AcpSession {
    runtime: crate::AgentRuntime,
    /// The transport selection this session was built with: `/effort` reads it
    /// for the env-mode "no knob" case and `/clear` rebuilds the runtime from
    /// it (§43 批次 A).
    selection: ProviderSelection,
    state: SessionShared,
    cancel: CancellationToken,
}

/// Commands the connection side may send to the hf thread.
enum HfCommand {
    /// Create a session rooted at `cwd`; reply carries the hf session id and
    /// the session's config options (§43 批次 B).
    NewSession {
        cwd: PathBuf,
        /// §43 批次 C (G-ACP5): client-provided MCP servers ride the
        /// request; already converted to hf's config shape.
        mcp_servers: Vec<(String, McpServerConfig)>,
        reply: oneshot::Sender<Result<(String, Vec<SessionConfigOption>), String>>,
    },
    /// Resume the persisted session `id`; reply carries the id and config
    /// options.
    LoadSession {
        id: String,
        cwd: PathBuf,
        /// Same as [`HfCommand::NewSession::mcp_servers`].
        mcp_servers: Vec<(String, McpServerConfig)>,
        reply: oneshot::Sender<Result<(String, Vec<SessionConfigOption>), String>>,
    },
    /// Run one turn; the stream flows through the shared outbound channel.
    /// `blocks` is the full prompt mapped onto hf turn blocks (text, images,
    /// resource context); `text` is the joined text for turn-context matching.
    Prompt {
        session_id: String,
        blocks: Vec<runtime::ContentBlock>,
        text: String,
        reply: oneshot::Sender<Result<StopReason, String>>,
    },
    /// Cancel the session's in-flight turn.
    Cancel { session_id: String },
    /// Switch the session's hf permission mode (an ACP `session/set_mode`).
    SetMode {
        session_id: String,
        mode: String,
        reply: oneshot::Sender<Result<(), String>>,
    },
    /// Apply a session config option (§43 批次 B, an ACP
    /// `session/set_config_option`); the reply carries the refreshed option
    /// set for the response.
    SetConfigOption {
        session_id: String,
        config_id: String,
        value: String,
        reply: oneshot::Sender<Result<Vec<SessionConfigOption>, String>>,
    },
}

/// What the hf thread pushes toward the client.
enum Outbound {
    /// One `session/update` notification. Boxed: the update enum is far
    /// larger than the permission ask, and every send moves this value.
    Update {
        session: SessionId,
        update: Box<SessionUpdate>,
    },
    /// A gated tool asks the client to decide (§20: permission is adjudicated
    /// by the client in ACP mode — never defaulted to full).
    PermissionAsk {
        session: SessionId,
        tool_call_id: String,
        category: ToolKind,
        raw_input: String,
        reason: Option<String>,
        reply: oneshot::Sender<PermissionPromptDecision>,
    },
}

/// Entry point of `hf acp`: serves one stdio connection until the client
/// closes it. `stdout` stays JSON-RPC-pure; logs go to stderr.
///
/// # Errors
/// Fails when the transport or the provider selection cannot be built; per
/// request failures are answered on the wire, not here.
pub(crate) async fn run_acp() -> Result<bool, Box<dyn std::error::Error>> {
    let selection = crate::resolve_selection(None, None)?;
    run_acp_over(GracefulStdio, selection).await
}

/// Stdio transport with an EOF grace window (§20 hardening, 2026-12-01).
///
/// A pipelining client — a script, a test harness — sends its requests and
/// closes stdin immediately. A bare-EOF transport ends the incoming stream
/// the moment the pipe drains, and the SDK fails pending request handlers
/// before their responses reach stdout: the client dies having never seen
/// its answers (observed as a 0-byte stdout race in smoke tests). Holding
/// the incoming stream open for a short window after EOF lets in-flight
/// request handlers finish writing. Interactive clients never hit the
/// window: they wait for responses before closing.
#[derive(Debug, Default)]
pub(crate) struct GracefulStdio;

impl<R: agent_client_protocol::Role> ConnectTo<R> for GracefulStdio {
    async fn connect_to(
        self,
        client: impl ConnectTo<R::Counterpart>,
    ) -> Result<(), agent_client_protocol::Error> {
        const EOF_GRACE: std::time::Duration = std::time::Duration::from_millis(750);

        // Stdin lines from a blocking thread (std read on a dedicated worker;
        // the process is short-lived so the thread needs no join).
        let (line_tx, line_rx) = tokio::sync::mpsc::unbounded_channel();
        let _ = std::thread::Builder::new()
            .name("hf-acp-stdin".to_string())
            .spawn(move || {
                use std::io::BufRead as _;
                let stdin = std::io::stdin();
                for line in std::io::BufReader::new(stdin).lines() {
                    if line_tx.send(line).is_err() {
                        break;
                    }
                }
            });
        let incoming = futures::stream::unfold((line_rx,), move |(mut line_rx,)| async move {
            match line_rx.recv().await {
                Some(line) => Some((line, (line_rx,))),
                None => {
                    // EOF: hold the stream open for the grace window, then
                    // end it. The window yields no items — it only delays the
                    // transport-closed signal.
                    tokio::time::sleep(EOF_GRACE).await;
                    None
                }
            }
        });

        // Stdout: one JSON-RPC line per write, flushed eagerly. Writes are
        // small and infrequent; a blocking write on the connection task is
        // what the SDK's own stdio path does behind a helper.
        let outgoing = futures::sink::unfold(
            std::io::stdout(),
            |mut out: std::io::Stdout, line: String| async move {
                use std::io::Write as _;
                writeln!(out, "{line}").map_err(std::io::Error::other)?;
                out.flush().map_err(std::io::Error::other)?;
                Ok::<_, std::io::Error>(out)
            },
        );

        ConnectTo::<R>::connect_to(Lines::new(outgoing, incoming), client).await
    }
}

/// Serve one ACP connection over any transport — `GracefulStdio` in
/// production, an in-memory [`Lines`] pair in tests.
async fn run_acp_over(
    transport: impl ConnectTo<Agent> + 'static,
    selection: ProviderSelection,
) -> Result<bool, Box<dyn std::error::Error>> {
    let (hf_tx, hf_rx) = mpsc::unbounded_channel::<HfCommand>();
    let (out_tx, out_rx) = mpsc::unbounded_channel::<Outbound>();
    let load_out = out_tx.clone();
    let new_out = out_tx.clone();
    let set_config_tx = hf_tx.clone();
    // Whether the client advertised `plan` support at initialize: the
    // protocol forbids plan updates without that advertisement, and hf's
    // turn loop consults the flag before pushing the task ledger (§20).
    let client_plan = Arc::new(AtomicBool::new(false));
    let plan_for_hf = Arc::clone(&client_plan);

    // The hf thread: one current-thread runtime owning every session's
    // non-Send runtime. It lives until the channels close.
    let hf_handle = std::thread::Builder::new()
        .name("hf-acp-agent".to_string())
        .spawn(move || run_hf_side(hf_rx, out_tx, selection, plan_for_hf))?;

    let new_tx = hf_tx.clone();
    let load_tx = hf_tx.clone();
    let prompt_tx = hf_tx.clone();
    let cancel_tx = hf_tx.clone();
    let mode_tx = hf_tx.clone();
    // Set by the close callback below: the client ended the session, which
    // is a normal exit, not a failure.
    let client_closed = Arc::new(AtomicBool::new(false));

    let builder = Agent
        .v1()
        .name("heartflow")
        .on_receive_request(
            async move |request: InitializeRequest,
                        responder: Responder<InitializeResponse, V1>,
                        _connection: ConnectionTo<Client>| {
                client_plan.store(
                    request.client_capabilities.plan.is_some(),
                    Ordering::Release,
                );
                responder.respond(
                    InitializeResponse::new(request.protocol_version)
                        .agent_info(v1::Implementation::new(
                            "heartflow",
                            env!("CARGO_PKG_VERSION"),
                        ))
                        .agent_capabilities(
                            // Images and embedded text resources ride the
                            // prompt: `map::prompt_blocks` maps both onto hf
                            // turn blocks (audio and binary blobs are skipped,
                            // so neither capability is advertised for them).
                            AgentCapabilities::new()
                                .load_session(true)
                                // §43 批次 C (G-ACP5): hf can reach http/sse
                                // MCP servers, so the client may hand them in
                                // session/new's `mcpServers`.
                                .mcp_capabilities(McpCapabilities::new().http(true).sse(true))
                                .prompt_capabilities(
                                    PromptCapabilities::new().image(true).embedded_context(true),
                                ),
                        ),
                )
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: NewSessionRequest,
                        responder: Responder<NewSessionResponse, V1>,
                        _connection: ConnectionTo<Client>| {
                let (reply, reply_rx) = oneshot::channel();
                let _ = new_tx.send(HfCommand::NewSession {
                    cwd: request.cwd,
                    mcp_servers: mcp_servers_from_request(&request.mcp_servers),
                    reply,
                });
                match reply_rx.await {
                    Ok(Ok((id, options))) => {
                        responder.respond(
                            NewSessionResponse::new(SessionId::new(id.clone()))
                                .modes(mode_state(ACP_DEFAULT_MODE))
                                .config_options(options),
                        )?;
                        // §43 批次 A: announce the slash commands this host
                        // executes, so the client's command menu lists them.
                        let _ = new_out.send(Outbound::Update {
                            session: SessionId::new(id),
                            update: Box::new(SessionUpdate::AvailableCommandsUpdate(
                                available_commands_update(),
                            )),
                        });
                        Ok(())
                    }
                    Ok(Err(message)) => responder.respond_with_result(Err(
                        agent_client_protocol::Error::internal_error().data(message),
                    )),
                    Err(_) => responder
                        .respond_with_result(Err(agent_client_protocol::Error::internal_error()
                            .data("hf agent side stopped"))),
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: LoadSessionRequest,
                        responder: Responder<LoadSessionResponse, V1>,
                        _connection: ConnectionTo<Client>| {
                let id = request.session_id.to_string();
                let (reply, reply_rx) = oneshot::channel();
                let _ = load_tx.send(HfCommand::LoadSession {
                    id: id.clone(),
                    cwd: request.cwd,
                    mcp_servers: mcp_servers_from_request(&request.mcp_servers),
                    reply,
                });
                match reply_rx.await {
                    Ok(Ok((_id, options))) => {
                        responder.respond(
                            LoadSessionResponse::new()
                                .modes(mode_state(ACP_DEFAULT_MODE))
                                .config_options(options),
                        )?;
                        // Transcript replay (§20): user and assistant text so
                        // the client's history view fills before the next
                        // prompt.
                        for update in replay_updates(&request.session_id.to_string()) {
                            let _ = load_out.send(Outbound::Update {
                                session: request.session_id.clone(),
                                update: Box::new(update),
                            });
                        }
                        Ok(())
                    }
                    Ok(Err(message)) => responder.respond_with_result(Err(
                        agent_client_protocol::Error::internal_error().data(message),
                    )),
                    Err(_) => responder
                        .respond_with_result(Err(agent_client_protocol::Error::internal_error()
                            .data("hf agent side stopped"))),
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: PromptRequest,
                        responder: Responder<PromptResponse, V1>,
                        _connection: ConnectionTo<Client>| {
                let session_id = request.session_id.clone();
                let (reply, reply_rx) = oneshot::channel();
                let _ = prompt_tx.send(HfCommand::Prompt {
                    session_id: session_id.to_string(),
                    blocks: map::prompt_blocks(&request.prompt),
                    text: map::prompt_text(&request.prompt),
                    reply,
                });
                // The turn must not block the dispatch loop — `session/cancel`
                // arrives as a notification while the prompt is in flight — so
                // the response is sent from a spawned task once the hf thread
                // reports the outcome.
                tokio::spawn(async move {
                    match reply_rx.await {
                        Ok(Ok(stop_reason)) => {
                            let _ = responder.respond(PromptResponse::new(stop_reason));
                        }
                        Ok(Err(message)) => {
                            let _ = responder.respond_with_result(Err(
                                agent_client_protocol::Error::internal_error().data(message),
                            ));
                        }
                        Err(_) => {
                            let _ = responder.respond_with_result(Err(
                                agent_client_protocol::Error::internal_error()
                                    .data("hf agent side stopped"),
                            ));
                        }
                    }
                });
                Ok(())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: SetSessionModeRequest,
                        responder: Responder<SetSessionModeResponse, V1>,
                        _connection: ConnectionTo<Client>| {
                let (reply, reply_rx) = oneshot::channel();
                let _ = mode_tx.send(HfCommand::SetMode {
                    session_id: request.session_id.to_string(),
                    mode: request.mode_id.0.to_string(),
                    reply,
                });
                match reply_rx.await {
                    Ok(Ok(())) => responder.respond(SetSessionModeResponse::new()),
                    Ok(Err(message)) => responder.respond_with_result(Err(
                        agent_client_protocol::Error::internal_error().data(message),
                    )),
                    Err(_) => responder
                        .respond_with_result(Err(agent_client_protocol::Error::internal_error()
                            .data("hf agent side stopped"))),
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: SetSessionConfigOptionRequest,
                        responder: Responder<SetSessionConfigOptionResponse, V1>,
                        _connection: ConnectionTo<Client>| {
                // §43 批次 B: client-native model / effort / web selectors.
                // Select values are plain ids on the wire; anything else
                // (boolean payloads) is not advertised and refused.
                let Some(value) = request.value.as_value_id() else {
                    let _ = responder
                        .respond_with_result(Err(agent_client_protocol::Error::invalid_request()
                            .data("unsupported config value type; this option takes a select id")));
                    return Ok(());
                };
                let (reply, reply_rx) = oneshot::channel();
                let _ = set_config_tx.send(HfCommand::SetConfigOption {
                    session_id: request.session_id.to_string(),
                    config_id: request.config_id.0.to_string(),
                    value: value.0.to_string(),
                    reply,
                });
                match reply_rx.await {
                    Ok(Ok(options)) => {
                        responder.respond(SetSessionConfigOptionResponse::new(options))
                    }
                    Ok(Err(message)) => responder.respond_with_result(Err(
                        agent_client_protocol::Error::internal_error().data(message),
                    )),
                    Err(_) => responder
                        .respond_with_result(Err(agent_client_protocol::Error::internal_error()
                            .data("hf agent side stopped"))),
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_notification(
            async move |cancel: CancelNotification, _connection: ConnectionTo<Client>| {
                let _ = cancel_tx.send(HfCommand::Cancel {
                    session_id: cancel.session_id.to_string(),
                });
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        // ACP leaves the EOF policy to the agent (SDK docs: "applications
        // choose their cancellation policy"). Without a close callback the
        // connection keeps serving a stdin that will never speak again and
        // hf lingers forever as an orphan. A client closing stdin is the
        // normal end of an ACP session, so the error here is the shutdown
        // lever, not a failure: the outcome is joined and mapped below.
        .on_close({
            let client_closed = Arc::clone(&client_closed);
            async move |_connection: ConnectionTo<Client>| {
                client_closed.store(true, Ordering::SeqCst);
                Err(agent_client_protocol::Error::internal_error()
                    .data("the client closed the transport; hf is shutting down"))
            }
        })
        .with_spawned(move |connection: ConnectionTo<Client>| forward_outbound(connection, out_rx));

    // The original sender must not outlive the builder: it would keep the
    // hf thread's `recv` alive after the connection is gone, and the join
    // below would never finish.
    drop(hf_tx);

    let outcome = builder.connect_to(transport).await;
    // Join before reporting: the hf thread must finish any in-flight turn
    // and save its session even when the transport ended under it.
    let _ = hf_handle.join();
    if client_closed.load(Ordering::SeqCst) {
        return Ok(false);
    }
    outcome.map(|_| false).map_err(Into::into)
}

/// The options every `session/request_permission` carries: the two
/// once-choices plus the remember-choices. The client renders this list
/// verbatim — without `AllowAlways` in it there is simply no "fully allow"
/// affordance, which is exactly what users noticed when every gated tool
/// asked again.
fn permission_options() -> Vec<PermissionOption> {
    vec![
        PermissionOption::new("allow", "Allow once", PermissionOptionKind::AllowOnce),
        PermissionOption::new(
            "allow_always",
            "Allow always for this session",
            PermissionOptionKind::AllowAlways,
        ),
        PermissionOption::new("reject", "Reject once", PermissionOptionKind::RejectOnce),
        PermissionOption::new(
            "reject_always",
            "Reject always for this session",
            PermissionOptionKind::RejectAlways,
        ),
    ]
}

/// Stable memory key for a tool kind. The ACP `ToolKind` is `snake_case` on
/// the wire; a hand-written mapping keeps the keys immune to SDK
/// serialization changes — a renamed wire value must not silently forget
/// every remembered choice.
fn permission_kind_key(kind: ToolKind) -> &'static str {
    match kind {
        ToolKind::Read => "read",
        ToolKind::Edit => "edit",
        ToolKind::Delete => "delete",
        ToolKind::Move => "move",
        ToolKind::Search => "search",
        ToolKind::Execute => "execute",
        ToolKind::Fetch => "fetch",
        ToolKind::Think => "think",
        ToolKind::SwitchMode => "switch_mode",
        ToolKind::Other => "other",
        // The enum is non-exhaustive by design; unknown kinds join `other`.
        _ => "other",
    }
}

/// One session's remembered remember-choices, keyed by tool kind.
/// `Allow always` means this kind of tool stops asking for the rest of the
/// session; `reject always` denies it outright. Re-choosing the opposite
/// side clears the stale entry, though the prompt flow makes that
/// unreachable — a remembered reject never reaches the client again.
#[derive(Default)]
struct PermissionMemory {
    allowed: std::collections::HashSet<&'static str>,
    rejected: std::collections::HashSet<&'static str>,
}

impl PermissionMemory {
    /// `None` means the client should be asked — nothing was remembered.
    fn decide(&self, kind: &str) -> Option<PermissionPromptDecision> {
        if self.allowed.contains(kind) {
            Some(PermissionPromptDecision::Allow)
        } else if self.rejected.contains(kind) {
            Some(PermissionPromptDecision::Deny {
                reason: "this tool kind was rejected for the session".to_string(),
            })
        } else {
            None
        }
    }

    fn remember(&mut self, kind: &'static str, allow: bool) {
        let (own, other) = if allow {
            (&mut self.allowed, &mut self.rejected)
        } else {
            (&mut self.rejected, &mut self.allowed)
        };
        own.insert(kind);
        other.remove(kind);
    }
}

/// Forward hf-side events to the client: streaming updates go out as
/// notifications; a permission ask goes out as a request whose response is
/// routed back to the waiting turn.
async fn forward_outbound(
    connection: ConnectionTo<Client>,
    mut rx: mpsc::UnboundedReceiver<Outbound>,
) -> Result<(), agent_client_protocol::Error> {
    // Session-scoped remember-choices: live for this connection's lifetime
    // only — a restarted `hf acp` starts from a clean slate by design, and
    // sessions are per-connection so there is nothing to evict.
    let mut remembered: std::collections::HashMap<String, PermissionMemory> =
        std::collections::HashMap::new();
    while let Some(outbound) = rx.recv().await {
        match outbound {
            Outbound::Update { session, update } => {
                connection.send_notification(SessionNotification::new(session, *update))?;
            }
            Outbound::PermissionAsk {
                session,
                tool_call_id,
                category,
                raw_input,
                reason,
                reply,
            } => {
                let kind_key = permission_kind_key(category);
                let session_key = session.0.to_string();
                // A remembered verdict answers without disturbing the client —
                // this is what stops the same kind of tool asking every turn.
                if let Some(decision) = remembered
                    .get(&session_key)
                    .and_then(|memory| memory.decide(kind_key))
                {
                    let _ = reply.send(decision);
                    continue;
                }
                // The card's raw input shows the tool's actual arguments with
                // the gate reason prepended, so the client sees WHY it is
                // being asked, then WHAT would run. (The event title rides
                // the earlier ToolUse card.)
                let shown = match &reason {
                    Some(reason) => format!("{reason}\n{raw_input}"),
                    None => raw_input,
                };
                let fields = ToolCallUpdateFields::new()
                    .kind(category)
                    .status(ToolCallStatus::Pending)
                    .raw_input(serde_json::Value::String(shown));
                let response = connection
                    .send_request(RequestPermissionRequest::new(
                        session,
                        ToolCallUpdate::new(tool_call_id, fields),
                        permission_options(),
                    ))
                    .block_task()
                    .await;
                let decision = match response {
                    Ok(outcome) => match outcome.outcome {
                        RequestPermissionOutcome::Selected(selected) => {
                            match selected.option_id.0.as_ref() {
                                "allow" => PermissionPromptDecision::Allow,
                                "allow_always" => {
                                    remembered
                                        .entry(session_key)
                                        .or_default()
                                        .remember(kind_key, true);
                                    PermissionPromptDecision::Allow
                                }
                                "reject_always" => {
                                    remembered
                                        .entry(session_key)
                                        .or_default()
                                        .remember(kind_key, false);
                                    PermissionPromptDecision::Deny {
                                        reason: "rejected for the session by the ACP client"
                                            .to_string(),
                                    }
                                }
                                _ => PermissionPromptDecision::Deny {
                                    reason: "denied by the ACP client".to_string(),
                                },
                            }
                        }
                        RequestPermissionOutcome::Cancelled => PermissionPromptDecision::Deny {
                            reason: "the ACP client cancelled the request".to_string(),
                        },
                        // The outcome enum is non-exhaustive by design; an
                        // unknown verdict refuses the tool rather than
                        // guessing allow.
                        _ => PermissionPromptDecision::Deny {
                            reason: "unknown permission outcome".to_string(),
                        },
                    },
                    Err(error) => PermissionPromptDecision::Deny {
                        reason: format!("permission request failed: {error}"),
                    },
                };
                let _ = reply.send(decision);
            }
        }
    }
    Ok(())
}

/// The hf thread's event loop: owns every session's non-`Send` runtime and
/// drives turns on a [`tokio::task::LocalSet`] — a prompt runs as a spawned
/// local task (non-`Send` futures stay on this thread), so the loop keeps
/// serving commands while a turn is in flight. That is what makes
/// `session/cancel` actually work: cancelling mid-turn is the normal case,
/// not the exception.
///
/// hf serves **one turn at a time**: the process cwd is global state the
/// runtime's tools read per call, so two sessions turning concurrently would
/// run tools in each other's workspace. A second prompt — same session or
/// not — is refused with a clear error rather than queued, so the client
/// sees the conflict instead of a silent wait.
fn run_hf_side(
    mut rx: mpsc::UnboundedReceiver<HfCommand>,
    out: mpsc::UnboundedSender<Outbound>,
    selection: ProviderSelection,
    client_plan: Arc<AtomicBool>,
) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    let Ok(runtime) = runtime else {
        eprintln!("hf acp: failed to start the agent-side runtime");
        return;
    };
    // A failing block_on is not reachable from this loop: every command
    // result travels through its own reply channel.
    runtime.block_on(tokio::task::LocalSet::new().run_until(async move {
        let sessions: Arc<Mutex<HashMap<String, AcpSession>>> =
            Arc::new(Mutex::new(HashMap::new()));
        // The turn in flight, if any: the session itself is checked out of
        // the map for the duration (the task owns it, non-`Send`), so the
        // slot keeps the id and cancel token reachable for `session/cancel`
        // and the one-turn-at-a-time guards. The handle reaps finished turns.
        let mut in_flight: Option<(String, CancellationToken, tokio::task::JoinHandle<()>)> = None;
        while let Some(command) = rx.recv().await {
            // Reap a finished turn so its slot frees without a wakeup.
            if in_flight
                .as_ref()
                .is_some_and(|(_, _, handle)| handle.is_finished())
            {
                in_flight = None;
            }
            match command {
                HfCommand::NewSession {
                    cwd,
                    mcp_servers,
                    reply,
                } => {
                    if in_flight.is_some() {
                        let _ = reply.send(Err(turn_in_flight_message()));
                        continue;
                    }
                    // Entering the request cwd is process-global; no turn is
                    // running, so the window is unobserved.
                    let mut guard = lock_sessions(&sessions);
                    match new_session(&mut guard, selection.clone(), cwd, &mcp_servers) {
                        Ok(id) => {
                            let catalog = provider::load_catalog(&crate::storage::home_dir());
                            let options = guard
                                .get(&id)
                                .map(|session| session_config_options(session, &catalog))
                                .unwrap_or_default();
                            let _ = reply.send(Ok((id, options)));
                        }
                        Err(message) => {
                            let _ = reply.send(Err(message));
                        }
                    }
                }
                HfCommand::LoadSession {
                    id,
                    cwd,
                    mcp_servers,
                    reply,
                } => {
                    if in_flight.is_some() {
                        let _ = reply.send(Err(turn_in_flight_message()));
                        continue;
                    }
                    let mut guard = lock_sessions(&sessions);
                    match load_session(&mut guard, selection.clone(), &id, cwd, &mcp_servers) {
                        Ok(id) => {
                            let catalog = provider::load_catalog(&crate::storage::home_dir());
                            let options = guard
                                .get(&id)
                                .map(|session| session_config_options(session, &catalog))
                                .unwrap_or_default();
                            let _ = reply.send(Ok((id, options)));
                        }
                        Err(message) => {
                            let _ = reply.send(Err(message));
                        }
                    }
                }
                HfCommand::Cancel { session_id } => {
                    // Cancel must be servable while a turn runs — that is the
                    // whole point. The running session is checked out of the
                    // map, so its token lives in the in-flight slot.
                    if let Some((id, cancel, _)) = &in_flight {
                        if *id == session_id {
                            cancel.cancel();
                            continue;
                        }
                    }
                    if let Some(session) = lock_sessions(&sessions).get(&session_id) {
                        session.cancel.cancel();
                    }
                }
                HfCommand::SetMode {
                    session_id,
                    mode,
                    reply,
                } => {
                    if in_flight
                        .as_ref()
                        .is_some_and(|(id, _, _)| *id == session_id)
                    {
                        let _ = reply.send(Err(format!(
                            "cannot switch the mode of session {session_id} while a turn is running"
                        )));
                        continue;
                    }
                    let mut guard = lock_sessions(&sessions);
                    let switched = set_mode(&mut guard, &session_id, &mode);
                    if switched.is_ok() {
                        // §43 批次 C (G-ACP4): the client-side mode picker and
                        // any second panel only resync via this notification —
                        // the response alone doesn't carry the new mode.
                        let _ = out.send(Outbound::Update {
                            session: SessionId::new(session_id.clone()),
                            update: Box::new(SessionUpdate::CurrentModeUpdate(
                                CurrentModeUpdate::new(mode),
                            )),
                        });
                    }
                    let _ = reply.send(switched);
                }
                HfCommand::SetConfigOption {
                    session_id,
                    config_id,
                    value,
                    reply,
                } => {
                    // Session-level switches (§43 批次 B): never persisted —
                    // terminal /model stays the owner of provider.toml.
                    let session = lock_sessions(&sessions).remove(&session_id);
                    let Some(mut session) = session else {
                        let _ = reply.send(Err(format!("unknown session {session_id}")));
                        continue;
                    };
                    let catalog = provider::load_catalog(&crate::storage::home_dir());
                    let refreshed = match apply_config_option(&mut session, &config_id, &value) {
                        Ok(()) => session_config_options(&session, &catalog),
                        Err(message) => {
                            lock_sessions(&sessions).insert(session_id, session);
                            let _ = reply.send(Err(message));
                            continue;
                        }
                    };
                    lock_sessions(&sessions).insert(session_id, session);
                    let _ = reply.send(Ok(refreshed));
                }
                HfCommand::Prompt {
                    session_id,
                    blocks,
                    text,
                    reply,
                } => {
                    if in_flight.is_some() {
                        let _ = reply.send(Err(turn_in_flight_message()));
                        continue;
                    }
                    let session = lock_sessions(&sessions).remove(&session_id);
                    let Some(mut session) = session else {
                        let _ = reply.send(Err(format!("unknown session {session_id}")));
                        continue;
                    };
                    // §43 批次 A: a prompt starting with `/` is a command,
                    // never model text — dispatch the whitelisted subset and
                    // stream the handler's output as reply chunks (the dock
                    // captures lines, the TUI captures a sink; ACP captures
                    // into session updates). The bool only distinguishes the
                    // honest note; both outcomes end the turn cleanly.
                    if text.trim().starts_with('/') {
                        let cmd_out = out.clone();
                        let cmd_sid = session_id.clone();
                        let capture = crate::slash::Capture::install(Box::new(move |line| {
                            let _ = cmd_out.send(Outbound::Update {
                                session: SessionId::new(cmd_sid.clone()),
                                update: Box::new(SessionUpdate::AgentMessageChunk(
                                    v1::ContentChunk::new(AcpContentBlock::Text(TextContent::new(
                                        format!("{line}\n"),
                                    ))),
                                )),
                            });
                        }));
                        let _handled = crate::slash::dispatch_acp_command(
                            &session.state,
                            &mut session.runtime,
                            &mut session.selection,
                            text.trim(),
                        )
                        .await;
                        drop(capture);
                        let _ = reply.send(Ok(StopReason::EndTurn));
                        lock_sessions(&sessions).insert(session_id, session);
                        continue;
                    }
                    let sessions = Arc::clone(&sessions);
                    let out = out.clone();
                    let cancel = session.cancel.clone();
                    let task_session_id = session_id.clone();
                    let plan_flag = Arc::clone(&client_plan);
                    let handle = tokio::task::spawn_local(async move {
                        let result = run_prompt_session(
                            &mut session,
                            &out,
                            &task_session_id,
                            blocks,
                            &text,
                            plan_flag,
                        )
                        .await;
                        let _ = reply.send(result);
                        // The session goes back on the shelf whether the turn
                        // succeeded or failed; its transcript was saved inside.
                        lock_sessions(&sessions).insert(task_session_id, session);
                    });
                    in_flight = Some((session_id, cancel, handle));
                }
            }
        }
        // stdin EOF: the connection is gone, but an in-flight turn still
        // holds its session checked out. Let it run to completion so the
        // transcript saves before the process exits.
        if let Some((_, _, handle)) = in_flight.take() {
            let _ = handle.await;
        }
    }));
}

fn lock_sessions(
    sessions: &Arc<Mutex<HashMap<String, AcpSession>>>,
) -> std::sync::MutexGuard<'_, HashMap<String, AcpSession>> {
    sessions
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The one-turn-at-a-time refusal a queued command gets while a turn runs.
fn turn_in_flight_message() -> String {
    "a turn is in flight; hf serves one turn at a time, so this request must wait \
     — retry when it finishes"
        .to_string()
}

/// The slash commands this host executes, as the ACP announcement (§43 批次
/// A): descriptions come from [`editor::COMMANDS`]; a command whose entry
/// carries an argument placeholder takes unstructured input (everything the
/// user typed after the name arrives as the prompt text).
fn available_commands_update() -> AvailableCommandsUpdate {
    let whitelist: std::collections::HashSet<&str> =
        crate::slash::ACP_COMMANDS.iter().copied().collect();
    let commands = crate::editor::COMMANDS
        .iter()
        .filter_map(|(entry, description)| {
            let name = entry.split([' ', '<', '[']).next()?;
            whitelist.contains(name).then(|| {
                let takes_input = entry.contains('<') || entry.contains('[');
                let command = AvailableCommand::new(name, *description);
                if takes_input {
                    command.input(AvailableCommandInput::Unstructured(
                        UnstructuredCommandInput::new(name),
                    ))
                } else {
                    command
                }
            })
        })
        .collect();
    AvailableCommandsUpdate::new(commands)
}

/// The session's configuration options (§43 批次 B): model, reasoning effort
/// and web access as client-native selectors — the IDE renders these as UI
/// (Zed/JetBrains dropdowns) instead of the operator typing `/model`.
/// Declared on session/new and session/load; values are **session-level** —
/// switching here never writes provider.toml/config.toml, because a
/// client-driven session must not pollute persisted configuration (terminal
/// `/model` remains its owner).
fn session_config_options(
    session: &AcpSession,
    catalog: &ProviderCatalog,
) -> Vec<SessionConfigOption> {
    let web_current = crate::tool_exec::WebAccess::from_u8(
        crate::storage::lock_state(&session.state)
            .web_access
            .load(std::sync::atomic::Ordering::Relaxed),
    );
    let mut options = vec![SessionConfigOption::select(
        "web",
        "Web access",
        web_current.label(),
        ["on", "off", "local"]
            .iter()
            .map(|value| SessionConfigSelectOption::new(*value, *value))
            .collect::<Vec<_>>(),
    )];
    // Model and effort selectors only exist for catalog-bound selections:
    // env-anthropic has neither a model list nor an effort knob.
    let ProviderSelection::Profile(profile) = &session.selection else {
        return options;
    };
    let Some(provider) = catalog.provider_by_host(&profile.base_url) else {
        return options;
    };
    let models: Vec<SessionConfigSelectOption> = provider
        .models
        .iter()
        .map(|model| SessionConfigSelectOption::new(model.id.clone(), model.id.clone()))
        .collect();
    if !models.is_empty() {
        options.push(
            SessionConfigOption::select(
                "model",
                "Model",
                session.selection.model().to_string(),
                models,
            )
            .category(SessionConfigOptionCategory::Model)
            .description("Model for this session (session-level; terminal /model persists)"),
        );
    }
    let current = profile
        .reasoning_effort
        .clone()
        .unwrap_or_else(|| String::from("none"));
    options.push(
        SessionConfigOption::select(
            "effort",
            "Reasoning effort",
            current,
            ["none", "low", "medium", "high", "max"]
                .iter()
                .map(|level| SessionConfigSelectOption::new(*level, *level))
                .collect::<Vec<_>>(),
        )
        .category(SessionConfigOptionCategory::ThoughtLevel),
    );
    options
}

/// Apply a `session/set_config_option` (§43 批次 B): model and effort mutate
/// the session's selection and rebuild its runtime (transcript and session id
/// survive — the same path `/clear` uses); web flips the shared atomic the
/// tool executor already reads. All values are **session-level**: nothing
/// here persists to provider.toml/config.toml.
fn apply_config_option(
    session: &mut AcpSession,
    config_id: &str,
    value: &str,
) -> Result<(), String> {
    match config_id {
        "model" | "effort" => {
            let mut selection = session.selection.clone();
            let ProviderSelection::Profile(profile) = &mut selection else {
                return Err(format!(
                    "{config_id} is not configurable on env-anthropic sessions"
                ));
            };
            match config_id {
                // Permissive like terminal /model: an endpoint accepts models
                // the catalog never heard of.
                "model" => profile.model = value.to_string(),
                _ => {
                    if !matches!(value, "none" | "low" | "medium" | "high" | "max") {
                        return Err(format!(
                            "unknown effort '{value}'; choose none, low, medium, high or max"
                        ));
                    }
                    profile.reasoning_effort = (value != "none").then(|| value.to_string());
                }
            }
            rebuild_session_runtime(session, selection)
        }
        "web" => {
            let Some(access) = crate::tool_exec::WebAccess::parse(value) else {
                return Err(format!(
                    "unknown web access '{value}'; use on, off or local"
                ));
            };
            crate::storage::lock_state(&session.state)
                .web_access
                .store(access.as_u8(), std::sync::atomic::Ordering::Relaxed);
            Ok(())
        }
        other => Err(format!("unknown config option '{other}'")),
    }
}

/// Rebuild a session's runtime over its existing transcript with a new
/// selection — the ACP twin of the REPL's selection-driven runtime rebuilds.
/// Transcript, session id and journal survive; only the transport changes.
fn rebuild_session_runtime(
    session: &mut AcpSession,
    selection: ProviderSelection,
) -> Result<(), String> {
    let transcript = session.runtime.session().clone();
    session.runtime =
        crate::build_runtime(&session.state, transcript, selection.clone(), false, "acp")
            .map_err(|error| error.to_string())?;
    session.selection = selection;
    Ok(())
}

/// Build a fresh session runtime rooted at the requested cwd. hf's prompt
/// Convert an ACP `session/new`'s `mcpServers` into hf's config shape
/// (§43 批次 C, G-ACP5). HTTP and SSE both map onto the URL transport; the
/// client only sends those because initialize advertised the capability.
/// Stdio is mandatory support in the protocol, so it always maps through.
fn mcp_servers_from_request(servers: &[v1::McpServer]) -> Vec<(String, McpServerConfig)> {
    servers
        .iter()
        .filter_map(|server| match server {
            McpServer::Http(http) => Some((
                http.name.clone(),
                McpServerConfig {
                    url: Some(http.url.clone()),
                    headers: http
                        .headers
                        .iter()
                        .map(|header| (header.name.clone(), header.value.clone()))
                        .collect(),
                    ..McpServerConfig::default()
                },
            )),
            McpServer::Sse(sse) => Some((
                sse.name.clone(),
                McpServerConfig {
                    url: Some(sse.url.clone()),
                    headers: sse
                        .headers
                        .iter()
                        .map(|header| (header.name.clone(), header.value.clone()))
                        .collect(),
                    ..McpServerConfig::default()
                },
            )),
            McpServer::Stdio(stdio) => Some((
                stdio.name.clone(),
                McpServerConfig {
                    command: stdio.command.display().to_string(),
                    args: stdio.args.clone(),
                    env: stdio
                        .env
                        .iter()
                        .map(|variable| (variable.name.clone(), variable.value.clone()))
                        .collect(),
                    ..McpServerConfig::default()
                },
            )),
            // Non-exhaustive enum: future transports arrive before hf can
            // declare their capability, so they are simply ignored.
            _ => None,
        })
        .collect()
}

/// Create a fresh hf session rooted at `cwd`. The runtime builder, MCP
/// connections, and git snapshot all read the process cwd, so
/// the process enters the requested workspace for the build; ACP runs one
/// turn at a time on the hf thread, so no other session observes the window.
fn new_session(
    sessions: &mut HashMap<String, AcpSession>,
    selection: ProviderSelection,
    cwd: PathBuf,
    mcp_servers: &[(String, McpServerConfig)],
) -> Result<String, String> {
    std::env::set_current_dir(&cwd)
        .map_err(|error| format!("cannot enter {}: {error}", cwd.display()))?;
    let state: SessionShared = storage::new_session_state();
    let runtime = build_runtime_for_acp(
        &state,
        crate::Session::new(),
        selection.clone(),
        mcp_servers,
    )?;
    let id = storage::current_session_id(&state);
    lock_state_mode(&state, ACP_DEFAULT_MODE);
    sessions.insert(
        id.clone(),
        AcpSession {
            runtime,
            selection,
            state,
            cancel: CancellationToken::new(),
        },
    );
    Ok(id)
}

/// Resume a persisted snapshot by id. The snapshot's recorded directory wins
/// when it differs from the request cwd (the transcript was written against
/// it), matching the REPL's resume semantics without the interactive prompt.
fn load_session(
    sessions: &mut HashMap<String, AcpSession>,
    selection: ProviderSelection,
    id: &str,
    request_cwd: PathBuf,
    mcp_servers: &[(String, McpServerConfig)],
) -> Result<String, String> {
    if sessions.contains_key(id) {
        return Ok(id.to_string());
    }
    let path = storage::sessions_dir().join(format!("{id}.json"));
    let session = storage::load_saved_session(&path)?;
    if let Some(saved) = session.cwd.clone() {
        if std::env::set_current_dir(&saved).is_err() {
            let _ = std::env::set_current_dir(&request_cwd);
        }
    }
    let state: SessionShared = storage::new_session_state();
    storage::rebind_conversation(&state, id.to_string());
    let runtime = build_runtime_for_acp(&state, session, selection.clone(), mcp_servers)?;
    lock_state_mode(&state, ACP_DEFAULT_MODE);
    // §26 P2: a resumed snapshot's summaries inject once into the next turn
    // context ("already done, do not redo") — same contract as the REPL
    // resume path. The ledger itself was replayed by `build_runtime`.
    {
        let mut guard = crate::storage::lock_state(&state);
        guard.turn_summaries_inject_pending = !guard.turn_summaries.is_empty();
    }
    sessions.insert(
        id.to_string(),
        AcpSession {
            runtime,
            selection,
            state,
            cancel: CancellationToken::new(),
        },
    );
    Ok(id.to_string())
}

/// Build a runtime for the ACP surface with the process cwd already entered:
/// the merged local MCP set plus the client's `mcpServers` entries (client
/// wins on name collision, G-ACP5) connect once here.
fn build_runtime_for_acp(
    state: &SessionShared,
    session: crate::Session,
    selection: ProviderSelection,
    mcp_servers: &[(String, McpServerConfig)],
) -> Result<crate::AgentRuntime, String> {
    let cwd = std::env::current_dir().map_err(|error| error.to_string())?;
    let mcp = std::sync::Arc::new(crate::connect_mcp_servers_with(
        &cwd,
        &crate::home_dir(),
        mcp_servers,
    ));
    crate::build_runtime_with_mcp(state, session, selection, false, "acp", mcp)
        .map_err(|error| error.to_string())
}

/// Swap a live session to an ACP mode id (one of [`ACP_MODES`]): the runtime
/// policy is rebuilt and the session state's mode string follows, so the
/// next build (and `/mode`-aware surfaces) agree.
fn set_mode(
    sessions: &mut HashMap<String, AcpSession>,
    id: &str,
    mode: &str,
) -> Result<(), String> {
    if !ACP_MODES.contains(&mode) {
        return Err(format!(
            "unknown mode `{mode}`; valid values are {}",
            ACP_MODES.join(", ")
        ));
    }
    let Some(session) = sessions.get_mut(id) else {
        return Err(format!("unknown session {id}"));
    };
    crate::set_runtime_mode_policy(&mut session.runtime, mode);
    lock_state_mode(&session.state, mode);
    Ok(())
}

/// Push the session's task ledger to a plan-capable client when it changed.
/// Returns the signature now on the wire — `None` when the client cannot
/// receive plans or nothing was ever sent. An emptied ledger clears the
/// client's checklist with an empty plan (whole-list replace semantics);
/// a ledger that was never shown and is still empty sends nothing.
fn plan_sync(
    state: &SessionShared,
    client_plan: &AtomicBool,
    out: &mpsc::UnboundedSender<Outbound>,
    session_id: &SessionId,
    last: Option<&str>,
) -> Option<String> {
    if !client_plan.load(Ordering::Acquire) {
        return None;
    }
    let tasks = crate::storage::lock_state(state)
        .todo
        .export_state()
        .unwrap_or_default();
    let signature = map::plan_signature(&tasks);
    if last == Some(signature.as_str()) {
        return last.map(str::to_string);
    }
    if signature.is_empty() && last.is_none() {
        return None;
    }
    let _ = out.send(Outbound::Update {
        session: session_id.clone(),
        update: Box::new(SessionUpdate::Plan(map::plan_from_tasks(&tasks))),
    });
    Some(signature)
}

/// Run one prompt turn for a session checked out of the map: assemble the
/// same per-turn context the REPL hosts inject (§26/§27), stream updates
/// through the outbound channel, then report the terminal stop reason. The
/// reply carries only the outcome — the streaming already happened.
///
/// Turn context is a per-turn projection set on the runtime and cleared
/// right after, never persisted; the mission budget arms the same way.
async fn run_prompt_session(
    session: &mut AcpSession,
    out: &mpsc::UnboundedSender<Outbound>,
    session_id: &str,
    blocks: Vec<runtime::ContentBlock>,
    text: &str,
    client_plan: Arc<AtomicBool>,
) -> Result<StopReason, String> {
    let session_id_owned = SessionId::new(session_id.to_string());
    // The ACP client's prompt is always real user input (there is no
    // autopilot nudge surface here), so `has_user_input` follows the text.
    // Same per-turn assembly as every other host (§26/§27).
    crate::turn::arm_turn_context(
        &session.state,
        &mut session.runtime,
        text,
        !text.trim().is_empty(),
    );
    let truncated = Arc::new(Mutex::new(false));
    let last_tool = Arc::new(Mutex::new((String::new(), ToolKind::Other)));
    let mut prompter = AcpPrompter {
        session: session_id_owned.clone(),
        last_tool: Arc::clone(&last_tool),
        out: out.clone(),
    };
    let notify_last_tool = Arc::clone(&last_tool);
    let notify_truncated = Arc::clone(&truncated);
    let out_for_notify = out.clone();
    // Plan-capable clients get the ledger's live checklist up front, then a
    // fresh update whenever a tool result may have changed it. The signature
    // lives in this closure: per-turn re-sync against the ledger is the
    // contract (Plan is a whole-list replace, redundant sends are harmless
    // but skipped anyway).
    let plan_session = session_id_owned.clone();
    let plan_state = Arc::clone(&session.state);
    let mut last_plan = plan_sync(&plan_state, &client_plan, out, &plan_session, None);
    let mut notify = move |event: &runtime::AgentEvent| {
        // The permission flow needs the card id of the tool currently gating.
        if let runtime::AgentEvent::ToolUse { id, name, .. } = event {
            let mut slot = notify_last_tool
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *slot = (id.clone(), acp_tool_kind(map::tool_category(name)));
        }
        if let runtime::AgentEvent::ToolResult { .. } = event {
            last_plan = plan_sync(
                &plan_state,
                &client_plan,
                &out_for_notify,
                &plan_session,
                last_plan.as_deref(),
            );
        }
        if matches!(event, runtime::AgentEvent::Truncated(_)) {
            *notify_truncated
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
        }
        if let Some(semantic_event) = map::semantic(event) {
            if let Some(update) = to_session_update(&semantic_event) {
                let _ = out_for_notify.send(Outbound::Update {
                    session: session_id_owned.clone(),
                    update: Box::new(update),
                });
            }
        }
    };
    let result = session
        .runtime
        .run_turn_with_blocks(blocks, Some(&mut prompter), &mut notify, &session.cancel)
        .await;
    crate::turn::disarm_turn_context(&mut session.runtime);
    // Persist before reporting the outcome: the session on disk must not lag
    // behind what the client already saw streamed.
    let _ = storage::save_session_async(&session.state, session.runtime.session()).await;
    if result.is_err() && session.cancel.is_cancelled() {
        // The spec requires `cancelled` even when cancellation surfaced as an
        // underlying error.
        return Ok(StopReason::Cancelled);
    }
    // §26 P2.7: push the turn digest record without printing it — ACP stdout
    // is JSON-RPC only. Restored sessions replay the ledger once via the
    // pending flag the turn-context builder consumes.
    if let Ok(summary) = &result {
        crate::turn::record_turn_summary(&session.state, text, Some(summary));
    }
    result.map_or_else(
        |error| Err(error.to_string()),
        |_| {
            let was_truncated = *truncated
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            Ok(if was_truncated {
                StopReason::MaxTokens
            } else {
                StopReason::EndTurn
            })
        },
    )
}

/// Transcript replay after `session/load`: user and assistant text blocks as
/// chunk updates, in transcript order. Every text block rides — a message
/// with several prose blocks (e.g. interleaved with tool calls) must not
/// lose its later ones.
fn replay_updates(session_id: &str) -> Vec<SessionUpdate> {
    // Reads the snapshot directly: the hf thread owns the restored runtime,
    // but the client needs the transcript before its next prompt.
    let path = storage::sessions_dir().join(format!("{session_id}.json"));
    match crate::Session::load_from_path(&path) {
        Ok(session_file) => replay_updates_from(&session_file),
        Err(_) => Vec::new(),
    }
}

/// The pure projection behind [`replay_updates`], split out so the
/// block-per-message contract is testable without touching the sessions dir.
fn replay_updates_from(session_file: &crate::Session) -> Vec<SessionUpdate> {
    session_file
        .messages
        .iter()
        .filter_map(|message| match message.role {
            runtime::MessageRole::User | runtime::MessageRole::Assistant => {
                let user = matches!(message.role, runtime::MessageRole::User);
                Some(
                    message
                        .blocks
                        .iter()
                        .filter_map(|block| match block {
                            runtime::ContentBlock::Text { text } if !text.is_empty() => {
                                Some(render_chunk_update(user, text))
                            }
                            _ => None,
                        })
                        .collect::<Vec<_>>(),
                )
            }
            _ => None,
        })
        .flatten()
        .collect()
}

fn render_chunk_update(user: bool, text: &str) -> SessionUpdate {
    let chunk = v1::ContentChunk::new(AcpContentBlock::Text(TextContent::new(text.to_string())));
    if user {
        SessionUpdate::UserMessageChunk(chunk)
    } else {
        SessionUpdate::AgentMessageChunk(chunk)
    }
}

/// Render one semantic event as the ACP session update.
fn to_session_update(event: &map::SemanticEvent) -> Option<SessionUpdate> {
    match event {
        map::SemanticEvent::MessageChunk { text } => Some(render_chunk_update(false, text)),
        map::SemanticEvent::ThoughtChunk { text } => Some(SessionUpdate::AgentThoughtChunk(
            v1::ContentChunk::new(AcpContentBlock::Text(TextContent::new(text.clone()))),
        )),
        map::SemanticEvent::ToolCallStart {
            id,
            title,
            category,
            input,
            name,
        } => Some(SessionUpdate::ToolCall(
            ToolCall::new(id.clone(), title.clone())
                .kind(acp_tool_kind(*category))
                .name(name.clone())
                .raw_input(serde_json::Value::String(input.clone())),
        )),
        map::SemanticEvent::ToolCallResult {
            id,
            is_error,
            output,
        } => {
            let fields = ToolCallUpdateFields::new()
                .status(if *is_error {
                    ToolCallStatus::Failed
                } else {
                    ToolCallStatus::Completed
                })
                .raw_output(serde_json::Value::String(output.clone()));
            Some(SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
                id.clone(),
                fields,
            )))
        }
        map::SemanticEvent::Notice { title, detail } => Some(SessionUpdate::Notice(
            v1::Notice::new(v1::NoticeSeverity::Warning, title.clone()).description(detail.clone()),
        )),
        map::SemanticEvent::Usage { .. } => {
            // ACP v1 has no usage update (v2's `usage_update` is a preview
            // capability, §20 P5); usage stays on hf's own per-turn telemetry
            // and rides the turn's reply, not the stream.
            None
        }
    }
}

fn acp_tool_kind(category: map::ToolCategory) -> ToolKind {
    match category {
        map::ToolCategory::Read => ToolKind::Read,
        map::ToolCategory::Search => ToolKind::Search,
        map::ToolCategory::Edit => ToolKind::Edit,
        map::ToolCategory::Execute => ToolKind::Execute,
        map::ToolCategory::Other => ToolKind::Other,
    }
}

/// The session-modes block every setup response carries: the current mode
/// plus the switchable list.
fn mode_state(current: &str) -> SessionModeState {
    SessionModeState::new(
        current.to_string(),
        ACP_MODES
            .iter()
            .map(|mode| SessionMode::new(*mode, mode_title(mode)))
            .collect(),
    )
}

/// Human-readable mode names for the client's mode picker.
fn mode_title(mode: &str) -> &'static str {
    match mode {
        "read-only" => "Read only",
        "full" => "Full access",
        _ => "Workspace write",
    }
}

/// Set the session mode without the whole `SessionState` lock ceremony at
/// every call site.
fn lock_state_mode(state: &SessionShared, mode: &str) {
    storage::lock_state(state).mode = mode.to_string();
}

/// The client-adjudicated permission prompter (§20): a gated tool sends a
/// `session/request_permission` to the client and awaits the decision. Only
/// read-safe tools are pre-allowed by the `acp` policy; everything that stops
/// here reaches the client.
struct AcpPrompter {
    session: SessionId,
    /// `(tool_call_id, kind)` of the tool currently gating — set by the
    /// notify closure when the call was announced, read here.
    last_tool: Arc<Mutex<(String, ToolKind)>>,
    out: mpsc::UnboundedSender<Outbound>,
}

impl PermissionPrompter for AcpPrompter {
    fn decide<'a>(
        &'a mut self,
        request: &'a PermissionRequest,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = PermissionPromptDecision> + 'a>> {
        Box::pin(async move {
            let (tool_call_id, kind) = {
                let slot = self
                    .last_tool
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                slot.clone()
            };
            let (reply_tx, reply_rx) = oneshot::channel();
            let sent = self.out.send(Outbound::PermissionAsk {
                session: self.session.clone(),
                tool_call_id,
                category: kind,
                raw_input: request.input.clone(),
                reason: request.reason.clone(),
                reply: reply_tx,
            });
            if sent.is_err() {
                return PermissionPromptDecision::Deny {
                    reason: "the ACP connection is closed".to_string(),
                };
            }
            reply_rx.await.unwrap_or(PermissionPromptDecision::Deny {
                reason: "the forwarder dropped the permission ask".to_string(),
            })
        })
    }
}

/// The `hf prompt --jsonl` output mode (roadmap §20 P2): one JSON object per
/// line, first the session, then the shared semantic events with a monotonic
/// `seq`, then a terminal `done` or `error`. `stdout` is pure JSONL — no
/// ANSI, no progress, no save notes; diagnostics stay on stderr.
///
/// # Errors
/// Fails when the runtime cannot be built or the turn fails; the error line
/// is emitted before returning so a caller parsing the stream sees the
/// failure on the stream too.
pub(crate) async fn run_prompt_jsonl(
    state: &SessionShared,
    selection: ProviderSelection,
    instruction: &str,
) -> Result<bool, Box<dyn std::error::Error>> {
    let mode = crate::default_permission_mode(false);
    let mut runtime = crate::build_runtime(state, crate::Session::new(), selection, false, &mode)?;
    let cancel = CancellationToken::new();
    let session_id = storage::current_session_id(state);
    let session_line = serde_json::json!({
        "schema_version": 1,
        "type": map::names::SESSION,
        "session_id": session_id,
        "mode": mode,
    });
    {
        // Lock per line: the notify closure must stay Send, and `StdoutLock`
        // is not.
        let mut out = std::io::stdout().lock();
        writeln_or_err(&mut out, &session_line)?;
    }

    let mut seq: u64 = 0;
    let mut text = String::new();
    let mut truncated = false;
    // One-shot host, same per-turn assembly as every other surface (§26/§27).
    crate::turn::arm_turn_context(state, &mut runtime, instruction, true);
    {
        let mut notify = |event: &runtime::AgentEvent| {
            if let runtime::AgentEvent::TextDelta(delta) = event {
                text.push_str(delta);
            }
            if matches!(event, runtime::AgentEvent::Truncated(_)) {
                truncated = true;
            }
            let Some(semantic_event) = map::semantic(event) else {
                return;
            };
            seq += 1;
            let line = jsonl_event(seq, &semantic_event);
            let mut out = std::io::stdout().lock();
            let _ = writeln_or_err(&mut out, &line);
        };
        let result = runtime
            .run_turn_with_blocks(
                vec![runtime::ContentBlock::Text {
                    text: instruction.to_string(),
                }],
                None,
                &mut notify,
                &cancel,
            )
            .await;
        // §26 P2: the one-shot --jsonl host feeds the same summary ledger as
        // every other surface (nothing printed — stdout stays pure JSONL).
        // Recorded before the save so the record rides the snapshot to disk.
        if let Ok(summary) = &result {
            crate::turn::record_turn_summary(state, instruction, Some(summary));
        }
        let _ = storage::save_session_async(state, runtime.session()).await;
        crate::turn::disarm_turn_context(&mut runtime);
        match result {
            Ok(summary) => {
                seq += 1;
                let done = serde_json::json!({
                    "type": map::names::DONE,
                    "seq": seq,
                    "stop_reason": if truncated { "max_tokens" } else { "end_turn" },
                    // KI-015: which limit ended the turn, if any. `stop_reason`
                    // cannot say: every limit maps to `max_tokens` there.
                    "stop": crate::turn::stop_kind(summary.stop),
                    "text": text,
                    "session_id": storage::current_session_id(state),
                    "usage": {
                        "input_tokens": summary.turn_usage.input_tokens,
                        "output_tokens": summary.turn_usage.output_tokens,
                        "cache_read_tokens": summary.turn_usage.cache_read_input_tokens,
                    },
                });
                let mut out = std::io::stdout().lock();
                writeln_or_err(&mut out, &done)?;
                Ok(false)
            }
            Err(error) => {
                seq += 1;
                let failure = serde_json::json!({
                    "type": map::names::ERROR,
                    "seq": seq,
                    "message": error.to_string(),
                    "kind": error.kind(),
                });
                let mut out = std::io::stdout().lock();
                writeln_or_err(&mut out, &failure)?;
                Err(Box::<dyn std::error::Error>::from(error.to_string()))
            }
        }
    }
}

/// One JSONL line for a semantic event.
fn jsonl_event(seq: u64, event: &map::SemanticEvent) -> serde_json::Value {
    match event {
        map::SemanticEvent::MessageChunk { text } => serde_json::json!({
            "type": map::names::MESSAGE_CHUNK, "seq": seq, "text": text,
        }),
        map::SemanticEvent::ThoughtChunk { text } => serde_json::json!({
            "type": map::names::THOUGHT_CHUNK, "seq": seq, "text": text,
        }),
        map::SemanticEvent::ToolCallStart {
            id,
            name,
            title,
            category,
            input,
        } => serde_json::json!({
            "type": map::names::TOOL_START, "seq": seq,
            "id": id, "name": name, "title": title, "kind": category.as_str(), "input": input,
        }),
        map::SemanticEvent::ToolCallResult {
            id,
            is_error,
            output,
        } => serde_json::json!({
            "type": map::names::TOOL_RESULT, "seq": seq,
            "id": id, "is_error": is_error, "output": output,
        }),
        map::SemanticEvent::Usage {
            input_tokens,
            output_tokens,
            cache_read_tokens,
        } => serde_json::json!({
            "type": map::names::USAGE, "seq": seq,
            "input_tokens": input_tokens, "output_tokens": output_tokens,
            "cache_read_tokens": cache_read_tokens,
        }),
        map::SemanticEvent::Notice { title, detail } => serde_json::json!({
            "type": map::names::NOTICE, "seq": seq, "title": title, "detail": detail,
        }),
    }
}

fn writeln_or_err(
    out: &mut dyn std::io::Write,
    value: &serde_json::Value,
) -> Result<(), std::io::Error> {
    writeln!(out, "{value}")?;
    out.flush()
}

#[cfg(test)]
mod tests {
    use std::io;

    use agent_client_protocol::v1::schema::{PermissionOptionKind, ToolKind};
    use agent_client_protocol::Lines;
    use futures::{channel::mpsc, SinkExt as _, StreamExt as _};
    use serde_json::{json, Value};

    use super::{
        permission_kind_key, permission_options, run_acp_over, PermissionMemory, ProviderSelection,
    };
    use runtime::PermissionPromptDecision;

    /// A selection pinned to the compiled-in catalog seed. The ambient
    /// `resolve_selection(None, None)` made every harness test
    /// machine-dependent: a runner without a user config falls to
    /// env-anthropic, and `session_config_options` then declares only `web`
    /// — the three-selector assertion saw `["web"]` and every dependabot PR
    /// went red (CI 2026-12-10/12-11) while local machines with a config
    /// profile stayed green. The 2026-12-10 placeholder-key patch fixed the
    /// spawn half; this fixes the selection half. The seed ships in the
    /// binary, so the declaration path (`provider_by_host` on
    /// `api.deepseek.com`) is deterministic on any machine.
    fn seeded_profile_selection() -> ProviderSelection {
        ProviderSelection::Profile(provider::ProviderProfile {
            protocol: provider::ProviderProtocol::OpenAi,
            base_url: provider::builtin_base_url("deepseek")
                .expect("deepseek seed ships in the binary")
                .to_string(),
            api_key: "hf-ci-placeholder".to_string(),
            auth_token: None,
            model: "deepseek-flash".to_string(),
            max_tokens: 1024,
            reasoning_effort: None,
            context_window: None,
            sampling: api::SamplingParams::default(),
            credential_source: provider::CredentialSource::Inline,
        })
    }

    #[test]
    fn permission_options_offer_the_remember_choices() {
        let options = permission_options();
        let ids: Vec<&str> = options.iter().map(|o| o.option_id.0.as_ref()).collect();
        assert_eq!(
            ids,
            vec!["allow", "allow_always", "reject", "reject_always"],
            "all four choices must be offered: {ids:?}"
        );
        assert!(options
            .iter()
            .any(|o| matches!(o.kind, PermissionOptionKind::AllowAlways)));
        assert!(options
            .iter()
            .any(|o| matches!(o.kind, PermissionOptionKind::RejectAlways)));
    }

    #[test]
    fn permission_memory_decides_by_kind_and_clears_conflicts() {
        let mut memory = PermissionMemory::default();
        // Nothing remembered: the client gets asked.
        assert!(memory.decide("execute").is_none());
        memory.remember("execute", true);
        assert!(matches!(
            memory.decide("execute"),
            Some(PermissionPromptDecision::Allow)
        ));
        // A different kind is unaffected — remembering is per kind.
        assert!(memory.decide("edit").is_none());
        // The opposite remember-choice overrides, not accumulates.
        memory.remember("execute", false);
        assert!(matches!(
            memory.decide("execute"),
            Some(PermissionPromptDecision::Deny { .. })
        ));
    }

    #[test]
    fn permission_kind_keys_match_the_wire_shape() {
        // The wire is snake_case (serde rename_all); the memory keys must stay
        // aligned with it or a client choice made under one spelling would be
        // forgotten under another.
        assert_eq!(permission_kind_key(ToolKind::Execute), "execute");
        assert_eq!(permission_kind_key(ToolKind::Edit), "edit");
        assert_eq!(permission_kind_key(ToolKind::Other), "other");
        assert_eq!(
            serde_json::to_string(&ToolKind::Execute)
                .as_deref()
                .unwrap_or("?"),
            "\"execute\""
        );
    }

    // Generous per-line bound: the workspace suite runs many test binaries in
    // parallel and CPU starvation once pushed a read past 10s (flake observed
    // 2026-12-09), while the agent itself answers in milliseconds offline.
    const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

    /// One end of a newline-delimited JSON-RPC connection to the agent,
    /// mirroring the SDK's own integration-test harness: raw wire traffic, no
    /// typed client, so the assertions see exactly what a client would.
    /// Read one JSON line from the agent, bounded so a stuck agent fails the
    /// test instead of hanging the suite.
    async fn read_line(from_agent: &mut mpsc::UnboundedReceiver<String>) -> Value {
        let line = tokio::time::timeout(TIMEOUT, from_agent.next())
            .await
            .expect("agent should answer in time")
            .expect("agent closed its output");
        serde_json::from_str(&line).expect("agent writes JSON")
    }

    fn spawn_agent(
        selection: ProviderSelection,
    ) -> (
        mpsc::UnboundedSender<io::Result<String>>,
        mpsc::UnboundedReceiver<String>,
    ) {
        let (to_agent_tx, to_agent_rx) = mpsc::unbounded::<io::Result<String>>();
        let (from_agent_tx, from_agent_rx) = mpsc::unbounded::<String>();
        tokio::spawn(async move {
            let lines = Lines::new(from_agent_tx.sink_map_err(io::Error::other), to_agent_rx);
            let _ = run_acp_over(lines, selection).await;
        });
        (to_agent_tx, from_agent_rx)
    }

    /// `hf acp` over an in-memory transport: the protocol handshake works and
    /// a session/new really creates a hf session, without any network. The
    /// cwd stays the process's own, so the parallel test suite is untouched.
    #[tokio::test(flavor = "current_thread")]
    async fn agent_answers_initialize_and_creates_a_session() {
        let selection = seeded_profile_selection();
        let (to_agent, mut from_agent) = spawn_agent(selection);
        let send = |to_agent: &mpsc::UnboundedSender<io::Result<String>>, message: Value| {
            let _ = to_agent.unbounded_send(Ok(message.to_string()));
        };

        send(
            &to_agent,
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {"protocolVersion": 1, "clientInfo": {"name": "t", "version": "0"}},
            }),
        );
        let hello = read_line(&mut from_agent).await;
        assert_eq!(hello["id"], 1, "initialize answered: {hello}");
        assert_eq!(hello["result"]["protocolVersion"], 1);
        assert_eq!(hello["result"]["agentInfo"]["name"], "heartflow");
        assert_eq!(
            hello["result"]["agentCapabilities"]["loadSession"], true,
            "session/load is advertised: {hello}"
        );

        // A session over the process's own cwd: hf builds its runtime and
        // hands back its session id.
        send(
            &to_agent,
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "session/new",
                "params": {
                    "cwd": std::env::current_dir().expect("cwd"),
                    "mcpServers": [],
                },
            }),
        );
        let opened = read_line(&mut from_agent).await;
        assert_eq!(opened["id"], 2, "session/new answered: {opened}");
        let session_id = opened["result"]["sessionId"]
            .as_str()
            .unwrap_or_else(|| panic!("session/new response: {opened}"))
            .to_string();
        let modes = &opened["result"]["modes"];
        assert_eq!(
            modes["currentModeId"].as_str(),
            Some("workspace-write"),
            "ACP sessions start in workspace-write: {opened}"
        );

        // §43 批次 A: the response is followed by the executable-commands
        // announcement (its shape has a dedicated test below).
        let announcement = read_line(&mut from_agent).await;
        assert_eq!(announcement["method"], "session/update", "{announcement}");

        // An unknown method is a JSON-RPC error, not a hang.
        send(
            &to_agent,
            json!({"jsonrpc": "2.0", "id": 3, "method": "no/such/method"}),
        );
        let error = read_line(&mut from_agent).await;
        assert_eq!(error["id"], 3);
        assert!(error["error"].is_object(), "{error}");

        // The snapshot may not exist yet (created, never turned); the
        // well-formed id is the wire-level contract here.
        assert!(!session_id.is_empty());
        // The advertised prompt capabilities must match what
        // `map::prompt_blocks` actually handles (images, embedded text
        // resources) — advertising more would invite dropped content.
        let capabilities = &hello["result"]["agentCapabilities"]["promptCapabilities"];
        assert_eq!(capabilities["image"], true, "{hello}");
        assert_eq!(capabilities["embeddedContext"], true, "{hello}");
    }

    /// §43 批次 B: session/new declares the session's config options (model,
    /// effort, web), `session/set_config_option` applies them session-level,
    /// and the effect is observable through the `/effort` command — no model
    /// call involved (a real turn would fail with no provider).
    #[tokio::test(flavor = "current_thread")]
    async fn config_options_declared_and_applied_over_the_wire() {
        let selection = seeded_profile_selection();
        let (to_agent, mut from_agent) = spawn_agent(selection);
        let send = |to_agent: &mpsc::UnboundedSender<io::Result<String>>, message: Value| {
            let _ = to_agent.unbounded_send(Ok(message.to_string()));
        };

        send(
            &to_agent,
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": {"protocolVersion": 1, "clientInfo": {"name": "t", "version": "0"}},
            }),
        );
        let _hello = read_line(&mut from_agent).await;
        send(
            &to_agent,
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "session/new",
                "params": {"cwd": std::env::current_dir().expect("cwd"), "mcpServers": []},
            }),
        );
        let opened = read_line(&mut from_agent).await;
        let session_id = opened["result"]["sessionId"]
            .as_str()
            .expect("id")
            .to_string();
        // The 批次 A commands announcement follows the response; consume it.
        let announcement = read_line(&mut from_agent).await;
        assert_eq!(announcement["method"], "session/update", "{announcement}");

        // The declaration: three selectors with ids model / effort / web.
        let options = &opened["result"]["configOptions"];
        assert!(options.is_array(), "{opened}");
        let ids: Vec<&str> = options
            .as_array()
            .expect("array")
            .iter()
            .filter_map(|option| option["id"].as_str())
            .collect();
        assert!(
            ids.contains(&"model") && ids.contains(&"effort") && ids.contains(&"web"),
            "{ids:?}"
        );

        // Set effort to max: the response echoes the refreshed option set.
        send(
            &to_agent,
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "session/set_config_option",
                "params": {"sessionId": session_id, "configId": "effort", "value": "max"},
            }),
        );
        let applied = read_line(&mut from_agent).await;
        assert_eq!(applied["id"], 3, "{applied}");
        assert!(applied["result"]["configOptions"].is_array(), "{applied}");

        // Observable through the /effort command dispatch.
        send(
            &to_agent,
            json!({
                "jsonrpc": "2.0", "id": 4, "method": "session/prompt",
                "params": {
                    "sessionId": session_id,
                    "prompt": [{"type": "text", "text": "/effort"}],
                },
            }),
        );
        let mut saw_effort = false;
        let mut answered = None;
        for _ in 0..12 {
            let line = read_line(&mut from_agent).await;
            if line["id"] == 4 {
                answered = Some(line);
                break;
            }
            let text = line["params"]["update"]["content"]["text"]
                .as_str()
                .unwrap_or_default();
            if text.contains("reasoning effort: max") {
                saw_effort = true;
            }
        }
        assert!(saw_effort, "the applied effort shows via /effort");
        let answered = answered.expect("prompt answered");
        assert_eq!(answered["result"]["stopReason"], "end_turn", "{answered}");

        // A model id outside the catalog still applies (permissive like
        // terminal /model); an unknown config id is a JSON-RPC error.
        send(
            &to_agent,
            json!({
                "jsonrpc": "2.0", "id": 5, "method": "session/set_config_option",
                "params": {"sessionId": session_id, "configId": "model", "value": "deepseek-v4-pro"},
            }),
        );
        let model_set = read_line(&mut from_agent).await;
        assert_eq!(model_set["id"], 5, "{model_set}");
        assert!(model_set["result"].is_object(), "{model_set}");

        send(
            &to_agent,
            json!({
                "jsonrpc": "2.0", "id": 6, "method": "session/set_config_option",
                "params": {"sessionId": session_id, "configId": "nope", "value": "x"},
            }),
        );
        let unknown = read_line(&mut from_agent).await;
        assert_eq!(unknown["id"], 6);
        assert!(unknown["error"].is_object(), "{unknown}");
    }

    /// §43 批次 A: session/new announces the executable slash commands, and a
    /// `/`-prompt dispatches in the host — the handler's output streams back
    /// as reply chunks and the model is never called (a real turn would fail
    /// with no provider, so completing the turn proves the dispatch path).
    #[tokio::test(flavor = "current_thread")]
    async fn slash_prompt_dispatches_in_the_host_and_commands_are_announced() {
        let selection = seeded_profile_selection();
        let (to_agent, mut from_agent) = spawn_agent(selection);
        let send = |to_agent: &mpsc::UnboundedSender<io::Result<String>>, message: Value| {
            let _ = to_agent.unbounded_send(Ok(message.to_string()));
        };

        send(
            &to_agent,
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": {"protocolVersion": 1, "clientInfo": {"name": "t", "version": "0"}},
            }),
        );
        let _hello = read_line(&mut from_agent).await;
        send(
            &to_agent,
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "session/new",
                "params": {"cwd": std::env::current_dir().expect("cwd"), "mcpServers": []},
            }),
        );
        let opened = read_line(&mut from_agent).await;
        assert_eq!(opened["id"], 2, "session/new answered: {opened}");
        let session_id = opened["result"]["sessionId"]
            .as_str()
            .expect("id")
            .to_string();

        // The announcement follows the response: the whitelist names the
        // stateless subset — with the REPL-deep commands absent.
        let announcement = read_line(&mut from_agent).await;
        assert_eq!(
            announcement["method"], "session/update",
            "the announcement is a session/update: {announcement}"
        );
        assert_eq!(announcement["params"]["sessionId"], session_id);
        let commands = &announcement["params"]["update"]["availableCommands"];
        assert!(commands.is_array(), "{announcement}");
        let names: Vec<&str> = commands
            .as_array()
            .expect("array")
            .iter()
            .filter_map(|command| command["name"].as_str())
            .collect();
        assert!(names.contains(&"/remember"), "{names:?}");
        assert!(names.contains(&"/compact"), "{names:?}");
        assert!(names.contains(&"/save"), "{names:?}");
        assert!(
            !names.contains(&"/plan") && !names.contains(&"/open"),
            "REPL-deep commands stay out: {names:?}"
        );
        // An argument-taking command carries the unstructured input hint.
        let remember = commands
            .as_array()
            .expect("array")
            .iter()
            .find(|command| command["name"] == "/remember")
            .expect("/remember announced");
        assert!(
            remember["input"]["hint"].is_string(),
            "argument hint present: {remember}"
        );

        // A `/`-prompt dispatches: bare /remember answers its usage line
        // through a reply chunk and the turn ends — no model involved.
        send(
            &to_agent,
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "session/prompt",
                "params": {
                    "sessionId": session_id,
                    "prompt": [{"type": "text", "text": "/remember"}],
                },
            }),
        );
        let mut saw_usage = false;
        let mut answered = None;
        for _ in 0..12 {
            let line = read_line(&mut from_agent).await;
            if line["id"] == 3 {
                answered = Some(line);
                break;
            }
            let text = line["params"]["update"]["content"]["text"]
                .as_str()
                .unwrap_or_default();
            if text.contains("usage: /remember") {
                saw_usage = true;
            }
        }
        assert!(saw_usage, "the usage note streamed to the client");
        let answered = answered.expect("prompt answered");
        assert_eq!(answered["result"]["stopReason"], "end_turn", "{answered}");

        // An unknown `/`-command answers honestly instead of reaching the
        // model — and still ends the turn.
        send(
            &to_agent,
            json!({
                "jsonrpc": "2.0", "id": 4, "method": "session/prompt",
                "params": {
                    "sessionId": session_id,
                    "prompt": [{"type": "text", "text": "/nope"}],
                },
            }),
        );
        let mut saw_note = false;
        let mut answered = None;
        for _ in 0..12 {
            let line = read_line(&mut from_agent).await;
            if line["id"] == 4 {
                answered = Some(line);
                break;
            }
            let text = line["params"]["update"]["content"]["text"]
                .as_str()
                .unwrap_or_default();
            if text.contains("needs the blocking REPL") {
                saw_note = true;
            }
        }
        assert!(saw_note, "the honest note streamed: saw {saw_note}");
        let answered = answered.expect("prompt answered");
        assert_eq!(answered["result"]["stopReason"], "end_turn", "{answered}");
    }

    /// Transcript replay keeps every text block of a message: a multi-block
    /// answer (prose interrupted by tool calls) must not lose its tail.
    #[test]
    fn replay_keeps_every_text_block_of_a_message() {
        use runtime::{ContentBlock, ConversationMessage, MessageRole};

        let mut session_file = crate::Session::new();
        session_file.messages.push(ConversationMessage {
            role: MessageRole::User,
            blocks: vec![ContentBlock::Text {
                text: "first ask".to_string(),
            }],
            usage: None,
            pinned: false,
            protected: false,
        });
        session_file.messages.push(ConversationMessage {
            role: MessageRole::Assistant,
            blocks: vec![
                ContentBlock::Text {
                    text: "part one".to_string(),
                },
                ContentBlock::ToolUse {
                    id: "t1".to_string(),
                    name: "bash".to_string(),
                    input: "{}".to_string(),
                },
                ContentBlock::Text {
                    text: "part two".to_string(),
                },
            ],
            usage: None,
            pinned: false,
            protected: false,
        });
        let updates = super::replay_updates_from(&session_file);
        let texts: Vec<&str> = updates
            .iter()
            .map(|update| match update {
                super::SessionUpdate::UserMessageChunk(chunk)
                | super::SessionUpdate::AgentMessageChunk(chunk) => match &chunk.content {
                    super::AcpContentBlock::Text(text) => text.text.as_str(),
                    _ => "",
                },
                _ => "",
            })
            .collect();
        assert_eq!(
            texts,
            vec!["first ask", "part one", "part two"],
            "every text block replays, tool blocks do not: {texts:?}"
        );
    }

    #[test]
    fn jsonl_event_lines_carry_type_seq_and_payload() {
        use super::jsonl_event;
        use super::map::{SemanticEvent, ToolCategory};

        let start = jsonl_event(
            3,
            &SemanticEvent::ToolCallStart {
                id: "t1".to_string(),
                name: "bash".to_string(),
                title: "bash: cargo test".to_string(),
                category: ToolCategory::Execute,
                input: "{}".to_string(),
            },
        );
        assert_eq!(start["type"], "tool_use");
        assert_eq!(start["seq"], 3);
        assert_eq!(start["kind"], "execute");
        assert_eq!(start["name"], "bash");

        let chunk = jsonl_event(
            1,
            &SemanticEvent::MessageChunk {
                text: "hi".to_string(),
            },
        );
        assert_eq!(chunk["type"], "text_delta");
        assert_eq!(chunk["seq"], 1);

        let usage = jsonl_event(
            7,
            &SemanticEvent::Usage {
                input_tokens: 10,
                output_tokens: 20,
                cache_read_tokens: 0,
            },
        );
        assert_eq!(usage["type"], "usage");
        assert_eq!(usage["output_tokens"], 20);
    }

    #[test]
    fn stream_wire_names_are_the_jsonl_vocabulary() {
        use super::map::names;
        assert_eq!(names::SESSION, "session");
        assert_eq!(names::DONE, "done");
        assert_eq!(names::ERROR, "error");
        assert_eq!(names::MESSAGE_CHUNK, "text_delta");
        assert_eq!(names::THOUGHT_CHUNK, "thinking_delta");
        assert_eq!(names::TOOL_START, "tool_use");
        assert_eq!(names::TOOL_RESULT, "tool_result");
    }
}
