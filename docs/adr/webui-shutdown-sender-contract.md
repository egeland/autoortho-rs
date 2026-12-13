# ADR: Web UI Shutdown Watch Sender Must Outlive the Server

**Date:** 2026-12-13 (bug fixed 2026-11-08, PR #511 / cb73c99)
**Status:** Accepted

---

## Context

The headless mount mode's web UI was dead on arrival: the server logged
"Web server received shutdown signal" seconds after start and axum exited.

Root cause: `start_server()` created its `tokio::sync::watch` channel
internally and dropped the sender when the function returned. Dropping the
last sender closes the channel, so the server's
`shutdown_rx.wait_for(|v| *v)` future resolved immediately,
`with_graceful_shutdown` fired, and the server shut itself down — silently,
with only one log line.

## Decision

**The `watch::Sender` for the web UI shutdown signal must outlive the
server task.**

- `start_server()` (no-shutdown variant) keeps an owned `_tx` binding alive
  for the process lifetime.
- `start_server_with_shutdown()` callers (GUI app state, headless `main`)
  hold the sender for as long as the server should run.

The contract is recorded in `src/webui/AGENTS.md` and guarded by the
`test_server_restart_after_shutdown` regression test.

## Consequences

- Any future caller that drops the sender early kills the server instantly
  and near-silently. When wiring a new entry point, hold the sender.
- GUI stop flows signal `true` on the sender instead of dropping it.

## Revisit If

- The web UI moves to a dedicated supervisor task that owns the channel for
  all entry points — then this contract becomes internal to that task.
