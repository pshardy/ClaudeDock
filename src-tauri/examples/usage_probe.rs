//! End-to-end verification of the hidden usage-refresh session, driving the
//! PRODUCTION code path (`refresh::RefreshManager::refresh_at`) — the same
//! ConPTY, the same drain thread, the same launch line and the same `/usage`
//! cycle the app uses. Exists because the original feature shipped against a
//! hand-rolled repro that pinned a different portable-pty version and passed
//! while the app wedged; a probe that can drift from production is worse than
//! none.
//!
//! Run manually: `cargo run --example usage_probe`
//!
//! It spends **no account quota** — the refresh asks the model nothing, it types
//! the `/usage` slash command (see `refresh::run_usage_cycle`). It runs in a
//! fresh untrusted temp folder, so the trust-prompt path is exercised, and
//! PASSES when the session's status line renders the plan-usage segment
//! (`5h NN%`). That segment is the whole point: it means claude's statusLine
//! command ran with `rate_limits` present — the exact event that, in the app,
//! fires the status-line hook and pushes fresh usage to the strip. Every failure
//! mode (a wedged conhost that never booted, a session-breaking flag, an
//! unaccepted trust prompt, a `/usage` typed before the TUI was ready, a dialog
//! left open) stops that segment from ever appearing, so it is the faithful
//! signal.
//!
//! We observe the segment through the drain's diagnostic tee
//! (CLAUDEDOCK_REFRESH_TEE) rather than a transcript file: a short hidden
//! session leaves no reliably-locatable transcript, but the rendered PTY is
//! ground truth.
//!
//! One difference from the app, and it is deliberate: there is no watcher here,
//! so nothing ever calls `confirm_usage`. The cycle worker therefore never sees
//! its success signal and retries until its attempts run out, even though the
//! reading did land. That costs nothing, and the probe passes on the rendered
//! segment as soon as the first attempt closes the dialog.

use std::io::Read;
use std::time::{Duration, Instant};

fn main() {
    let tee = std::env::temp_dir().join(format!("usage-probe-tee-{}.raw", std::process::id()));
    std::env::set_var("CLAUDEDOCK_REFRESH_TEE", &tee);

    let registry = claudedock_lib::refresh::new_refresh_registry();
    let mgr = claudedock_lib::refresh::RefreshManager::new(registry.clone());

    let cwd = std::env::temp_dir().join(format!("claudedock-usage-probe-{}", std::process::id()));

    // Press 1: cold start. Spawns the session, waits for the TUI, runs /usage.
    println!("[probe] press 1 — cold start in {}", cwd.display());
    if let Err(e) = mgr.refresh_at(&cwd) {
        finish(&mgr, &cwd, &tee, Err(format!("spawn error: {e}")));
    }
    let cold = match wait_for_segment(&tee, 0, Duration::from_secs(90)) {
        Ok(hit) => hit,
        Err(why) => finish(&mgr, &cwd, &tee, Err(format!("cold start: {why}"))),
    };
    println!("[probe] press 1 reported {} at byte {}", cold.segment, cold.at);
    let first_id = match mgr.live_session_id() {
        Some(id) => id,
        None => finish(&mgr, &cwd, &tee, Err("no live session after press 1".into())),
    };

    // Stand in for the watcher. In the app, a status-line report carrying
    // `rate_limits` reaches the actor, which calls `confirm_usage`; that is how
    // the cycle worker learns it succeeded and stops retrying. There is no
    // watcher here, so without this the cold worker keeps retrying and its
    // `cycling` flag would debounce press 2 into doing nothing — a false pass.
    claudedock_lib::refresh::confirm_usage(&registry, Some(&first_id));
    // The worker polls every 200ms; give it room to see the confirmation and exit.
    std::thread::sleep(Duration::from_secs(3));

    // Press 2: warm. Must REUSE the same session (no second spawn) and report
    // again — the path the button actually takes most of the time, and the one
    // that used to spend a turn's quota on every press. The cold worker has
    // finished, so any new segment can only come from this press.
    println!("[probe] press 2 — warm reuse");
    if let Err(e) = mgr.refresh_at(&cwd) {
        finish(&mgr, &cwd, &tee, Err(format!("warm press error: {e}")));
    }
    // Only a segment rendered AFTER the cold one counts; the tee still holds the
    // first.
    let warm = match wait_for_segment(&tee, cold.at + 1, Duration::from_secs(60)) {
        Ok(hit) => hit,
        Err(why) => finish(&mgr, &cwd, &tee, Err(format!("warm press: {why}"))),
    };
    println!("[probe] press 2 reported {} at byte {}", warm.segment, warm.at);
    claudedock_lib::refresh::confirm_usage(&registry, Some(&first_id));

    // The session must not have joined Remote Control. `--settings` turns it off
    // for this session alone; without that the boot output carries `/rc` and
    // "connecting", and the session shows up among the user's remote sessions.
    if let Some(marker) = remote_control_marker(&tee) {
        finish(
            &mgr,
            &cwd,
            &tee,
            Err(format!("the hidden session joined Remote Control (saw {marker:?})")),
        );
    }

    let second_id = mgr.live_session_id();
    if second_id.as_deref() != Some(first_id.as_str()) {
        finish(
            &mgr,
            &cwd,
            &tee,
            Err(format!(
                "the warm press did not reuse the session: {first_id} -> {second_id:?}"
            )),
        );
    }
    finish(
        &mgr,
        &cwd,
        &tee,
        Ok(format!("cold {} then warm {}", cold.segment, warm.segment)),
    )
}

