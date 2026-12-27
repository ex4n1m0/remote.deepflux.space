/** Agent panel (ADR-005): the always-visible right rail. Shows the chat
 * log (user / agent / tool cards) and the composer — and nothing else until
 * there is something to show (the owner's design, 2026-12-19: no tips, no
 * status chip, and it went by "Agent"; since the same evening it is
 * "Arzak" — the owner's word). ADR-020: no provider setup here or
 * anywhere — the one model key and the model are the account server's; the
 * agent is ready once this machine is signed in. ADR-030: a turn posts
 * everything — the model's thinking, its words while working, and each
 * tool's real input and output — as it happens (the owner's ruling of
 * 2026-12-26: no generic titles). 0.21.0: the head carries the pane's
 * Clear and Stop (the owner: every chat window has both). */
import { useEffect, useRef, useState, type Ref } from "react";
import type { AssistantBinding } from "../hooks/useAssistant";
import { Icon } from "./Icon";
import type { IconName } from "./Icon";

const THIS_SCREEN = "this screen";

/** What a tool call reads as at the head of its card: a line icon and a
 * plain-English verb. The raw tool name is the card's tooltip; its real
 * input and output are the card's body (ADR-030). An unknown tool shows
 * its own name, so nothing is ever hidden. */
export function toolLine(name: string): { icon: IconName; label: string } {
  switch (name) {
    case "local_screenshot":
      return { icon: "eye", label: `Looks at ${THIS_SCREEN}` };
    case "local_click":
      return { icon: "pointer", label: `Clicks on ${THIS_SCREEN}` };
    case "local_drag":
      return { icon: "move", label: `Drags on ${THIS_SCREEN}` };
    case "local_scroll":
      return { icon: "wheel", label: `Scrolls ${THIS_SCREEN}` };
    case "local_type_text":
      return { icon: "keyboard", label: "Types on this machine" };
    case "local_press_key":
      return { icon: "keyboard", label: "Presses a key on this machine" };
    case "local_wait":
      return { icon: "clock", label: "Waits" };
    case "local_move":
      return { icon: "pointer", label: `Moves the pointer on ${THIS_SCREEN}` };
    case "monitors_list":
      return { icon: "monitor", label: "Lists the displays" };
    case "ui_tree":
      return { icon: "list", label: "Reads a window's controls" };
    case "ui_find":
      return { icon: "search", label: "Finds a control in a window" };
    case "ui_press":
      return { icon: "pointer", label: "Presses a control" };
    case "ui_set_text":
      return { icon: "keyboard", label: "Types into a control" };
    case "window_arrange":
      return { icon: "monitor", label: "Moves or resizes a window" };
    case "open":
      return { icon: "link", label: "Opens a file, app or address" };
    case "clipboard_get":
      return { icon: "copy", label: "Reads the clipboard" };
    case "clipboard_set":
      return { icon: "copy", label: "Copies to the clipboard" };
    case "volume":
      return { icon: "sliders", label: "Sets the volume" };
    case "brightness":
      return { icon: "sliders", label: "Sets the brightness" };
    case "display_mode":
      return { icon: "monitor", label: "Changes the display mode" };
    case "screen_warmth":
      return { icon: "sliders", label: "Sets the screen warmth" };
    case "session_state":
      return { icon: "users", label: "Checks who is at this machine" };
    case "system_status":
      return { icon: "list", label: "Checks this machine's status" };
    case "service_list":
      return { icon: "list", label: "Lists services" };
    case "service_start":
      return { icon: "power", label: "Starts a service" };
    case "service_stop":
      return { icon: "power", label: "Stops a service" };
    case "wifi":
      return { icon: "link", label: "Changes the Wi-Fi" };
    case "bluetooth":
      return { icon: "link", label: "Turns Bluetooth on or off" };
    case "web_read":
      return { icon: "link", label: "Reads a web page" };
    case "web_search":
      return { icon: "search", label: "Searches the web" };
    case "chat_send":
      return { icon: "send", label: "Sends a message" };
    case "chat_wait":
      return { icon: "clock", label: "Waits for the other agent's answer" };
    case "chat_read":
      return { icon: "message", label: "Reads the chat" };
    case "fleet_run":
      return { icon: "users", label: "Sends a task to several machines" };
    case "run_shell":
      return { icon: "terminal", label: "Runs a command" };
    case "ssh_run":
      return { icon: "terminal", label: "Runs a command on another machine" };
    case "fs_list":
      return { icon: "file", label: "Lists a folder" };
    case "fs_read":
      return { icon: "file", label: "Reads a file" };
    case "fs_write":
      return { icon: "file", label: "Writes a file" };
    case "fs_delete":
      return { icon: "trash", label: "Deletes a file" };
    case "search":
      return { icon: "search", label: "Searches files" };
    case "ps":
      return { icon: "list", label: "Lists processes" };
    case "kill":
      return { icon: "x", label: "Ends a process" };
    case "windows_list":
      return { icon: "list", label: "Lists open windows" };
    case "window_focus":
      return { icon: "monitor", label: "Brings a window to the front" };
    case "window_minimize":
      return { icon: "monitor", label: "Minimizes a window" };
    case "window_close":
      return { icon: "x", label: "Closes a window" };
    case "app_install":
      return { icon: "download", label: "Installs an app" };
    case "app_uninstall":
      return { icon: "trash", label: "Uninstalls an app" };
    case "app_upgrade":
      return { icon: "refresh", label: "Updates apps" };
    case "app_search":
      return { icon: "search", label: "Searches for an app" };
    case "apps_list":
      return { icon: "list", label: "Lists installed apps" };
    case "download_file":
      return { icon: "download", label: "Downloads a file" };
    case "download_status":
      return { icon: "clock", label: "Checks a download" };
    case "power":
      return { icon: "power", label: "Restarts or shuts down" };
    case "power_cancel":
      return { icon: "power", label: "Cancels the restart" };
    case "schedule":
      return { icon: "clock", label: "Schedules a task" };
    case "ask_the_human":
      return { icon: "users", label: "Asks you" };
    // The rest of what the agent is advertised (`tests/tool-lines.test.ts`
    // holds this switch to the tool list): before, these showed as their
    // raw names.
    case "machines_list":
      return { icon: "users", label: "Lists the account's machines" };
    case "settings_get":
      return { icon: "sliders", label: "Reads this app's settings" };
    case "settings_set":
      return { icon: "sliders", label: "Changes this app's settings" };
    case "windows_update_check":
      return { icon: "refresh", label: "Checks for Windows updates" };
    case "windows_update_install":
      return { icon: "refresh", label: "Installs Windows updates" };
    case "local_task":
      return { icon: "terminal", label: "Runs a maintenance task" };
    case "schedule_list":
      return { icon: "clock", label: "Lists scheduled tasks" };
    case "schedule_remove":
      return { icon: "clock", label: "Removes a scheduled task" };
    case "startup_list":
      return { icon: "list", label: "Lists startup programs" };
    case "startup_toggle":
      return { icon: "power", label: "Turns a startup program on or off" };
    case "download_cancel":
      return { icon: "download", label: "Cancels a download" };
    default:
      return { icon: "tool", label: name.replaceAll("_", " ") };
  }
}

