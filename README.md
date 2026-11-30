<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/banner-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="assets/banner-light.png">
    <img alt="cryopod: freeze idle AI coding sessions, thaw them with the same chat" src="assets/banner-dark.png" width="830">
  </picture>
</p>

<p align="center">
  <a href="https://github.com/lncch/cryopod/actions/workflows/test.yml"><img alt="tests" src="https://github.com/lncch/cryopod/actions/workflows/test.yml/badge.svg"></a>
  <a href="https://github.com/lncch/cryopod/releases/latest"><img alt="latest release" src="https://img.shields.io/github/v/release/lncch/cryopod?color=0284c7"></a>
  <a href="#install"><img alt="brew install lncch/tap/cryopod" src="https://img.shields.io/badge/brew-lncch%2Ftap%2Fcryopod-0284c7"></a>
  <img alt="macOS and Linux" src="https://img.shields.io/badge/platform-macOS%20%7C%20Linux-475569">
  <a href="LICENSE"><img alt="MIT license" src="https://img.shields.io/badge/license-MIT-475569"></a>
</p>

# cryopod

Freeze idle AI coding agent sessions to free memory. Thaw them later with the same chat.

![cryopod demo](demo/demo.gif)

If you keep many Claude Code, Codex, Gemini CLI or opencode sessions open, each one holds
150 to 700 MB, even when you are not using it. On a 16 GB machine that fills RAM and swap,
and the whole computer slows down. You don't want to close the sessions, because you need
them later.

cryopod works like "sleeping tabs" in a browser. It stops an idle agent and frees its memory.
The terminal tab stays open. Press any key and the agent comes back with the same chat.
Nothing is deleted: every agent already saves the whole conversation to disk as it goes.

```
 awake                    frozen                                 thawed
 ┌───────────────────┐    ┌───────────────────────────────┐      ┌───────────────────────┐
 │ claude            │    │ ❄  api refactor   (claude)    │ any  │ claude --resume <id>  │
 │ uses 400 MB       │───>│ Frozen at Mon 19:02 to free   │─key─>│ same chat, same tab   │
 │                   │    │ memory (about 412 MB).        │      │                       │
 └───────────────────┘    │ Press any key to thaw it.     │      └───────────────────────┘
                          └───────────────────────────────┘
```

Tested in Terminal.app, Ghostty, tmux and herdr. VS Code's terminal, iTerm2, kitty and WezTerm are not tested yet. macOS and Linux.

## Install

Pick one. Brew and the curl script are available from the first release.

```sh
brew install lncch/tap/cryopod
```

```sh
curl -fsSL https://raw.githubusercontent.com/lncch/cryopod/main/install.sh | sh
```

