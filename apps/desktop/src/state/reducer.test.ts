/** Reducer tests: engine events (and polls) drive every UI state change. */
import { describe, expect, it } from "vitest";
import { engineReducer, initialUiState } from "./reducer";
import type { EngineStatus } from "../types";

const poll = (patch: Partial<EngineStatus>): EngineStatus => ({
  device_id: "dev",
  host_state: "Idle",
  controller_state: "Idle",
  session_id: null,
  viewer: { created: false, fullscreen: false, focused: false, scale: "fit" },
  viewer_client_w: 0,
  viewer_client_h: 0,
  viewer_swapchain_w: 0,
  viewer_swapchain_h: 0,
  host_monitors: [],
  peer_monitors: [],
  active_monitor: null,
  quality: "balanced",
  encoder: null,
  viewer_suppressed: false,
  session_agent: false,
  streaming_suppressed: false,
  signaling_online: true,
  counters: {
    input_sent_fast: 0,
    input_sent_reliable: 0,
    input_all_keys_up_sent: 0,
    frames_captured: 0,
    frames_encoded: 0,
    frames_presented: 0,
    keyframes: 0,
    monitor_switches: 0,
    encoder_rebuilds: 0,
  },
  ...patch,
});

describe("engineReducer", () => {
  it("tracks state changes per machine", () => {
    let state = initialUiState();
    state = engineReducer(state, { type: "state", machine: "host", state: "Registering", session_id: null });
    expect(state.hostState).toBe("Registering");
    state = engineReducer(state, { type: "state", machine: "controller", state: "Online", session_id: null });
    expect(state.controllerState).toBe("Online");
    expect(state.hostState).toBe("Registering");
  });

  it("shows and clears the consent prompt", () => {
    let state = initialUiState();
    state = engineReducer(state, {
      type: "consent",
      event: { controller_device_id: "ctrl-1", session_id: "s1", ai_session: false, paired: false, pairing_proof_ok: false, requester_name: null },
    });
    expect(state.consent?.controller_device_id).toBe("ctrl-1");
    state = engineReducer(state, { type: "session-established", session_id: "s1", peer: null });
    expect(state.consent).toBeNull();
    expect(state.sessionId).toBe("s1");
  });

  it("tracks the session peer — set on establish, kept across polls, cleared on end", () => {
    let state = initialUiState();
    state = engineReducer(state, { type: "session-established", session_id: "s1", peer: "ctrl-1" });
    expect(state.sessionPeer).toBe("ctrl-1");
    // The poll doesn't carry the peer — it must not clobber it.
    state = engineReducer(state, { type: "poll", status: poll({ session_id: "s1" }) });
    expect(state.sessionPeer).toBe("ctrl-1");
    state = engineReducer(state, {
      type: "session-ended",
      event: { cause: "User", code: "user_disconnect", message: "x", hint: null },
    });
    expect(state.sessionPeer).toBeNull();
  });

  it("marks the peer online on consent and offline on session end", () => {
    let state = initialUiState();
    state = engineReducer(state, { type: "peer", event: { device_id: "ctrl-1", online: true } });
    expect(state.peerOnline["ctrl-1"]).toBe(true);
    state = engineReducer(state, {
      type: "session-ended",
      event: { cause: "User", code: "user_disconnect", message: "x", hint: null },
    });
    expect(state.sessionId).toBeNull();
    expect(state.lastEnd?.code).toBe("user_disconnect");
    state = engineReducer(state, { type: "peer", event: { device_id: "ctrl-1", online: false } });
    expect(state.peerOnline["ctrl-1"]).toBe(false);
  });

  it("ignores a repeated peer state (presence re-tells online every round)", () => {
    let state = initialUiState();
    state = engineReducer(state, { type: "peer", event: { device_id: "ctrl-1", online: true } });
    const again = engineReducer(state, { type: "peer", event: { device_id: "ctrl-1", online: true } });
    expect(again).toBe(state);
    const offline = engineReducer(state, { type: "peer", event: { device_id: "ctrl-1", online: false } });
    expect(offline.peerOnline["ctrl-1"]).toBe(false);
  });

  it("remembers that the viewer window could not be made until the session ends", () => {
    let state = initialUiState();
    state = engineReducer(state, {
      type: "error",
      event: { code: "viewer_failed", message: "viewer renderer: …", hint: null },
    });
    expect(state.viewerFailed).toBe(true);
    // Dismissing the banner does not bring back "opening the viewer".
    state = engineReducer(state, { type: "clear-error" });
    expect(state.lastError).toBeNull();
    expect(state.viewerFailed).toBe(true);
    state = engineReducer(state, {
      type: "session-ended",
      event: { cause: "User", code: "user_disconnect", message: "x", hint: null },
    });
    expect(state.viewerFailed).toBe(false);
    // Another kind of error does not set it.
    state = engineReducer(state, {
      type: "error",
      event: { code: "uipi_blocked", message: "x", hint: null },
    });
    expect(state.viewerFailed).toBe(false);
  });

  it("stores caps per origin and diagnostics snapshots", () => {
    let state = initialUiState();
    const monitor = {
      monitor_id: "\\\\.\\DISPLAY1",
      label: "1920x1080",
      width_px: 1920,
      height_px: 1080,
      is_primary: true,
      desktop_left: 0,
      desktop_top: 0,
    };
    state = engineReducer(state, { type: "caps", event: { origin: "peer", monitors: [monitor] } });
    expect(state.peerMonitors).toHaveLength(1);
    state = engineReducer(state, {
      type: "diagnostics",
      snapshot: {
        session_id: "s1",
        origin: "controller",
        stages_ms: { decode_to_present: { p50_ms: 2.5, p95_ms: 4.1, count: 90 } },
        fps: { present: 60 },
        link: null,
        queues: {},
        input: {
          applied: 3,
          suppressed: 0,
          gaps: 0,
          all_keys_up: 1,
          held: 0,
          inject_errors: 0,
        },
        encoder: null,
        encoder_kind: "hardware",
        encoder_rebuilds: 1,
        viewer_input_dropped: 0,
      },
    });
    expect(state.diagnostics?.fps.present).toBe(60);
    expect(state.diagnostics?.encoder_kind).toBe("hardware");
  });

  it("poll reconciles state authoritatively", () => {
    let state = initialUiState();
    state = engineReducer(state, { type: "state", machine: "host", state: "Online", session_id: null });
    state = engineReducer(state, { type: "poll", status: poll({ host_state: "Connected", controller_state: "Connected", session_id: "s9" }) });
    expect(state.hostState).toBe("Connected");
    expect(state.sessionId).toBe("s9");
    expect(state.engineStarted).toBe(true);
  });

  it("surfaces engine errors and info lines", () => {
    let state = initialUiState();
    state = engineReducer(state, {
      type: "error",
      event: { code: "transport_error", message: "peer connection failed", hint: "x" },
    });
    expect(state.lastError?.code).toBe("transport_error");
    state = engineReducer(state, { type: "info", message: "quality preset set to high" });
    expect(state.lastInfo).toContain("quality");
  });
  it("clears a signaling error banner when the service answers again", () => {
    let state = initialUiState();
    state = engineReducer(state, {
      type: "error",
      event: { code: "transport_failure", message: "signaling: connect timeout", hint: null },
    });
    expect(state.lastError).not.toBeNull();
    // Still unreachable: the banner stays, liveness tracks the engine.
    state = engineReducer(state, { type: "poll", status: poll({ signaling_online: false }) });
    expect(state.lastError).not.toBeNull();
    expect(state.signalingOnline).toBe(false);
    // Service answers: a signaling-class banner clears itself.
    state = engineReducer(state, { type: "poll", status: poll({ signaling_online: true }) });
    expect(state.lastError).toBeNull();
    expect(state.signalingOnline).toBe(true);
    // Non-signaling errors are never auto-cleared…
    state = engineReducer(state, {
      type: "error",
      event: { code: "transport_failure", message: "data channel error", hint: null },
    });
    state = engineReducer(state, { type: "poll", status: poll({ signaling_online: true }) });
    expect(state.lastError).not.toBeNull();
    // …but manual dismiss always works.
    state = engineReducer(state, { type: "clear-error" });
    expect(state.lastError).toBeNull();
  });

});
