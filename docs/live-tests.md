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

`go test -run Lag -v` in `tests/e2e` with the fake agent in echo mode (`FAKE_ECHO=1`):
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

The fake agent is `tests/e2e/testdata/fakeagent`, run with isolated state.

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

## v0.3.0 (Rust)

Run 2026-12-01 on the owner's Mac, Rust build from branch `rust-port` (`cargo build --release`,
1,696,336 B), Go reference `go build .` at the worktree root (v0.2.1, 10,962,338 B). Real Claude
Code 2.1.333, scratch folder `.../scratchpad/live9`, isolated `CRYOPOD_STATE` for every pod, clean
environment (`env -i`) for the terminal runs. Raw outputs and screenshots: `/private/tmp/claude-501/r9/`.

### Mixed versions (fake agent, `tmux -L r9`, isolated state)

Script: `/private/tmp/claude-501/r9/mixed.sh <starter> <driver> <tag>`.

| Direction | Commands run by the driver | Result |
|---|---|---|
| Go v0.2.1 pod, Rust drives | `list`, `list --json`, `freeze 94009 --force` ("frozen, freed about 5 MB"), `thaw 94009` ("thawed"); state went awake, frozen, can freeze | PASS: FAKE_LOG shows first run sid `fed80d8b-...` and the thaw `--resume fed80d8b-...` (same sid) |
| Rust pod, Go drives | same four commands, pod 99727 | PASS: first sid `91d8bdef-...`, thaw `--resume 91d8bdef-...` (same sid); Go `list` and `list --json` showed the Rust pod |

### Footprint (`bench/footprint.sh`, 3 runs, 5 s tick)

| Binary | 20 s runs (KB) | 60 s runs (KB) | 60 s median (gated) | Size | Machine load at run time (`ps -ax \| wc -l`) |
|---|---|---|---|---|---|
| Rust | 2432, 2176, 2480 | 2416, 2448, 2672 | **2448 KB** (gate 3072) PASS | 1,696,336 B | 652 |
| Go v0.2.1 | 11440, 10912, 11616 | 12352, 11680, 12080 | 12080 KB | 10,962,338 B | 678 |

Rust is about 4.9 times smaller in memory per idle pod. (Go read 8.5 MB in the earlier 20 s-only bench; the 60 s steady state is higher.)

### Real Claude Code, tmux (`tmux -L r9live`, 120x30)

Prompt: "reply with only the word: kiwi". Transcript count: python over `~/.claude/projects/*live9/<sid>.jsonl`, plain user messages.

| Check | Evidence | Result |
|---|---|---|
| `freeze --force` | "66501: frozen, freed about 521 MB"; pane showed the frozen screen | PASS |
| Thaw by command | pane redrew Claude with the kiwi turn; `ps`: `claude --resume 9d7fdfe8-...` child of the pod | PASS |
| Freeze again, thaw by key | `send-keys z` thawed it; the `z` is in Claude's input box (`❯ z`); freed 509 MB | PASS |
| Transcript | `9d7fdfe8-....jsonl` plain user messages: 1 (a second pod, `050d70c7`, after auto-freeze and thaw: 1) | PASS |
| Unsent refusal | typed `draft`, no Enter: `66501: skipped, unsent typed text`, exit 1; after Ctrl-U the pod was `awake` | PASS |
| Auto-freeze, `CRYOPOD_IDLE_MINUTES=1 CRYOPOD_TICK=5s` | idle counted up to 1 min, at 04:43:58 the pod read `frozen` (531 MB freed), screen showed the frozen text | PASS |

### herdr detection

`herdr tab create --workspace w3 --cwd <live9> --label cryopod-r9 --no-focus` gave pane `w3:pC6`
(tab `w3:t6F`). After `cryopod run claude` there (isolated state), `herdr agent get w3:pC6` showed
`"agent":"claude"` and `agent_session.value` `1b97547c-8c91-4028-a91e-eed534764cdd`. PASS. Only
tab `w3:t6F` was closed (`herdr tab close w3:t6F`); `herdr tab list` then showed no `cryopod-r9`.

### Terminal.app and Ghostty 1.4

Clean environment, real Claude, folder live9. Screenshots in `/private/tmp/claude-501/r9/shots/`.