/// The first Remote Control marker in the tee, if the session joined it. Both
/// tokens are rendered by the TUI's own remote-control line, and neither appears
/// in a session that has it disabled.
fn remote_control_marker(tee: &std::path::Path) -> Option<&'static str> {
    let mut raw = Vec::new();
    std::fs::File::open(tee).ok()?.read_to_end(&mut raw).ok()?;
    let text = strip_ansi(&raw);
    ["/rc", "Remote Control"]
        .into_iter()
        .find(|n| text.contains(n))
}

/// A rendered plan-usage segment and where it starts in the ANSI-stripped tee.
struct Hit {
    segment: String,
    at: usize,
}

/// Wait for a plan-usage segment at or after `from` in the tee.
fn wait_for_segment(
    tee: &std::path::Path,
    from: usize,
    deadline: Duration,
) -> Result<Hit, String> {
    let start = Instant::now();
    loop {
        if let Some(hit) = usage_segment(tee, from) {
            return Ok(hit);
        }
        if start.elapsed() > deadline {
            return Err(format!(
                "no `5h NN%` status-line segment within {deadline:?}; the session                  never completed a /usage cycle"
            ));
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// The first plan-usage segment (`5h NN%`) at or after `from` in the tee, if one
/// has appeared. The TUI draws each field separated by cursor moves, so we scan
/// the ANSI-stripped stream for the token rather than a contiguous status line.
fn usage_segment(tee: &std::path::Path, from: usize) -> Option<Hit> {
    let mut raw = Vec::new();
    std::fs::File::open(tee).ok()?.read_to_end(&mut raw).ok()?;
    let text = strip_ansi(&raw);
    if from >= text.len() {
        return None;
    }
    // e.g. "5h 33%". Find "5h" followed (soon) by "NN%".
    let idx = from + text[from..].find("5h ")?;
    let rest = &text[idx..(idx + 12).min(text.len())];
    if rest.contains('%') {
        Some(Hit {
            segment: rest.split('%').next().unwrap_or(rest).to_string() + "%",
            at: idx,
        })
    } else {
        None
    }
}

fn strip_ansi(raw: &[u8]) -> String {
    let s = String::from_utf8_lossy(raw);
    let mut out = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.peek() {
                Some('[') => {
                    chars.next();
                    while let Some(&n) = chars.peek() {
                        chars.next();
                        if n.is_ascii_alphabetic() {
                            break;
                        }
                    }
                }
                Some(']') => {
                    for n in chars.by_ref() {
                        if n == '\x07' {
                            break;
                        }
                    }
                }
                _ => {
                    chars.next();
                }
            }
        } else if c == '\r' || !c.is_control() {
            out.push(c);
        }
    }
    out
}

/// Tear down (dropping the manager kills the shell + claude), clean the temp
/// artifacts, print the verdict, and exit.
fn finish(
    mgr: &claudedock_lib::refresh::RefreshManager,
    cwd: &std::path::Path,
    tee: &std::path::Path,
    outcome: Result<String, String>,
) -> ! {
    mgr.shutdown();
    let _ = std::fs::remove_dir_all(cwd);
    let _ = std::fs::remove_file(tee);
    match outcome {
        Ok(seg) => {
            println!("RESULT: PASS — status line reported plan usage ({seg})");
            std::process::exit(0);
        }
        Err(why) => {
            println!("RESULT: FAIL — {why}");
            std::process::exit(1);
        }
    }
}
