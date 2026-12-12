//! Typed IPC surface (RD-011: "communicate through typed commands/
//! channels"). Every type here is JSON-serializable **metadata**: state
//! names, ids, counters, and short strings — snake_case like the signaling
//! schema. Nothing in this module can carry frame bytes, GPU surfaces, SDP
//! bodies, or input payloads — that is the structural proof of AGENTS.md
//! invariant 1 (see the IPC surface table in `docs/reports/m4-shell.md`).

use serde::{Deserialize, Serialize};

use crate::engine::{EngineCounters, EngineStatus};

// ---------------------------------------------------------------------------
// Commands (frontend → Rust). Arguments are primitives/strings only.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SettingsPatch {
    pub device_name: String,
    pub signaling_base_url: String,
    pub default_quality: String,
    pub default_viewer_scale: String,
    #[serde(default)]
    pub launch_at_login: bool,
    /// ADR-009: answer connection requests (host presence at launch).
    #[serde(default = "default_true")]
    pub host_sharing: bool,
    /// ADR-011: run elevated so the agent has admin rights (applies on
    /// the next launch).
    #[serde(default = "default_true")]
    pub agent_admin: bool,
    /// Domains allowed for assistant downloads without asking (Settings
    /// UI editable; `agent_download_domains` in the store).
    #[serde(default)]
    pub agent_download_domains: Vec<String>,
    /// ADR-013 P3 fleet slice 2: opt-in to remote agent instructions
    /// (paired machines' agent-bit inbox messages wake the assistant).
    /// Defaults OFF for callers that predate the field — never auto-on.
    #[serde(default)]
    pub allow_remote_agent_instructions: bool,
    /// ADR-019 step 4: take asks from the other machines of this room (and
    /// an instruction over a live session). Absent: UNCHANGED — a caller
    /// that predates the field, or leaves it out, never flips the switch
    /// either way (a review finding: a default here would turn it back on).
    #[serde(default)]
    pub room_agent_instructions: Option<bool>,
    /// ADR-008: automatic update checks (download/install stay explicit
    /// user presses). Defaults ON for callers that predate the field.
    #[serde(default = "default_true")]
    pub auto_update: bool,
}

fn default_true() -> bool {
    true
}

