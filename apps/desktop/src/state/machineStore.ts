/** This machine's own storage, for how the window looks — a view
 *  preference, not an account setting (the account's settings are the
 *  backend's). Null where it cannot be had (blocked, or gone): to what
 *  keeps a preference here, that is the same as nothing kept. */
export function machineStore(): Storage | null {
  try {
    return window.localStorage;
  } catch {
    return null;
  }
}