/** The agent pane. `ref` is its element, for what measures the pane (the
 *  divider between it and the chat). */
export function AssistantPanel({ assistant, ref }: { assistant: AssistantBinding; ref?: Ref<HTMLElement> }) {
  const [draft, setDraft] = useState("");
  const logRef = useRef<HTMLDivElement | null>(null);

  // Keep the newest message visible (jsdom: scrollTo is optional).
  useEffect(() => {
    logRef.current?.scrollTo?.({ top: logRef.current.scrollHeight });
  }, [assistant.messages.length]);

  const submit = async () => {
    const text = draft.trim();
    if (!text || assistant.busy) return;
    setDraft("");
    await assistant.send(text);
  };

  // ADR-020: the one model key is the account server's — the agent is ready
  // whenever this machine is signed in. There is nothing to set up here.
  const configured = assistant.status?.configured ?? false;

  return (
    <aside className="assistant" aria-label="Arzak" ref={ref}>
      <header className="assistant-head">
        <span className="assistant-title">Arzak</span>
        {/* 0.21.0 (the owner, 2026-12-26: every chat window has a Clear and
            a Stop). Clear is the conversation's reset — on the Rust side it
            stops a running turn first — and stands here alone (it was the
            composer's ✕). Stop ends the turn that is running, so it can be
            pressed only while one is, and says it is stopping until that
            turn ends. */}
        <div className="row">
          <button
            type="button"
            className="ghost small"
            onClick={() => void assistant.reset()}
            title="Clear the conversation"
          >
            Clear
          </button>
          <button
            type="button"
            className="ghost small"
            disabled={!assistant.busy || assistant.stopping}
            onClick={() => void assistant.stop()}
            title="Stop Arzak's work"
          >
            {assistant.stopping ? "stopping…" : "Stop"}
          </button>
        </div>
      </header>

      {assistant.confirm ? (
        <div className="assistant-confirm" role="alertdialog" aria-label={assistant.confirm.question}>
          <b>{assistant.confirm.question}</b>
          {assistant.confirm.detail ? <p className="muted">{assistant.confirm.detail}</p> : null}
          <div className="row">
            <button
              type="button"
              className="primary small"
              onClick={() => void assistant.answerConfirm(true)}
            >
              Yes
            </button>
            <button
              type="button"
              className="ghost small"
              onClick={() => void assistant.answerConfirm(false)}
            >
              No
            </button>
          </div>
          <p className="muted small">No answer in 5 minutes counts as no.</p>
        </div>
      ) : null}

      {/* Nothing is drawn before the first message: an idle panel is its
       * title and the composer. */}
      <div className="assistant-log" ref={logRef}>
        {assistant.messages.map((m) => {
          if (m.kind === "user") {
            return (
              <div key={m.id} className="msg user">
                {m.content}
              </div>
            );
          }
          if (m.kind === "assistant") {
            return (
              <div key={m.id} className="msg assistant-msg">
                {m.content}
              </div>
            );
          }
          if (m.kind === "thinking") {
            // ADR-030: the model's own chain of thought, posted as it
            // thinks. Muted and italic — Arzak's inner voice, not its
            // answer.
            return (
              <div key={m.id} className="msg thinking-msg">
                {m.text}
              </div>
            );
          }
          if (m.kind === "tool") {
            const line = toolLine(m.name);
            return (
              <div
                key={m.id}
                className="msg tool-msg"
                title={m.name}
                data-tool={m.name}
              >
                <div className="tool-head">
                  <Icon name={line.icon} />
                  <span className="tool-name">{line.label}</span>
                </div>
                {m.args ? <pre className="tool-detail">{m.args}</pre> : null}
                {m.done ? (
                  m.summary ? (
                    <pre className="tool-detail">{m.summary}</pre>
                  ) : m.abandoned ? (
                    <span className="tool-pending">no result — the turn ended</span>
                  ) : null
                ) : (
                  <span className="tool-pending">running…</span>
                )}
              </div>
            );
          }
          return (
            <div key={m.id} className="msg error-msg" role="alert">
              <span className="err-glyph" aria-hidden="true">
                <Icon name="alert" />
              </span>
              <span className="err-body">
                <b>Something went wrong</b>
                {m.message}
              </span>
            </div>
          );
        })}
        {assistant.busy ? (
          <div className="msg assistant-msg pending" aria-live="polite">
            thinking…
          </div>
        ) : null}
      </div>

      <footer className="assistant-compose">
        <textarea
          value={draft}
          placeholder={configured ? "ask anything, or give a task…" : "sign in to your account first"}
          disabled={!configured}
          onChange={(e) => setDraft(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter" && !e.shiftKey) {
              e.preventDefault();
              void submit();
            }
          }}
          aria-label="Message the agent"
        />
        <div className="row compose-actions">
          <button
            type="button"
            className="primary"
            disabled={!draft.trim() || assistant.busy || !configured}
            onClick={() => void submit()}
          >
            <Icon name="send" />
            Send
          </button>
        </div>
      </footer>
    </aside>
  );
}
