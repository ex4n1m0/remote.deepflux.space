//! Typed IPC surface (RD-011: "communicate through typed commands/
//! channels"). Every type here is JSON-serializable **metadata**: state
//! names, ids, counters, and short strings — snake_case like the signaling
//! schema. Nothing in this module can carry frame bytes, GPU surfaces, SDP
//! bodies, or input payloads — that is the structural proof of AGENTS.md
//! invariant 1 (see the IPC surface table in `docs/reports/m4-shell.md`).
//! ADR-020: the engine status/monitor/viewer DTOs and the connect/quality/
//! monitor argument structs were removed with the engine.

use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Commands (frontend → Rust). Arguments are primitives/strings only.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SettingsPatch {
    pub device_name: String,
    #[serde(default)]
    pub launch_at_login: bool,
    /// ADR-009: answer connection requests (host presence at launch).
    #[serde(default = "default_true")]
    pub host_sharing: bool,
    /// ADR-011: run elevated so the agent has admin rights (applies on
    /// the next launch).
    #[serde(default = "default_true")]
    pub agent_admin: bool,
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
    /// ADR-025 (the Commander): whether other computers may use this one's
    /// files. Absent: UNCHANGED, as the room switch above.
    #[serde(default)]
    pub file_service: Option<bool>,
}

fn default_true() -> bool {
    true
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
    #[serde(default)]
    pub launch_at_login: bool,
    /// ADR-009: answer connection requests (host presence at launch).
    #[serde(default = "default_true")]
    pub host_sharing: bool,
    /// ADR-011: run elevated so the agent has admin rights.
    #[serde(default = "default_true")]
    pub agent_admin: bool,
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
    /// ADR-025 (the Commander): other computers may use this one's files.
    #[serde(default = "default_true")]
    pub file_service: bool,
}
