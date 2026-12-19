//! Input event vocabulary (ADR-020: lifted from `protocol::wire` when the
//! remote-desktop engine crates were removed).
//!
//! The agent's own-screen tools (`agent::localdesktop`) build these events
//! and inject them through [`crate::SendInputSink`]; the types are the
//! former session wire's input subset, unchanged (same variant order, same
//! serde tags, same redacted `Debug`). The binary framing around them
//! (version byte + bincode) died with the engine — nothing here serializes
//! to the wire any more; the serde derives stay for diagnostics/JSON.
//!
//! ## Input safety
//!
//! Every `InputEvent` carries a per-channel monotonic `seq` (kept for the
//! sink's tracking and diagnostics). Coordinates are normalized to
//! `0..=65535` over the selected monitor, matching `SendInput`
//! absolute-mode semantics.

use serde::{Deserialize, Serialize};

/// Controller-to-host input events. `seq` is per-channel monotonic from the
/// controller; the host never trusts it for ordering on `input-fast`
/// (unordered channel) but does detect gaps on `input-reliable`.
///
/// Invariant 6 (input never logged) is enforced here, not just in docstrings:
/// [`core::fmt::Debug`] prints only the variant name and `seq`; every payload
/// field — coordinates, buttons, scan codes, typed text — is redacted (QA
/// F3). Logging frameworks get the redacted form for free via the derived
/// `Debug` on transport event types wrapping it.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub enum InputEvent {
    /// Coalesced pointer position. Normalized `0..=65535` over the active
    /// monitor. Travels on `input-fast`.
    MouseMove { seq: u64, x: u16, y: u16 },
    /// Button transitions are never coalesced. `input-reliable`.
    MouseButton {
        seq: u64,
        button: MouseButton,
        state: ButtonState,
    },
    /// Wheel ticks. `input-reliable`.
    Wheel {
        seq: u64,
        delta_v: i32,
        delta_h: i32,
    },
    /// Scan-code based key event (physical key, layout independent).
    /// `input-reliable`.
    Key {
        seq: u64,
        scan_code: u16,
        extended: bool,
        state: ButtonState,
    },
    /// Unicode text path, separate from scan codes (IME/typed characters).
    /// `input-reliable`.
    Text { seq: u64, code_points: String },
    /// Release every held key/button. Sent by the controller on focus loss;
    /// emitted locally by the host on reliable-input sequence gap or
    /// disconnect. Safety net for stuck keys.
    AllKeysUp { trigger: AllKeysUpTrigger },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    X1,
    X2,
}

/// Invariant 6: input payloads (coordinates, buttons, keys, text) are never
/// printable via `Debug`. Only the variant name and `seq` appear; the safety
/// trigger on `AllKeysUp` is diagnostic state, not user input, and stays
/// visible. Regression-tested in `tests` below (QA F3).
impl core::fmt::Debug for InputEvent {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            InputEvent::MouseMove { seq, .. } => {
                write!(f, "MouseMove {{ seq: {seq}, payload: <redacted> }}")
            }
            InputEvent::MouseButton { seq, .. } => {
                write!(f, "MouseButton {{ seq: {seq}, payload: <redacted> }}")
            }
            InputEvent::Wheel { seq, .. } => {
                write!(f, "Wheel {{ seq: {seq}, payload: <redacted> }}")
            }
            InputEvent::Key { seq, .. } => {
                write!(f, "Key {{ seq: {seq}, payload: <redacted> }}")
            }
            InputEvent::Text { seq, .. } => {
                write!(f, "Text {{ seq: {seq}, payload: <redacted> }}")
            }
            InputEvent::AllKeysUp { trigger } => {
                write!(f, "AllKeysUp {{ trigger: {trigger:?} }}")
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ButtonState {
    Pressed,
    Released,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AllKeysUpTrigger {
    /// Controller-side focus loss.
    FocusLost,
    /// Host detected a reliable-input sequence gap.
    SequenceGap,
    /// Host-side session teardown.
    Disconnect,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_encoding_of_shared_enums_stays_snake_case() {
        assert_eq!(
            serde_json::to_string(&AllKeysUpTrigger::SequenceGap).unwrap(),
            "\"sequence_gap\""
        );
    }

    /// QA F3: input payloads must never be printable — coordinates,
    /// buttons, scan codes, and typed text all redact.
    #[test]
    fn input_event_debug_is_redacted() {
        let cases: Vec<(InputEvent, &str)> = vec![
            (
                InputEvent::MouseMove {
                    seq: 7,
                    x: 12_345,
                    y: 54_321,
                },
                "12",
            ),
            (
                InputEvent::MouseButton {
                    seq: 8,
                    button: MouseButton::Right,
                    state: ButtonState::Pressed,
                },
                "Right",
            ),
            (
                InputEvent::Key {
                    seq: 9,
                    scan_code: 0x1E,
                    extended: true,
                    state: ButtonState::Pressed,
                },
                "30",
            ),
            (
                InputEvent::Text {
                    seq: 10,
                    code_points: "hunter2-do-not-log".to_owned(),
                },
                "hunter2",
            ),
        ];
        for (event, secret) in cases {
            let direct = format!("{event:?}");
            assert!(
                !direct.contains(secret),
                "bare Debug leaked {secret:?}: {direct}"
            );
            assert!(
                direct.contains("<redacted>"),
                "missing redaction marker: {direct}"
            );
        }
        // AllKeysUp's trigger is diagnostic state, not user input — visible
        // (derived Debug uses the Rust variant name, not the serde tag).
        let all_up = format!(
            "{:?}",
            InputEvent::AllKeysUp {
                trigger: AllKeysUpTrigger::SequenceGap
            }
        );
        assert!(all_up.contains("SequenceGap"));
    }
}
