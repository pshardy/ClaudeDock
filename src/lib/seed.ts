// Seeding a store from a backend command while the backend may still be
// starting.
//
// Tauri creates the windows before the backend's setup code runs, so a page
// can call a command before the state that command reads is registered. Tauri
// then rejects the call. Most lists recover on their own, because the backend
// emits them again on the next change. The terminal list does not: after a
// restart or an upgrade, the dock picks up running terminals during setup, and
// nothing changes again until the user acts. So a seed that the backend
// rejects is retried until it succeeds.

import { invoke } from "@tauri-apps/api/core";

/** Delay between attempts, in milliseconds. */
const RETRY_MS = 250;
/** Attempts before giving up. 40 attempts at 250 ms cover 10 seconds. */
const ATTEMPTS = 40;

/**
 * Calls `command` and passes its result to `apply`, retrying every 250 ms for
 * up to 10 seconds while the call is rejected. Returns a function that stops
 * further attempts, for an effect's cleanup.
 */
export function seedWithRetry<T>(command: string, apply: (value: T) => void): () => void {
  let stopped = false;
  let timer: ReturnType<typeof setTimeout> | undefined;
  const attempt = (left: number) => {
    invoke<T>(command)
      .then((value) => {
        if (!stopped) apply(value);
      })
      .catch(() => {
        if (!stopped && left > 1) timer = setTimeout(() => attempt(left - 1), RETRY_MS);
      });
  };
  attempt(ATTEMPTS);
  return () => {
    stopped = true;
    if (timer !== undefined) clearTimeout(timer);
  };
}