| Terminal | Check | Result |
|---|---|---|
| Terminal.app | prompt sent with AppleScript `do script ... in window`; `freeze --force` freed 506 MB, screenshot `terminal-frozen.png` shows the frozen screen (title `❄ live9-90`); thaw by command redrew Claude with the kiwi turn (`terminal-thawed.png`); transcript had 1 plain user message after the thaw | PASS |
| Ghostty 1.4 (separate process, prompt given as an argument) | `freeze --force` succeeded with no typing (the APC reply that broke v0.2.0 did not refuse): freed 512 MB, `ghostty-frozen.png`; thaw by command redrew Claude (`ghostty-thawed.png`); 1 plain user message | PASS |

(First Terminal attempt started in the home folder because of a bug in my script; that pod was
ended and the run repeated in live9.)

### `adopt --dry-run` on the owner's real herdr panes (dry run only)

Verdict lines: 17 herdr panes, all `skipped`: 14 "already under a pod", 2 "the agent is busy",
1 "Remote Control is on (a phone or browser may be attached); run /remote-control and disconnect
first", and one plain tab "not safe now, session id unknown". Nothing was adopted. Full output:
`/private/tmp/claude-501/r9/adopt.out`. PASS (no crash, wording checked by eye, not compared with the Go binary).

### Cleanup

Every pod ended (SIGTERM by pid or tmux kill-server), tmux servers `r9` and `r9live` killed and
their socket files removed, herdr tab closed, Terminal.app quit (it was not running before),
the separate Ghostty process exited with its pod; the owner's Ghostty (pid 4789) was not touched.

### Not tested / limits

- Every live check ran once, on macOS only.
- iTerm2, VS Code terminal, kitty and WezTerm were not run. Linux ran the test suites only (below).
- Key thaw was tested only in tmux. Terminal.app and Ghostty were tested by command thaw only.
- Auto-freeze and the unsent-text refusal were tested only in tmux.
- herdr was checked for detection only: no freeze or thaw under herdr.
- Mixed-version runs used the fake agent, not real Claude.
- In Ghostty nothing was typed, so the unsent check there only shows that the APC reply no longer blocks a freeze.
- `wake_on_focus` was not retested in v0.3.0.

### Linux (Debian 12 container, OrbStack on the owner's Mac, 2026-12-01)

Test suites only; no real agent and no terminal app ran on Linux. Image: `rust:1.99-bookworm`
plus Go 1.24, `lsof`, `python3`; tests run as a normal user, with `docker run --init` (see the
zombie note below).

| Check | Result |
|---|---|
| `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` (gnu and aarch64 musl) | PASS |
| `cargo test`, arm64 gnu | 204 tests, 20 of 20 runs pass after the fixes below |
| e2e, arm64 gnu build | PASS, 2 of 2 |
| e2e, static arm64 musl build (`cargo zigbuild`, as released) | PASS, 40 of 40 (mean 44 s per run) |
| e2e, static amd64 musl build, under x86 emulation | 1 of 2 failed before the lag-test fix below; TestTypingLag alone then 6 of 6 |
| CI's new musl steps (musl-tools, plain `cargo build --target ...-musl`), then e2e | PASS |

Fixed by these runs:

- **The e2e harness did not compile on Linux.** `tests/e2e/procsutil.go` called
  `unix.SysctlRaw` (macOS only) behind a runtime check; it is split into
  `procsutil_darwin.go` and `procsutil_linux.go`, as v0.2.1's `internal/procs` was.
- **TestTypingLag "no READY" (test race, also in v0.2.1).** The reader signalled each byte before
  storing it, so the READY wait could miss the last byte and wait out its 10 s. Proven with a
  50 ms delay between signal and store: 3 of 3 failed with "no READY" at 10.00 s; with the
  store first and the same delay, 3 of 3 passed. Deadline and checks unchanged.
- **ETXTBSY ("Text file busy") in unit tests.** Tests wrote a fake agent script and ran it; a
  child forked by another test thread at that moment held it open for writing. Traced with
  `strace -e trace=execve`: each failing run had exactly one exec failing with ETXTBSY.
  Before: 4 of 10 runs failed. Test executables are now made by a `cp` child process
  (`testutil::copy_exe`, `write_exe`); after: 0 ETXTBSY execs in 20 traced runs.
- **`--help` without a terminal.** `help_runs_in_its_own_session` (new) failed on the old
  process-group version and passes with `setsid`.

Two more test races, fixed with the owner's OK (Linux: 2 of 20 runs failed before, 0 of 20
after):

- `tests/pod.rs` "no pod file": the test checked for the pod file as soon as the agent printed
  READY, but the pod saves it just after it starts the agent (Go did too). It now waits up to
  the usual 10 s.
