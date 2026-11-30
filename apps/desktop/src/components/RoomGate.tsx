/** The room-word card (ADR-019): the whole window between the account
 * sign-in and the app — nothing can be used until this machine has a room
 * word. The first machine of a room types a new word, every other machine
 * types the same one: machines that share a word see and trust each other.
 * The word goes to the Rust command, which saves it there; it never comes
 * back — the state event that follows (`room_set`) opens the app on the
 * room, which unmounts this card (App). A null state is the quiet
 * "Checking…" card (the first `rooms_state` pull is on its way).
 *
 * The word is a form draft held by this component only, for as long as the
 * attempt needs it: it goes to the Rust command and is never stored,
 * logged, or repeated in an error message. */

import { useState, type FormEvent } from "react";
import { normalizeRoomWord } from "../state/roomWord";
import mark from "../assets/mark.png";
import type { HumanRoomState } from "../types";

export function RoomGate({
  state,
  onJoin,
}: {
  /** Current room state; null while it is not known yet. */
  state: HumanRoomState | null;
  /** Join the room with this word. Rejects on an invalid word — the card
   * shows the reason; the state event that says the word is saved opens
   * the app. */
  onJoin: (word: string) => Promise<void>;
}) {
  const [word, setWord] = useState("");
  /** The rejection of the last submit. */
  const [formError, setFormError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  // The word rule the join modal shares (src/state/roomWord): nothing but
  // space is no word.
  const entered = normalizeRoomWord(word);

  const problemLine = formError ? (
    <p className="form-error" role="alert">
      {formError}
    </p>
  ) : null;

  /** One attempt. The verb stays busy once the word is accepted: the state
   * event that follows opens the app, and a press in between would restart
   * the join. An invalid-word rejection becomes the error line and frees
   * the verb for the next word. */
  const submit = async () => {
    if (!entered || busy) return;
    setBusy(true);
    setFormError(null);
    try {
      await onJoin(entered);
    } catch (err) {
      setFormError(err instanceof Error ? err.message : String(err));
      setBusy(false);
    }
  };

  const onSubmit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    void submit();
  };

  return (
    <main className="gate">
      <div className="gate-card">
        <div className="brand">
          <img className="brand-mark" src={mark} alt="" width="28" height="28" />
          <h1>DeepFlux</h1>
        </div>
        {state === null ? (
          <p className="muted" role="status">
            Checking…
          </p>
        ) : (
          <form noValidate onSubmit={onSubmit}>
            <h2>Join a room</h2>
            <label>
              Room word
              <input
                type="text"
                value={word}
                onChange={(event) => {
                  setWord(event.target.value);
                  setFormError(null);
                }}
                disabled={busy}
                autoComplete="off"
                spellCheck={false}
                aria-invalid={formError ? true : undefined}
                autoFocus
              />
            </label>
            {problemLine}
            <div className="gate-actions">
              <button type="submit" className="primary" disabled={!entered || busy}>
                {busy ? "Entering…" : "Enter the room"}
              </button>
              <p className="hint gate-note">
                The word groups the machines of your account that type it. Remember it: it
                cannot be recovered.
              </p>
            </div>
          </form>
        )}
      </div>
    </main>
  );
}
