# Live tests

## Claude session-state probes

Run 2026-11-30 against Claude Code 2.1.332 on macOS, in scratch sessions started in tmux
(folder `claude-probe` under the session scratchpad). Each session's own
`~/.claude/sessions/<pid>.json` was compared with an idle baseline, and `~/.claude` plus the
session folder were checked for files that changed.

Idle baseline fields: `pid, sessionId, cwd, startedAt, procStart, version, peerProtocol,
peerFeatures, kind, entrypoint, pidDomain, asksForConvertedSkills, tmux, messagingSocketPath,
name, nameSource, nameSince, status, updatedAt, statusUpdatedAt`. `status` goes `idle` ->
`busy` -> `idle` around a prompt.

| Feature | Visible? | What was seen | Check added |
|---|---|---|---|
| `/loop 30m ...` | No | The pid file keeps the same fields and `status` stays `idle`. The loop lives in memory only. The only new file is `<cwd>/.claude/scheduled_tasks.lock` (holds this session id and pid). It stays after `CronDelete`, so it means "the scheduler ran once", not "a task is pending". | None |
| Scheduled task (`CronCreate`, also with `durable: true`) | No | Same as `/loop`. Claude said it ignores `durable` and keeps every job in memory for the session. No `scheduled_tasks.json` was written. | None |
| Remote Control (`/remote-control`) | Yes | The pid file gains `bridgeSessionId` (for example `session_01...`). `Disconnect this session` removes the field again. No other new file. | `Info.Pinned` with `PinnedWhy`, set when `bridgeSessionId` is non-empty |

Not tested: `claude remote-control` server mode and the `--remote-control` start flag (assumed to
set the same field, not confirmed). A freeze of a session with a pending `/loop` or scheduled task
cannot be detected from files, so those tasks are lost on thaw. That is a known gap.
