/** The account sign-in card (ADR-019): the whole window until the sign-in
 * succeeds — nothing else can be used before it. The user types the
 * account's user name and password; the machine then joins the account by
 * itself, and the state event that follows opens the app (App unmounts
 * this card). "Create account" turns the same card into account creation.
 * When the computer is in ANOTHER account (`confirm_move`) the card names
 * that account and offers the move; Cancel returns to the form. A null
 * state is the quiet "Checking…" card (the first `swarm_status` pull is on
 * its way).
 *
 * Creating an account says the account server's password rule under the
 * field. The server alone judges the password — nothing is checked here —
 * and its sentence comes back as the error line. Signing in says nothing
 * about a rule: an account made before it keeps its password.
 *
 * The password is a form draft held by this component only, for as long as
 * the attempt needs it: it goes to the Rust command and is never stored,
 * logged, or repeated in an error message. */

import { useEffect, useState, type ChangeEvent, type FormEvent } from "react";
import { signInProblem } from "../state/swarm";
import mark from "../assets/mark.png";
import type { SwarmState } from "../types";

/** The account server's password rule in one sentence. The rule itself is
 *  the server's (apps/tracker/lib/password-policy.ts, in the tracker repo). */
const PASSWORD_RULE_TEXT =
  "At least 12 characters, and not your user name — three or four unrelated words, or a long random one.";

export function AccountGate({
  state,
  onSignIn,
  onSignUp,
}: {
  /** Current swarm state; null while it is not known yet. */
  state: SwarmState | null;
  onSignIn: (userName: string, password: string, moveOther?: boolean) => Promise<void>;
  onSignUp: (userName: string, password: string, displayName: string) => Promise<void>;
}) {
  const [creating, setCreating] = useState(false);
  const [userName, setUserName] = useState("");
  const [password, setPassword] = useState("");
  const [name, setName] = useState("");
  /** The invalid-field message of the last submit. */
  const [formError, setFormError] = useState<string | null>(null);
  /** The user backed out of a `confirm_move` prompt. The state stays
   * confirm_move until the next attempt, so the form shows meanwhile. */
  const [moveDismissed, setMoveDismissed] = useState(false);

  const status = state?.status;
  const busy = status === "signing_in";
  // A new state is a new attempt: a prompt the user cancelled returns only
  // when the tracker asks again.
  useEffect(() => {
    setMoveDismissed(false);
  }, [status]);

  const move = state?.status === "confirm_move" && !moveDismissed ? state : null;
  // The state's own sentence (a failed attempt, a session that ran out)
  // or the last submit's rejection.
  const problem = formError ?? signInProblem(state);
  const problemLine = problem ? (
    <p className="form-error" role="alert">
      {problem}
    </p>
  ) : null;

  /** One attempt; an invalid-field rejection becomes the error line. */
  const attempt = async (action: () => Promise<void>) => {
    setFormError(null);
    try {
      await action();
    } catch (err) {
      setFormError(err instanceof Error ? err.message : String(err));
    }
  };

  const edit = (set: (value: string) => void) => (event: ChangeEvent<HTMLInputElement>) => {
    set(event.target.value);
    setFormError(null);
  };

  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (busy) return;
    void attempt(() =>
      creating
        ? onSignUp(userName.trim(), password, name.trim())
        : onSignIn(userName.trim(), password, false),
    );
  };

  return (
    <main className="gate">
      <div className="gate-card">
        <div className="brand">
          <img className="brand-mark" src={mark} alt="" width="50" height="28" />
          <h1>Deeparzak</h1>
        </div>
        {state === null ? (
          <p className="muted" role="status">
            Checking…
          </p>
        ) : move ? (
          <>
            <p>
              This computer is in the account <strong>{move.owner}</strong>.
            </p>
            <div className="row">
              <button
                type="button"
                className="primary"
                onClick={() => void attempt(() => onSignIn(userName.trim(), password, true))}
              >
                Move it to {userName.trim()}
              </button>
              <button
                type="button"
                className="ghost"
                autoFocus
                onClick={() => {
                  setMoveDismissed(true);
                  setPassword("");
                }}
              >
                Cancel
              </button>
            </div>
            {problemLine}
          </>
        ) : (
          <form noValidate onSubmit={submit}>
            <h2>{creating ? "Create account" : "Sign in"}</h2>
            {creating ? (
              <label>
                Name
                <input
                  value={name}
                  onChange={edit(setName)}
                  disabled={busy}
                  autoComplete="name"
                />
              </label>
            ) : null}
            <label>
              User name
              <input
                type="text"
                value={userName}
                onChange={edit(setUserName)}
                disabled={busy}
                autoComplete="username"
                spellCheck={false}
                autoFocus
              />
            </label>
            <label>
              Password
              <input
                type="password"
                value={password}
                onChange={edit(setPassword)}
                disabled={busy}
                autoComplete={creating ? "new-password" : "current-password"}
                aria-describedby={creating ? "gate-password-rule" : undefined}
              />
            </label>
            {creating ? (
              <p className="hint" id="gate-password-rule">
                {PASSWORD_RULE_TEXT}
              </p>
            ) : null}
            {problemLine}
            <div className="gate-actions">
              <button type="submit" className="primary" disabled={busy}>
                {busy ? "Signing in…" : creating ? "Create account and sign in" : "Sign in"}
              </button>
              <button
                type="button"
                className="link"
                onClick={() => {
                  setCreating((current) => !current);
                  setFormError(null);
                }}
              >
                {creating ? "Sign in instead" : "Create account"}
              </button>
            </div>
          </form>
        )}
      </div>
    </main>
  );
}