/// The frontend passes this one in snake_case (`ipc.ts`: `{ args: { monitor_id } }`).
/// `tests/command_args_wire.rs` checks every typed command argument against
/// the keys `ipc.ts` really sends.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SelectMonitorArgs {
    pub monitor_id: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SetQualityArgs {
    pub preset: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ConnectArgs {
    pub code: String,
    /// Agent session (chat-only connect): true suppresses the viewer —
    /// the session exists to talk to the peer's assistant; attach the
    /// visual later with `viewer_show` to monitor it.
    #[serde(default)]
    pub agent: bool,
}

// ---------------------------------------------------------------------------
// Results / event payloads (Rust → frontend).
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct Identity {
    pub device_id: String,
    pub device_name: String,
    /// The connection code other machines enter to control this one
    /// (= the device id; one code per machine, no directory service in MVP).
    pub connection_code: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SettingsDto {
    pub device_id: String,
    pub device_name: String,
    pub signaling_base_url: String,
    pub default_quality: String,
    pub default_viewer_scale: String,
    #[serde(default)]
    pub launch_at_login: bool,
    /// ADR-009: answer connection requests (host presence at launch).
    #[serde(default = "default_true")]
    pub host_sharing: bool,
    /// ADR-011: run elevated so the agent has admin rights.
    #[serde(default = "default_true")]
    pub agent_admin: bool,
    #[serde(default)]
    pub agent_download_domains: Vec<String>,
    /// ADR-013 P3 fleet slice 2: remote agent instructions opt-in
    /// (Settings toggle; default off).
    #[serde(default)]
    pub allow_remote_agent_instructions: bool,
    /// ADR-019 step 4: take asks from the other machines of this room
    /// (Settings toggle; default on).
    #[serde(default = "default_true")]
    pub room_agent_instructions: bool,
    /// ADR-008: automatic update checks (Settings toggle).
    #[serde(default = "default_true")]
    pub auto_update: bool,
}

/// One display the host can share.
#[derive(Debug, Clone, Serialize)]
pub struct MonitorDto {
    pub monitor_id: String,
    pub label: String,
    pub width_px: u32,
    pub height_px: u32,
    pub is_primary: bool,
    pub desktop_left: i32,
    pub desktop_top: i32,
}

#[derive(Debug, Clone, Serialize)]
pub struct ViewerInfo {
    pub created: bool,
    pub fullscreen: bool,
    pub focused: bool,
    pub scale: String,
}

/// Pull-based engine status (the authoritative counterpart to the
/// `engine://state` push events).
#[derive(Debug, Clone, Serialize)]
pub struct EngineStatusDto {
    pub host_state: String,
    pub controller_state: String,
    pub session_id: Option<String>,
    pub viewer: ViewerInfo,
    pub host_monitors: Vec<MonitorDto>,
    pub peer_monitors: Vec<MonitorDto>,
    pub active_monitor: Option<String>,
    pub quality: String,
    pub encoder: Option<String>,
    /// Agent session: the viewer is currently suppressed (chat-only) —
    /// the UI's "show the screen" affordance while true.
    pub viewer_suppressed: bool,
    /// The live controller session was initiated with the Agent verb.
    pub session_agent: bool,
    /// Host side: the connected controller asked us not to stream video.
    pub streaming_suppressed: bool,
    /// The connection service answers right now. The panel clears its
    /// "lost its connection service" banner on this flag (`state/reducer.ts`).
    pub signaling_online: bool,
    pub counters: EngineCounters,
}

impl From<EngineStatus> for EngineStatusDto {
    fn from(status: EngineStatus) -> Self {
        Self {
            host_state: status.host_state,
            controller_state: status.controller_state,
            session_id: status.session_id,
            viewer: ViewerInfo {
                created: status.viewer_created,
                fullscreen: status.viewer_fullscreen,
                focused: status.viewer_focused,
                scale: status.viewer_scale,
            },
            host_monitors: status.host_monitors,
            peer_monitors: status.peer_monitors,
            active_monitor: status.active_monitor,
            quality: status.quality,
            encoder: status.encoder,
            viewer_suppressed: status.viewer_suppressed,
            session_agent: status.session_agent,
            streaming_suppressed: status.streaming_suppressed,
            signaling_online: status.signaling_online,
            counters: status.counters,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_status_the_panel_receives_carries_the_signaling_flag() {
        // The panel clears its "lost its connection service" banner when
        // this flag is true (`state/reducer.ts`, the `poll` action). The
        // engine flag and the panel half landed in 9e0493a; the status in
        // between did not carry it, so the banner never cleared by itself
        // (seen live on 2026-11-25 and on 2026-11-28). The `--mcp` bridge
        // serves this same status.
        let status = crate::engine::EngineStatus {
            device_id: "0123456789abcdef".to_owned(),
            host_state: "Idle".to_owned(),
            controller_state: "Online".to_owned(),
            session_id: None,
            session_peer: None,
            viewer_created: false,
            viewer_hwnd: 0,
            viewer_fullscreen: false,
            viewer_focused: false,
            viewer_scale: "fit".to_owned(),
            viewer_client_w: 0,
            viewer_client_h: 0,
            viewer_swapchain_w: 0,
            viewer_swapchain_h: 0,
            host_monitors: Vec::new(),
            peer_monitors: Vec::new(),
            active_monitor: None,
            quality: "balanced".to_owned(),
            encoder: None,
            viewer_suppressed: false,
            session_agent: false,
            streaming_suppressed: false,
            signaling_online: true,
            counters: crate::engine::EngineCounters::default(),
            input: crate::engine::diag::InputStat::default(),
        };
        let json = serde_json::to_value(EngineStatusDto::from(status)).expect("serializes");
        assert_eq!(json["signaling_online"], serde_json::Value::Bool(true));
    }
}
