//! End-to-end verification of the hidden usage-refresh session, driving the
//! PRODUCTION code path (`refresh::RefreshManager::refresh_at`) — the same
//! ConPTY, the same drain thread, the same launch line the app uses. Exists
//! because the original feature shipped against a hand-rolled repro that pinned
//! a different portable-pty version and passed while the app wedged; a probe
//! that can drift from production is worse than none.
//!
//! Run manually: `cargo run --example usage_probe`
//!
//! It spends ONE tiny haiku turn of real account quota, runs in a fresh
//! untrusted temp folder (so the trust-prompt path is exercised), and PASSES
//! when the session's status line renders the plan-usage segment (`5h NN%`).
//! That segment is the whole point: it means claude's statusLine command ran
//! with `rate_limits` present — the exact event that, in the app, fires the
//! status-line hook and pushes fresh usage to the strip. Every prior bug (a
//! wedged conhost that never booted, turn-breaking flags, an unaccepted trust
//! prompt) stops that segment from ever appearing, so it is the faithful signal.
//!
//! We observe the segment through the drain's diagnostic tee
//! (CLAUDEDOCK_REFRESH_TEE) rather than a transcript file: a short hidden
//! session leaves no reliably-locatable transcript, but the rendered PTY is
//! ground truth.

use std::io::Read;
use std::time::{Duration, Instant};

fn main() {
    let tee = std::env::temp_dir().join(format!("usage-probe-tee-{}.raw", std::process::id()));
    std::env::set_var("CLAUDEDOCK_REFRESH_TEE", &tee);

    let registry = claudedock_lib::refresh::new_refresh_registry();
    let mgr = claudedock_lib::refresh::RefreshManager::new(registry.clone());

    let cwd = std::env::temp_dir().join(format!("claudedock-usage-probe-{}", std::process::id()));
    println!("[probe] spawning hidden refresh session in {}", cwd.display());
    if let Err(e) = mgr.refresh_at(&cwd) {
        finish(&mgr, &cwd, &tee, Err(format!("spawn error: {e}")));
    }

    // Wait for the status line's plan-usage segment to render in the PTY.
    let start = Instant::now();
    let deadline = Duration::from_secs(90);
    let outcome = loop {
        if let Some(seg) = usage_segment(&tee) {
            break Ok(seg);
        }
        if start.elapsed() > deadline {
            break Err(format!(
                "no `5h NN%` status-line segment within {deadline:?}; the session \
                 never completed a usage-reporting turn"
            ));
        }
        std::thread::sleep(Duration::from_millis(500));
    };
    finish(&mgr, &cwd, &tee, outcome);
}

/// The rendered plan-usage segment (`5h NN%`) if it has appeared in the tee yet.
/// The TUI draws each field separated by cursor moves, so we scan the ANSI-
/// stripped stream for the token rather than a contiguous status line.
fn usage_segment(tee: &std::path::Path) -> Option<String> {
    let mut raw = Vec::new();
    std::fs::File::open(tee).ok()?.read_to_end(&mut raw).ok()?;
    let text = strip_ansi(&raw);
    // e.g. "5h 33%". Find "5h" followed (soon) by "NN%".
    let idx = text.find("5h ")?;
    let rest = &text[idx..(idx + 12).min(text.len())];
    if rest.contains('%') {
        Some(rest.split('%').next().unwrap_or(rest).to_string() + "%")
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
