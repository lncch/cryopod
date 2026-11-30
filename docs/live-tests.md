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

## Typing lag and live Claude run (Task 9)

Run 2026-11-30, Claude Code 2.1.332, macOS. State dir `live9-state`, private tmux server
(`tmux -L cryopod9`), folder `live9` in the session scratchpad.

### Typing lag

`go test ./internal/e2e/ -run Lag -v` with the fake agent in echo mode (`FAKE_ECHO=1`):
200 single-byte round trips, direct on a PTY and through `cryopod run`.

| Run | Direct median | Through cryopod median | Overhead | Limit |
|---|---|---|---|---|
| 1 | 171.8 us | 221.1 us | 49.3 us | 10 ms |

Result: PASS. These numbers are from one run only.

### Live checks

| # | Check | Result |
|---|---|---|
| 1a | `cryopod run claude 'reply with only the word: pineapple'`; `freeze <id> --force` shows the freeze screen; `thaw <id>`. `ps`: `claude --resume 41721f78-...` child of the pod. Screen shows `pineapple`. | PASS |
| 1b | Freeze again; send one key `z`. The pod thawed (`claude --resume 41721f78-...`), the earlier reply is on screen, and `z` is in Claude's input box. | PASS |
| 1c | Transcript `~/.claude/projects/*live9/41721f78-....jsonl`: exactly 1 user message with string content (`reply with only the word: pineapple`). | PASS |
| 1d | Second pod with `CRYOPOD_IDLE_MINUTES=1 CRYOPOD_TICK=5s`: showed `frozen` in `cryopod list` about 75 s after its reply, with the freeze screen. A key press thawed it (`claude --resume c8ea25bc-...`, reply `mango` on screen). | PASS |
| 2 | Typed `draft` with no Enter, `freeze <id> --force`: `23098: skipped, unsent typed text`, exit 1. `list` shows `awake ... (unsent typed text)`. | PASS |
| 3 | herdr: `herdr tab create --workspace w3 --cwd <live9> --label cryopod-live9 --no-focus` gave pane `w3:pC5`, tab `w3:t6E`. After `pane run " <cryopod> run claude"` and 17 s, `herdr agent get w3:pC5`: `agent: "claude"`, `agent_session: {agent: claude, kind: id, source: herdr:claude, value: bab25687-1920-425c-8a43-e580440e7613}`, `agent_status: "idle"`, `terminal_title: "✳ Claude Code"`. Closed only tab `w3:t6E` with `herdr tab close`. | PASS |
| 4 | `wake_on_focus = true` via `XDG_CONFIG_HOME`, `CRYOPOD_IDLE_MINUTES=1`, tmux `focus-events on`. The pod auto-froze and stayed frozen (checked at ~30 s and ~34 s after the freeze). Injected focus-out (`ESC [ O`) did nothing; injected focus-in (`ESC [ I`) thawed it (`awake`, reply `kiwi` on screen). | PASS (with a limit) |

Limit on check 4: tmux cannot send a real terminal focus change from outside. The focus
events were injected with `send-keys -H`, so the real focus path through a terminal was not
tested. Also, the first `focus-events on` ran before the server existed and failed; it was
set again on the live server before the focus injections. The pod itself froze before that
setting, so "no instant thaw when focus reporting is enabled" was checked from that point
on (frozen for 40 s with focus-events on, before any injected event).

### Transcript recount after all thaws (added after review)

Run after the live sessions ended, read-only, no new Claude sessions: count `type: "user"`
lines whose `message.content` is a string, per session file in `~/.claude/projects/*live9/`.

| Session | Where | Plain user messages | Which |
|---|---|---|---|
| 41721f78 | after freeze, command thaw, freeze, key thaw (`z`), unsent `draft` check | 1 | `reply with only the word: pineapple`. The `z` and `draft` were typed without Enter, so they were never sent. |
| c8ea25bc | auto-freeze pod, thawed by key `x` | 1 | `reply with only the word: mango`. |

Command to reproduce the counts (run 2026-11-30, output below):

```sh
python3 -I -c 'import sys,json
for f in sys.argv[1:]:
    n=0
    for l in open(f):
        d=json.loads(l); m=d.get("message")
        n+=d.get("type")=="user" and isinstance(m,dict) and isinstance(m.get("content"),str)
    print(f.split("/")[-1],n)' ~/.claude/projects/*live9/41721f78-*.jsonl ~/.claude/projects/*live9/c8ea25bc-*.jsonl
```

```
41721f78-d1ae-4d4a-9321-1d9474b09f33.jsonl 1
c8ea25bc-3fcb-48a0-bb2e-e998a0061277.jsonl 1
```

Not recorded: a count taken between each thaw (only the final count per session). Session
bab25687 (herdr pod) and the wake_on_focus pod (kiwi) were not counted.

### Not yet tested live

- A real terminal focus change (only injected focus escape sequences were tested).
- Codex: after 2026-12-19.
- Gemini: needs sign-in.
- opencode.

## Terminal apps

Run 2026-11-30 by the controller on macOS, with cryopod built from v2 `af1fcce`.

### Fake agent

The fake agent is `internal/e2e/testdata/fakeagent`, run with isolated state.

| Terminal | Check | Result |
|---|---|---|
| Terminal.app | `freeze --force` drew the frozen screen, and the tab title was `❄ fake chat` (screenshot). Key thaw: a key was typed into the tab through Terminal's AppleScript `do script`, which sends the text plus Return. The agent restarted with `--resume <same sid>` and received `z\r`. A window resize gave the agent winsize `[42,170]`. After the agent exited, the tab's `stty` showed `icanon isig echo`, so the terminal was restored. | PASS |
| Ghostty 1.4.0 | `freeze` drew the frozen screen, with title `❄ fake chat` (screenshot). Thaw by command restarted the agent with `--resume <same sid>`. After exit, `stty` showed `icanon isig echo`. | PASS |

Key thaw and resize were not tested in Ghostty, because there was no way to send keys to it
from a script here.

### Real Claude Code 2.1.332

Clean environment, scratch folder, no message sent.

| Terminal | Check | Result |
|---|---|---|
| Terminal.app | Claude drew correctly inside the pod (screenshot). `freeze --force` freed 563 MB. Thaw by command redrew Claude correctly. The thaw started a fresh session because no message had been sent, which is expected. | PASS |
| Ghostty 1.4.0, first run | `freeze` refused with "unsent typed text", though nothing had been typed. The captured stdin showed that Ghostty's kitty graphics reply `ESC _ Gi=31;OK ESC \` (an APC string) was counted as typing. Fixed in `af1fcce`, which treats APC, PM and SOS as terminal replies. | FAIL |
| Ghostty 1.4.0, re-run with the fix | `freeze --force` freed 529 MB. Thaw redrew Claude correctly. | PASS |

### Not tested

- VS Code's terminal: computer use was busy in another session.
- iTerm2 and kitty: not installed.
- kitty and WezTerm send the same APC reply as Ghostty, so the fix applies to them. Neither
  was run.