Or download a binary from the [GitHub Releases](https://github.com/lncch/cryopod/releases)
page. There are builds for macOS and Linux, on arm64 and amd64. If you download one in a
browser on macOS, remove the quarantine mark once:

```sh
xattr -d com.apple.quarantine ./cryopod
```

Brew and the curl script do not need this.

Then run setup. It shows the lines it wants to add to your shell file and asks first.

```sh
cryopod setup
```

It adds one alias per agent found on your PATH, for example `alias claude='cryopod run claude'`.
You keep typing `claude` as before. Only sessions started this way can be frozen.
`cryopod alias` prints the lines if you prefer to edit your shell file yourself.
`cryopod uninstall` removes what `setup` added.

## Upgrading from v0.1

v0.1 was a Python script. v2 does not see its pods.

1. Quit every v0.1 pod first: type `q` then Enter on a frozen one, or exit the agent.
2. If `cryopod list` then shows nothing but `~/.local/state/cryopod/pods/` still has
   `*.json` files from v0.1, delete them. v2 also removes the files of ended pods by itself.
3. Replace any old `cryopod` script on your PATH (`command -v cryopod` shows where it is)
   with the v2 binary.

## Use

Most of the time you do nothing. A pod (the cryopod process around your agent) freezes itself
when it has been idle and every safety check passes. Press any key in the frozen tab to thaw.

```sh
cryopod list                      # every pod: agent, state, memory, idle time
cryopod freeze 4821               # freeze one pod (the id comes from `list`)
cryopod freeze 4821 --min-idle 5m # same, for a pod used in the last 20 minutes
cryopod freeze --idle 3h          # freeze every pod idle for 3 hours or more
cryopod freeze --idle 3h --dry-run
cryopod thaw 4821                 # or press any key in the frozen tab
cryopod thaw --all
cryopod adopt --dry-run           # see which running agents can move under cryopod
cryopod adopt                     # move them (herdr and tmux panes)
```

`cryopod list` looks like this:

```
     ID  AGENT    STATE       MEMORY         IDLE  TITLE / FOLDER
   4821  claude   can freeze  412 MB   5 h 12 min  api refactor
   5133  codex    awake       188 MB       12 min  fix flaky test   (used 12 min ago)
   6020  claude   frozen        0 MB    1 h 3 min  landing page
   7311  gemini   awake       240 MB        4 min  docs   (unsent typed text)

Freezing every 'can freeze' pod frees about 412 MB.
```

`can freeze` means every safety check passes now. An awake pod shows why it must stay awake.
`cryopod freeze <id>` refuses a pod used in the last 20 minutes. Pass `--min-idle 5m` to
lower that limit, or `--force` to skip the idle and busy checks (see Safety rules).

The key you press to thaw is not lost. cryopod holds it and sends it to the agent once the
agent is ready. Keys you type meanwhile are queued in order. Press `q` on the frozen screen to
leave it closed. cryopod then prints the command that opens the chat again. A `q` closes only
on its own: if another key follows within 300 ms, or you typed it before the frozen screen
appeared, it counts as typing and thaws the agent.

`cryopod adopt` stops an agent that is already running in a herdr or tmux pane, then restarts
it under cryopod with the same chat. It only touches a Claude session whose prompt line is
empty and that passes the safety checks. It skips Codex, Gemini and opencode unless you add
`--include-unverified`. Plain terminal tabs cannot be typed into from outside, so it lists the
command to run there.

## Auto-freeze

| Agent | Default |
|---|---|
| claude | freezes after 30 minutes idle |
| codex, gemini, opencode | off |

Claude writes its own state to disk (idle, busy, waiting for you). That is how cryopod knows
a permission prompt or dialog is open. Codex, Gemini and opencode show no such signal, so
cryopod cannot tell "idle" from "waiting for your approval". For them, auto-freeze is off.
Manual `cryopod freeze` still works. Turn it on per agent in `~/.config/cryopod/config.toml`:

```toml
idle_minutes = 30          # claude only; 0 means never auto-freeze
wake_on_focus = false      # true: a frozen tab thaws when it gains terminal focus

[agents.codex]
idle_minutes = 30

[agents.claude]
idle_minutes = 60
```

The env var `CRYOPOD_IDLE_MINUTES` overrides the file for Claude. It never turns auto-freeze on
for Codex, Gemini or opencode: only `[agents.<name>] idle_minutes` does. Your terminal must
report focus changes for `wake_on_focus` to work. In tmux, set `focus-events on`.

## Safety rules

cryopod will not freeze a pod unless all of these pass:

| Check | How |
|---|---|
| Idle for N minutes | no key and no session log write for N minutes. Agent output also counts when the busy state is unknown (Codex, Gemini, opencode). For Claude, output does not count: a spinner is not use |
| Agent not working | Claude: its `status` file says `idle`. Others: no output for N minutes |
| No unsent typed text | cryopod tracks what you typed since the last Enter. Anything it cannot read counts as unsent |
| No dialog or permission prompt open | Claude: status is not waiting on you. Others: the unsent rule plus quiet output |
| No background command | no shell under the agent has run for over 15 seconds. No other agent runs under it |
| Not the session running cryopod | the `cryopod` command is not a child of the agent |
| Session id known and not ambiguous | see "How it finds each session" |
| No `/loop` or `/schedule` | not after you sent `/loop` or `/schedule` in that session (see Limits) |
| Remote Control is off | Claude shows `bridgeSessionId` in its session file while Remote Control is on |

`--force` skips only the idle check and the busy check. It never skips unsent text, background
commands, the self check, the session id check, `/loop`, `/schedule` or Remote Control.

On thaw, cryopod keeps your startup options (like `--model`) and drops the first prompt, so a
prompt you started with is never sent twice.

## How it finds each session

| Agent | Where the session id comes from | Thaw command |
|---|---|---|
| claude | `~/.claude/sessions/<pid>.json`, written by Claude Code itself | `claude <opts> --resume <id>` |
| codex | `threads` table in the newest `~/.codex/state_*.sqlite` | `codex resume <id> <opts>` |
| gemini | `~/.gemini/tmp/*/chats/session-*.jsonl` | `gemini <opts> --resume <id>` |
| opencode | `opencode session list --format json` | `opencode <opts> -s <id>` |

Claude is exact: it records which process owns which session. For Codex, Gemini and opencode,
cryopod looks for the session in the pod's folder that started after the pod did. If two
sessions match, it refuses to freeze rather than guess. After a thaw the pod knows its session
id, so a newer session in the same folder (another pod's) also makes it refuse. `CLAUDE_CONFIG_DIR` and `CODEX_HOME`
are respected.

Option parsing reads each agent's own `--help` output, cached per agent version, so new
flags keep working. One-shot runs (`claude -p`, `codex exec`, `gemini "question"`) and runs
without a terminal skip the pod and run the agent directly.

## herdr

Pods stay visible to herdr. The pod process starts under the agent's name, so herdr still shows
the agent, its session id and its status. This was tested live (see below).

## What is tested

Full notes are in [docs/live-tests.md](docs/live-tests.md).

- Unit tests for help parsing, option cleaning, config and each adapter against sample
  session stores. End-to-end tests drive a real pod on a PTY with a fake agent: manual
  freeze, thaw by command, thaw by key with the key delivered, auto-freeze, refusal with
  unsent text, refusal with a background shell, `q`, and window resize.
- **Claude Code: tested live** (2.1.332, macOS). Each check was one run on one machine. Freeze with `--force`, thaw by command, thaw
  by key, and auto-freeze all worked. The chat came back each time. A transcript recount
  showed the first prompt was sent once, never again. Refusal with unsent text worked.
  Remote Control is detected. A `/loop` or scheduled task is not visible from files.
- **herdr: tested live.** A pod showed up in herdr with the agent name, session id and status.
- **Terminal.app and Ghostty 1.4.0: tested live** (macOS, one run each). With the fake agent:
  the frozen screen and its tab title, thaw with the same session id, and the terminal
  restored after exit. In Terminal.app, a key thaw and a window resize also worked. With
  real Claude Code 2.1.332, freeze freed 563 MB (Terminal.app) and 529 MB (Ghostty), and
  thaw redrew Claude correctly. The first Ghostty run found a bug: its kitty graphics reply
  was counted as typing, so freeze refused. That is fixed, and the re-run passed. Key thaw and
  resize were not tested in Ghostty. VS Code's terminal, iTerm2, kitty and WezTerm were not
  tested.
- **Codex, Gemini, opencode: not tested live.** They are tested against sample session stores
  only. Codex is planned after 2026-12-19. Gemini needs a sign-in. Reports welcome.
- **`wake_on_focus`: the focus change was simulated.** Focus-in and focus-out codes were
  injected through tmux. A real focus change in a real terminal was not tested.
- **Typing lag:** one run, 200 echoed bytes. Median 171.8 us direct and 221.1 us through
  cryopod, so about 49 us extra. The limit in the test is 10 ms. This is one run on one machine.

## Limits

- Settings you change inside a session are not restored on thaw: `/model`, the permission
  mode, `/add-dir`. Startup flags are kept.
- cryopod does not freeze after you send `/loop` or `/schedule` in that session. But
  scheduled tasks that Claude creates by itself are not detected, and a `/loop` typed with
  Tab completion or from history may not be detected. Freezing then loses those tasks.
- For Codex, Gemini and opencode, cryopod finds the session by folder and start time. If two
  match, it refuses. If you switch to another chat inside the session, thaw may open the one
  it found.
- Auto-freeze is off by default for Codex, Gemini and opencode (see above).
- Waking restarts the agent, so MCP servers restart and in-memory state they hold is gone.
- A flag that takes a list (like Claude's `--allowedTools a b`) followed by a prompt keeps the
  prompt as part of the list. Put the prompt first or use `--`.
- Only sessions started through `cryopod run` (the alias) can be frozen.
- Windows is not supported.

## Compared with similar tools

Facts below come from each project's own README. Check them for newer changes.

| | cryopod | [claude-hibernate](https://github.com/novarii/claude-hibernate) | [Hibernaut](https://github.com/abdulhaseeb7603/hibernaut) |
|---|---|---|---|
| Agents | Claude Code, Codex, Gemini CLI, opencode | Claude Code, pi | Claude Code |
| Language | Go | Rust | Rust |
| Platforms | macOS, Linux | macOS, Linux | Windows, macOS, Linux |
| Idle default | 30 min for Claude. Off for the others | 30 min | 10 min |
| Wake trigger | any key, the command, or terminal focus (opt in) | any key | focus the tab, type, or send a message |
| Adopt running sessions | `adopt`: herdr and tmux panes | `migrate`: herdr | `adopt`: terminals on Windows. Editor chats move in on their own |
| Unsent typed text | blocks the freeze | kept and restored on wake (needs a Claude Code mod) | blocks sleep in a terminal |
| Pending `/loop` or cron | not detected for tasks Claude makes. See Limits | blocks sleep | blocks sleep |
| Remote Control | blocks the freeze | blocks sleep | not stated |
| Tested | Claude Code live, one run each, one machine. Other agents not live | CI badge, no tested versions stated | Claude Code 2.1.301 to 2.1.311, e2e tests in CI (per its README) |

What they do that cryopod does not:

- **Hibernaut:** Windows, the chat panel in VS Code and similar editors, a tray icon, restart of
  sessions that leak memory, cleanup of leftover Claude processes, and waking on focus by default.
- **claude-hibernate:** keeps unsent text across a sleep, restores the permission mode and
  `/add-dir` on wake, compacts big chats while asleep, `exclude_dirs`, and a herdr plugin.

What cryopod does that they do not: it covers Codex, Gemini CLI and opencode, not only Claude.

## License

MIT
