//! AI-agent MCP bridge (ADR-004, RD-018; ADR-016): the product front door
//! for local agents.
//!
//! When the app runs with `--mcp`, a stdio MCP server (official `rmcp`
//! SDK) serves the in-app assistant to the user's local agent — ZCode,
//! Claude Code, Cursor — as tools: `deepflux_prompt` hands in a prompt
//! (the same call the panel's input box makes) and `deepflux_assistant`
//! reads back what it did and said; `deepflux_machines` lists the
//! account's machines.
//!
//! ADR-020 (Deeparzak): the engine-dependent bridge tools (remote
//! screenshot, click, type, key, scroll, connect, disconnect, session
//! status, wait_connected) were removed with the remote-desktop engine.
//!
//! Safety posture (ADR-004 §4/§5): localhost process only (stdio), text
//! payloads never logged, no remote shell of its own. ADR-016:
//! `deepflux_prompt` starts a turn of the in-app assistant with the LOCAL
//! user's full authority (shell, files, `ssh_run`). That is the launching
//! process's own authority: stdio exists only for the process that started
//! the app, and the elevation relaunch (`elevate.rs`: a fresh process
//! started through the shell) does not carry those pipes — relied on here,
//! not exercised live. The audit rail records WHO started such a turn
//! (actor `mcp-bridge`), never the prompt.

use tauri::{AppHandle, Manager};

use crate::agent::audit::{AuditEntry, AuditLog};

/// Spawn the stdio MCP server thread (tokio current-thread runtime). The
/// process's stdio belongs to the MCP client from here on — only spawned
/// in `--mcp` mode.
pub fn spawn(app: AppHandle) {
    std::thread::Builder::new()
        .name("mcp-bridge".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("mcp tokio runtime");
            rt.block_on(async move {
                use rmcp::ServiceExt;
                match AgentBridge::new(app).serve(rmcp::transport::stdio()).await {
                    Ok(server) => {
                        eprintln!("[mcp] stdio server running");
                        let _ = server.waiting().await;
                    }
                    Err(err) => eprintln!("[mcp] server error: {err}"),
                }
            });
        })
        .expect("spawn mcp bridge");
}

#[derive(Clone)]
struct AgentBridge {
    app: AppHandle,
}

impl AgentBridge {
    fn new(app: AppHandle) -> Self {
        Self { app }
    }
}

use rmcp::handler::server::wrapper::Parameters;
use rmcp::{schemars, tool, tool_router};

fn err_json(kind: &str, msg: &str) -> String {
    serde_json::json!({ "ok": false, "kind": kind, "error": msg }).to_string()
}

#[tool_router(server_handler)]
impl AgentBridge {
    /// The account's machines, as the assistant's machines_list reads them.
    #[tool(
        description = "The machines of this machine's account room as JSON rows: key, code, id, name, in_chat, online — the same list the in-app assistant's machines_list tool reads."
    )]
    fn deepflux_machines(&self) -> String {
        serde_json::to_string_pretty(&crate::agent::tools::machines_rows(&self.app))
            .unwrap_or_else(|_| err_json("machines", "could not list the machines"))
    }

    /// Hand the in-app assistant a prompt (the same as typing it into its panel).
    #[tool(
        description = "Give the in-app assistant a prompt — the same as typing it into its panel — and return at once with wait_for_seq. The turn ends with an event of kind \"done\": read deepflux_assistant until it shows one whose seq is at least wait_for_seq (busy alone is not a start or end signal). Refused when the assistant has no API key or is still busy."
    )]
    fn deepflux_prompt(
        &self,
        Parameters(PromptParams { text }): Parameters<PromptParams>,
    ) -> String {
        let app = &self.app;
        let (configured, busy) = match crate::agent::agent_status(app.clone()) {
            Ok(status) => (
                status.get("configured") == Some(&serde_json::Value::Bool(true)),
                status.get("busy") == Some(&serde_json::Value::Bool(true)),
            ),
            Err(e) => return err_json("prompt", &e),
        };
        if !configured {
            return err_json("prompt", "the in-app assistant has no API key configured");
        }
        if busy {
            return err_json(
                "prompt",
                "the in-app assistant is still busy with another turn",
            );
        }
        // The turn's events get this number or a higher one. `busy` is no
        // start signal: it turns true only when the worker picks the prompt
        // up, which can be a moment after this returns.
        let next_seq = app
            .state::<crate::commands::AppServices>()
            .assistant
            .transcript_next_seq();
        match crate::agent::agent_send(app.clone(), crate::agent::AgentSendArgs { text }) {
            Ok(()) => {
                // ADR-013 audit rail: the prompt TEXT never enters the log
                // (invariant 6) — only that an external agent started a turn.
                AuditLog::shared(app).record(AuditEntry::new(
                    "mcp-bridge",
                    "prompt",
                    "assistant-turn",
                    "queued",
                ));
                serde_json::json!({
                    "ok": true,
                    "wait_for_seq": next_seq,
                    "detail": format!(
                        "prompt queued — read deepflux_assistant until an event of kind \"done\" \
                         with a seq of at least {next_seq} appears; it ends the turn"
                    ),
                })
                .to_string()
            }
            Err(e) => err_json("prompt", &e),
        }
    }

    /// What the in-app assistant did and said most recently.
    #[tool(
        description = "The in-app assistant's recent events — messages, its thinking, tool calls with their real input and result, errors, done — as JSON: {busy, next_seq, events:[{seq, event}]}, oldest first; an event is {seq, event:{kind, ...}} and kind \"done\" ends a turn; a tool call is two events, \"tool_start\" (its input) and \"tool_call\" (its result) sharing a \"call\" number. from_seq returns the events from that sequence number on (pass the last seq you have plus one); left out, all kept events. limit caps them (default 50, max 200)."
    )]
    fn deepflux_assistant(
        &self,
        Parameters(AssistantParams { from_seq, limit }): Parameters<AssistantParams>,
    ) -> String {
        let services = self.app.state::<crate::commands::AppServices>();
        let (busy, events) = services
            .assistant
            .transcript_since(from_seq.unwrap_or(0), limit.unwrap_or(50).clamp(1, 200));
        let next_seq = services.assistant.transcript_next_seq();
        let answer = serde_json::json!({ "busy": busy, "next_seq": next_seq, "events": events });
        serde_json::to_string(&answer).unwrap_or_else(|e| err_json("assistant", &e.to_string()))
    }
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
struct PromptParams {
    text: String,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
struct AssistantParams {
    from_seq: Option<usize>,
    limit: Option<usize>,
}
