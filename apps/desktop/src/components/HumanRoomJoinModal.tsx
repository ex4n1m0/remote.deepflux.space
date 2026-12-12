/** Join-a-room modal (ADR-013 D4/P3): the humans-only E2E chat's one user
 * step — type the room word. Every machine of the account that enters the
 * same word lands in the same end-to-end-encrypted room (ADR-019: the word
 * is stretched with the account's key, so another account is another
 * room); the word itself never crosses the network, only hashes of it do. It also moves a machine
 * that is in a room already (ADR-019 "Change room word…"): the typed word
 * is saved in place of the old one. The modal closes on Cancel, and on a
 * successful join — `onJoin` resolving is what closes it (App wraps the
 * verb, per the component-props doctrine: this component only reports), so
 * being in a room never closes it; an invoke-level rejection surfaces
 * inline and leaves it open. */

import { useState } from "react";
import { normalizeRoomWord } from "../state/roomWord";

export function HumanRoomJoinModal({
  onJoin,
  onCancel,
}: {
  /** Join the room with this word. Rejects on an invoke-level failure
   * (empty word / bridge down) — the modal shows the reason inline. */
  onJoin: (word: string) => Promise<void>;
  onCancel: () => void;
}) {
  const [word, setWord] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  // The word rule the room gate shares (src/state/roomWord): nothing but
  // space is no word.
  const entered = normalizeRoomWord(word);

  const submit = async () => {
    if (!entered || busy) return;
    setBusy(true);
    setError(null);
    try {
      await onJoin(entered);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
      setBusy(false);
    }
  };

  return (
    <div className="modal-backdrop" onClick={onCancel}>
      <div
        className="modal human-room-join-modal"
        role="dialog"
        aria-modal="true"
        aria-label="Join a human chat room"
        onClick={(event) => event.stopPropagation()}
      >
        <header className="modal-head">
          <h2>Join a room</h2>
        </header>
        <p className="muted">
          Human chat is end-to-end encrypted — only people in the room can
          read it, never the server and never the assistant. Enter the room
          word; every machine of your account that types it joins this room.
        </p>
        <input
          value={word}
          placeholder="room word"
          aria-label="Room word"
          aria-invalid={error ? true : undefined}
          autoFocus
          onChange={(e) => {
            setWord(e.target.value);
            setError(null);
          }}
          onKeyDown={(e) => {
            if (e.key === "Enter") void submit();
          }}
        />
        {error ? (
          <p className="form-error" role="alert">
            {error}
          </p>
        ) : (
          <p className="hint">
            Machines of your account that type the same word share this room.
          </p>
        )}
        <div className="row">
          <button
            type="button"
            className="primary"
            disabled={!entered || busy}
            onClick={() => void submit()}
          >
            {busy ? "Joining…" : "Join room"}
          </button>
          <button type="button" className="ghost" onClick={onCancel}>
            Cancel
          </button>
        </div>
      </div>
    </div>
  );
}
