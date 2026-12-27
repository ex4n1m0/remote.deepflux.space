/** Agent chat box: YOUR line to the peer machine's agent, and its replies —
 * in its own box, separate from the human chat. (The code's name for it is
 * the assistant; in the window it is the agent, by the owner's word of
 * 2026-12-19.) Since the owner's design of 2026-12-26 it is the RIGHT pane
 * of a machine's view — titled "Arzak on <machine name>", beside the
 * private chat with that machine's person in the center. It is there
 * whenever this machine's room chat is up: the message then travels as a
 * direct message between the two chat nodes (ADR-019 step 3; ADR-020:
 * there is no screen session any more). A message that could not be sent
 * says so under the box, and the text comes back. Give the agent
 * instructions; it executes them ON that machine and answers here.
 *
 * ADR-019 step 4: the box also shows what the OTHER side's agent asked
 * THIS machine's agent, and its answer — said to be the agents', never as
 * a person's message. While this machine waits for their agent's answer to
 * its own ask, the box says so.
 *
 * 0.21.0 (the owner, 2026-12-26: every chat window has a Clear and a
 * Stop): the head carries both. Clear empties THIS box's view, as the
 * group chat's does — the stored history is untouched, a line that arrives
 * afterwards shows, and the person's pane beside it keeps its own lines
 * (the memory is the thread's, kept by machine: useChat). Stop ends the
 * task this window handed that machine (the ask the box is waiting on):
 * taken, it says it is stopping until the thread moves — or STOP_REACH_MS
 * passes, and then one line says that machine did not answer; refused, it
 * says the backend's sentence and never says it is stopping. */
import { useEffect, useRef, useState } from "react";
import type { ChatBinding } from "../hooks/useChat";
import type { ChatLine } from "../ipc";
import { Icon } from "./Icon";

/** Lines that belong to the agent conversation: your instructions
 * ("to-agent"), the peer assistant's replies ("peer-agent"), and — step 4 —
 * their assistant's ask to yours ("peer-agent-ask"), your assistant's answer
 * to it ("agent-answer"), and the line that closes an ask of yours because
 * it never went out ("agent-unsent"). */
const AGENT_SENDERS = new Set([
  "to-agent",
  "peer-agent",
  "peer-agent-ask",
  "agent-answer",
  "agent-unsent",
]);

/** Who a line of the box is from. */
export function agentLineWho(sender: string): string {
  switch (sender) {
    case "to-agent":
      return "you → their agent";
    case "peer-agent-ask":
      return "their agent → your agent";
    case "agent-answer":
      return "your agent → theirs";
    case "agent-unsent":
      return "not sent";
    default:
      return "their agent";
  }
}

/** Whether this machine waits for their assistant's answer (pure): since
 * its last answer — or the line saying an ask of this machine's was not sent
 * — this machine asked again. The assistants' own exchange (their
 * assistant's ask, this machine's answer to it) is neither. */
export function waitingForAnswer(lines: ChatLine[]): boolean {
  for (let i = lines.length - 1; i >= 0; i--) {
    const sender = lines[i].sender;
    if (sender === "to-agent") return true;
    if (sender === "peer-agent" || sender === "agent-unsent") return false;
  }
  return false;
}

/** Said under the box while [`waitingForAnswer`]: an ask can sit a while
 * before it runs on the other machine. */
export const WAITING_ANSWER = "Waiting for their answer…";

export function AgentChat({
  name,
  chat,
}: {
  name: string | null;
  chat: ChatBinding;
}) {
  const [draft, setDraft] = useState("");
  const [error, setError] = useState<string | null>(null);
  const logRef = useRef<HTMLDivElement | null>(null);

  const lines = chat.lines.filter(
    (line) => AGENT_SENDERS.has(line.sender) && !chat.cleared.has(line.id),
  );
  const waiting = waitingForAnswer(chat.lines);
  // 0.21.0: the stop is the thread's (useChat keeps it), so it ends with
  // the wait — their answer, or the line that closes the ask.
  const stopping = chat.stopState === "stopping" && waiting;
  const stopLost = chat.stopLost && waiting;
  const stop = async () => {
    setError(null);
    try {
      await chat.stop();
    } catch (err) {
      // Refused (that machine runs nothing of ours, is on a Deeparzak from
      // before stops…): its sentence is said here, as a line that did not
      // go is — and nothing says it is stopping.
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  useEffect(() => {
    logRef.current?.scrollTo?.({ top: logRef.current.scrollHeight });
  }, [chat.lines.length]);

  const submit = async () => {
    const text = draft.trim();
    if (!text || chat.sending) return;
    setDraft("");
    setError(null);
    try {
      await chat.send(text, true);
    } catch (err) {
      // Not sent (its chat has not joined the room yet, this room's chat
      // is down…): said here, and the text comes back.
      setError(err instanceof Error ? err.message : String(err));
      // Only if nothing newer was typed meanwhile.
      setDraft((current) => current || text);
    }
  };

  return (
    <div className="conversation agent-box" aria-label="Agent on the remote machine">
      <header className="agent-box-head">
        <span className="agent-box-title" title={`Runs on ${name ?? "that machine"} — it executes there and answers here`}>
          <Icon name="bot" />
          {/* The owner's title for the pane (2026-12-26): the machine's own
              Arzak, as the right pane of its view. */}
          {name ? `Arzak on ${name}` : "Arzak"}
        </span>
        <div className="row">
          <button
            type="button"
            className="ghost small"
            onClick={() => chat.clearView(lines)}
            disabled={lines.length === 0}
            title="Clear the messages shown in this pane — new ones still arrive"
          >
            Clear
          </button>
          <button
            type="button"
            className="ghost small"
            onClick={() => void stop()}
            disabled={!waiting || chat.stopState !== "idle"}
            title="Stop the task given to their agent"
          >
            {stopping ? "stopping…" : "Stop"}
          </button>
        </div>
      </header>
      <div className="conversation-log" ref={logRef}>
        {lines.length === 0 ? (
          <p className="muted">
            Tell {name ? `${name}'s agent` : "the agent"} what to do.
          </p>
        ) : (
          lines.map((line) => (
            <div
              key={line.id}
              className={`chat-msg ${
                line.sender.startsWith("peer") ? "incoming" : "outgoing"
              } agent${line.sender === "agent-unsent" ? " unsent" : ""}`}
            >
              <span className="chat-who">{agentLineWho(line.sender)}</span>
              {line.body}
            </div>
          ))
        )}
      </div>
      <div className="conversation-compose">
        <input
          value={draft}
          placeholder={name ? `tell ${name}'s agent what to do…` : "tell the agent what to do…"}
          onChange={(e) => setDraft(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter" && !e.shiftKey) {
              e.preventDefault();
              void submit();
            }
          }}
          aria-label="Instruction for their agent"
        />
        <button
          type="button"
          className="primary"
          disabled={!draft.trim() || chat.sending}
          onClick={() => void submit()}
        >
          <Icon name="send" />
          Send
        </button>
      </div>
      {/* The wait is the thread's, not the view's: a Clear hides the ask,
          and the box still says it waits. */}
      {waiting ? (
        <p className="hint" aria-live="polite">
          {WAITING_ANSWER}
        </p>
      ) : null}
      {/* A stop the backend took that that machine never answered: the word
          "stopping…" went by itself (useChat), and one line says so — until
          the thread moves. */}
      {stopLost ? (
        <p className="hint" role="status">
          {`${name ?? "That machine"} did not answer the stop.`}
        </p>
      ) : null}
      {error ? (
        <p className="hint form-error" role="alert">
          {error}
        </p>
      ) : null}
    </div>
  );
}