- `state::tests::dripping_client_is_cut_off_at_the_read_deadline`: "cut off after 991 ms, want
  about 1 s". The server's 1 s starts at accept; the test's clock now starts before `connect`.

`help_timeout_kills_the_grandchild_holding_stdout` failed when its script was killed by the
500 ms timeout before it wrote its pidfile (macOS: 2 of 15 full runs; 1 of 15 on the code before
these changes, 94af104). With the owner's OK, a run that wrote no pid is tried again, at most
3 times; every run that wrote one gets the full check, same limits. After: macOS 20 of 20 and
Linux 20 of 20 full runs pass.

Zombie note: in a container whose process 1 does not reap orphans (for example `su` as
process 1), killed test processes stay zombies, `kill(pid, 0)` still succeeds on them, and 13
leak-guard tests fail. `docker run --init` (or any real init, as on CI) avoids it.

### Evidence files

The files under `/private/tmp` are not kept: a reboot clears them. The output recorded in this
section is the evidence.

Saved under `/private/tmp/claude-501/r9/`: `mix1.out`, `mix2.out`, `fp-rust.out`, `fp-go.out`,
`adopt.out`, `herdr-create.json`, `shots/*.png`. The tmux and herdr command outputs (freeze, thaw,
`ps`, `herdr agent get`, `herdr tab list`) were not saved to files; their evidence is the printed
output recorded in this section.

## v0.4.0 live (macOS, 2026-12-01)

Run by the owner's coordinator session on this Mac, once per agent. The numbers below are the
ones it reported.

- **Hermes:** the pod froze (253 MB freed) and thawed into the same chat (`local-9f21...`).
  cryopod found the session by the folder rule: the lease in
  `~/.hermes/runtime/active_sessions.json` named `20261201_...`, an id with no row in
  `state.db`, so the adapter fell back to the one chat row born in the pod's folder after the
  pod started.
- **Kimi Code:** the pod froze (205 MB freed) and thawed into the same session
  (`session_2c33f8f2...`).
- **Limit:** the key pressed to thaw can be lost for a slow-starting agent. Hermes takes about
  10 s to start; cryopod sends queued keys after 0.3 s of quiet output or after 5 s, which can
  be before Hermes reads its input. The thaw itself works.
- **Not tested live:** Grok Build, Qwen Code, Kilo Code (sample stores only).

## v0.6.1 live (macOS, 2026-12-04)

Brew build v0.6.1, private tmux server (`tmux -L live6`, 130x35), isolated `CRYOPOD_STATE`, one
scratch folder per agent. Each pod: start bare, type "Remember the code word: walrus. Reply with
only the word: ok", `freeze <id> --force`, thaw with the key `z`, then ask "What was the code
word?". Each check ran once.

| Agent | Freed | Thaw command seen in `ps` | Flags kept | Code word after thaw |
|---|---|---|---|---|
| Claude Code 2.1.336 | 396 MB | `claude --resume 7ded176c-...` | yes | `walrus` |
| Codex 0.162.1 (`-m gpt-5.6-luna -c model_reasoning_effort=low`) | 390 MB | `codex resume 01a23da6-... -m gpt-5.6-luna -c model_reasoning_effort=low` | yes | not checked: Codex quota used up until 2026-12-19; the resumed chat showed the first prompt |
| Gemini CLI 0.72.0 (`-m gemini-2.5-flash`, API key, throwaway HOME) | 174 MB | `gemini -m gemini-2.5-flash --resume 4d1a9199-...` | yes | `walrus` |
| opencode 1.18.18 (`-m opencode/deepseek-v4.1-flash-free`) | 449 MB | `opencode -m ... -s ses_dc24...` | yes | `walrus` |

Also checked: with the thaw key `z` still unsent in Claude's input box, `freeze --force` refused
(`skipped, unsent typed text`).

Found and fixed in commit 69d0be4:

- **Codex:** the thaw opened Codex's update menu with "1. Update now" selected; an Enter that
  thaws would run its installer. Fix: `-c check_for_update_on_startup=false` on resume (when
  `codex resume --help` lists `-c`). Checked by hand: Codex with that flag opened straight to its
  prompt.
- **opencode:** the thaw opened its update dialog, which ate the thaw key. Fix:
  `OPENCODE_DISABLE_AUTOUPDATE=1` on a thaw only. Checked by hand: 0 dialogs with it set.
