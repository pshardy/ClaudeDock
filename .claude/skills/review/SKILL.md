---
name: review
description: Get an independent review of the current change from a fresh reviewer agent, then triage each finding and apply the fixes that hold up. Use when the user says /review, or asks for a reviewer agent followed by fixes. Takes an optional target as arguments, such as a file list, a commit range, or a focus area; with no arguments it reviews the uncommitted diff.
---

# Review, then fix

This skill runs in two halves. A separate agent reviews the change without seeing your reasoning, so its read is not anchored on yours. You then judge every finding on the code, fix the ones that are real, and report what you did with each.

## 1. Define the target

1. With no arguments, the target is the uncommitted work: `git diff` plus any untracked files from `git status`. Untracked files do not appear in `git diff`, so name them explicitly.
2. With arguments, use them as the target: a commit range (`git diff <range>`), a list of files, or a focus area to stress.
3. If the target is empty, say so and stop.

## 2. Brief the reviewer

Spawn one `general-purpose` agent with `run_in_background: true`. It has none of this conversation, so the brief is all it knows. Include these items:

1. The commands that show the change, and the names of any untracked files.
2. What the change is meant to do, stated as requirements. Describe the intended behavior, not your design rationale, and do not say which parts you think are correct.
3. The surrounding files worth reading. Name the files, and do not paste their contents.
4. The risk areas specific to this change. In this repo those are usually:
   - which thread runs the code (Tauri's main thread, a command thread, the control-API pipe thread);
   - lock order around `TermManager` and the other managed state;
   - Win32 calls and coordinate spaces (physical pixels, visible rects versus outer rects, per-monitor DPI);
   - every path that shows, hides, or reselects the terminal viewport;
   - the frontend and backend types that mirror each other (`src/types.ts` against the Rust structs).
5. The constraints:
   - Do not edit files.
   - Do not start, stop, or rebuild the app. A release build is usually running and must not be disturbed. `cargo test --lib` in `src-tauri` is allowed.
6. The output format:
   - For each finding: `file:line`, severity (bug, risk, or nit), a concrete failure scenario, a suggested fix, and the reviewer's confidence.
   - A short list of the areas it checked and found sound.
   - A word limit of about 800 words.

Do not repeat the reviewer's work while it runs. Wait for the completion notification.

## 3. Triage every finding

Treat the report as claims to verify, not as instructions. For each finding:

1. Read the cited code yourself and trace the failure scenario.
2. Decide one of these:
   - **Agree**: the scenario happens. Fix it.
   - **Agree, out of scope**: it is real but predates the change or needs a decision from the user. Report it and do not fix it.
   - **Disagree**: the scenario cannot happen, or the cost of the fix outweighs the risk. Give the specific reason, such as the guard or the call order that prevents it.
3. Do not accept a finding because the reviewer sounded sure, and do not reject one to save work.

## 4. Apply the fixes

1. Make the agreed fixes. Add or update unit tests when the fix touches pure logic.
2. Run the checks:
   - `cargo test --lib` and `cargo build` in `src-tauri`, with no new warnings;
   - `npx tsc --noEmit` at the repo root when frontend files changed.
3. When a fix needs the running app to verify, use the debug build only. Stop and relaunch only the process under `target\debug\`. Never touch the one under `target\release\`.
4. Do not commit unless the user asks.

## 5. Report

Lead with the outcome: how many findings there were, how many you fixed, and whether the checks pass. Then give a table with one row per finding:

| Finding | Verdict | What changed or why not |
|---|---|---|

After the table, list anything that still needs a manual test in the running app, as numbered steps.