- **Gemini:** a prompt cancelled with Esc before any reply, then a freeze: Gemini deleted the chat
  file as it exited, the thaw printed `Error resuming session: No previous sessions found for this
  project.` and exited with status 42, and the pod ended. A chat with a reply survived. Fix: after
  the freeze, cryopod checks the chat file is still there; if not, the frozen screen says Gemini
  deleted it and a key starts a new chat.

Notes:

- `list` shows memory from the pod's last check, so it can be stale (it read 930 MB for Codex
  just after a turn, while the freeze a few seconds later measured 390 MB; idle agents shrink a
  lot over minutes). The freed figure is measured at the freeze.
- Gemini CLI's Google sign-in now fails for individual accounts ("This client is no longer
  supported for Gemini Code Assist for individuals"); the test used an API key. Gemini's input box
  also drops a typed `?`.
- opencode's default free model and `opencode/deepseek-v4-flash-free` are gone; the test used
  `opencode/deepseek-v4.1-flash-free`.

Not tested: terminal apps other than tmux in this round, auto-freeze, Linux.

### Re-run on the fix build (2026-12-04, release build of 69d0be4)

- **Codex:** freeze, then key thaw. `ps` showed `codex resume 01a23de5-... -m gpt-5.6-luna -c
  model_reasoning_effort=low -c check_for_update_on_startup=false`; no update menu, and the thaw
  key `z` reached the input box. PASS.
- **Gemini:** prompt sent and cancelled with Esc before any reply, then `freeze --force`: the chat
  file was gone after the freeze (2 chat files before, 1 after), the frozen screen read `gemini
  deleted this chat as it closed, so there is nothing to resume.`, the saved resume command was
  `gemini -m gemini-2.5-flash` (no `--resume`), and a key started a new Gemini chat; the pod kept
  running. PASS.
- **opencode:** the first try ran while the Mac's load average was over 200 (parallel builds):
  `opencode session list` took 31 to 40 s, past cryopod's 30 s deadline, so the freeze refused
  with `session id: not found` (that message now says the list timed out, commit 32ace91).
  Re-run later on the release build of 94dfdcc, with the list answering in 2 s: freeze freed
  487 MB, a key thaw ran `opencode -m opencode/deepseek-v4.1-flash-free -s ses_dc16...` with
  `OPENCODE_DISABLE_AUTOUPDATE=1` in its env, no update dialog appeared, and asked for the code
  word it answered `otter`. PASS.

## VS Code terminal (macOS, 2026-12-04)

VS Code 1.149 (xterm.js 6.1), Claude Code 2.1.336, run by hand once in `~/acme-api`.

- **Brew build v0.6.2:** after the terminal had focus once, `freeze <id>` refused with `skipped,
  unsent typed text` while Claude's input box was empty. A `script -r` recording of the
  terminal's input showed why: on every focus-in, xterm.js answers Claude's color-scheme query
  with `ESC [ ? 997 ; 1 n`, and cryopod counted that unknown sequence as typing. So in VS Code a
  pod could never freeze. FAIL.
- **Release build of the fix (v0.6.3):** the same steps. `freeze <id> --min-idle 0s` freed
  348 MB, the frozen screen drew correctly, a click into the terminal kept it frozen, Enter
  thawed it with `claude --resume d98fca3c-...` (same session id), and asked for the word it
  answered `walrus`. PASS.

Not tested: Ghostty, auto-freeze in VS Code.

## herdr under Ghostty (macOS, 2026-12-08)

herdr 0.9.5 (libghostty) inside Ghostty, Claude Code 2.1.339 with `"tui": "fullscreen"`, which
turns on the Kitty keyboard protocol (`CSI > 5 u`).

- **Brew build v0.6.3:** five real sessions with empty input boxes (checked with
  `herdr pane read`) refused with `skipped, unsent typed text`. A `script -r` recording through
  herdr showed Esc arrives as `ESC [ 27 u` and Shift+Tab as `ESC [ 9 ; 2 u`. cryopod counted the
  Kitty Esc as typing, so after one Esc a pod stayed awake until the next sent prompt. FAIL.
- **Release build of the fix:** a pod in herdr got a prompt, then Esc, Ctrl+O, Ctrl+O, Esc. It
  was not flagged, `freeze <id> --min-idle 5s` freed 523 MB, a key thawed it, and asked for the
  code word it answered `walrus`. PASS. (In the home folder Claude asks about folder trust on
  every resume; that prompt is Claude's, not cryopod's.)

Not tested: Shift+Tab is still counted as typing (on purpose, like the legacy `CSI Z`).
