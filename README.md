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

![cryopod demo](demo/demo.gif)

Every open Claude Code, Codex, Gemini CLI or opencode session holds 150 to 700 MB, even when
idle. cryopod works like sleeping tabs in a browser: it stops an idle agent and frees its
memory, the tab stays open, and any key brings the agent back with the same chat. Nothing is
deleted, because every agent already saves the conversation to disk.

Tested in Terminal.app, Ghostty, tmux and herdr, on macOS. Linux builds are tested in CI.

## Install

```sh
brew install lncch/tap/cryopod
cryopod setup
```

`setup` shows the lines it will add to your shell file and asks first. It adds one alias per
agent on your PATH (`alias claude='cryopod run claude'`), so you keep typing `claude`.
Only sessions started this way can be frozen. `cryopod uninstall` removes the lines.

No brew? Use `curl -fsSL https://raw.githubusercontent.com/lncch/cryopod/main/install.sh | sh`,
or a binary from [Releases](https://github.com/lncch/cryopod/releases) (macOS needs
`xattr -d com.apple.quarantine ./cryopod` for a browser download).

## Use

Most of the time you do nothing. A pod freezes itself when it has been idle and every safety
check passes. Press any key in the frozen tab to thaw.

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

An awake pod shows why it must stay awake. `freeze <id>` refuses a pod used in the last 20
minutes unless you pass `--min-idle` or `--force` (which skips only the idle and busy checks).

The key you press to thaw is sent to the agent once it is ready. A lone `q` on the frozen
screen leaves it closed and prints the command to reopen the chat.

`cryopod adopt` restarts Claude sessions already running in herdr or tmux panes under cryopod,
with the same chat. It skips any session that is busy or has text in its prompt.

## Auto-freeze

| Agent | Default |
|---|---|
| claude | freezes after 30 minutes idle |
| codex, gemini, opencode | off |

Claude writes its state to disk, so cryopod can tell when a permission prompt is open. The
others show no such signal, so auto-freeze is off for them (manual `freeze` still works).
Turn it on per agent in `~/.config/cryopod/config.toml`:

```toml
idle_minutes = 30          # claude only; 0 means never auto-freeze
wake_on_focus = false      # true: a frozen tab thaws when it gains terminal focus

[agents.codex]
idle_minutes = 30

[agents.claude]
idle_minutes = 60
```

`CRYOPOD_IDLE_MINUTES` overrides the file for Claude only.

## Safety rules

cryopod will not freeze a pod unless all of these pass:

- idle for N minutes, and the agent is not working or waiting on a prompt
- no unsent typed text (anything cryopod cannot read counts as unsent)
- no background command or sub-agent still running
- the session id is known and not ambiguous
- no `/loop` or `/schedule` sent in that session, and Claude Remote Control is off

On thaw, cryopod keeps your startup options (like `--model`) and never sends your first
prompt again.

## How it finds each session

| Agent | Where the session id comes from | Thaw command |
|---|---|---|
| claude | `~/.claude/sessions/<pid>.json`, written by Claude Code itself | `claude <opts> --resume <id>` |
| codex | `threads` table in the newest `~/.codex/state_*.sqlite` | `codex resume <id> <opts>` |
| gemini | `~/.gemini/tmp/*/chats/session-*.jsonl` | `gemini <opts> --resume <id>` |
| opencode | `opencode session list --format json` | `opencode <opts> -s <id>` |

Claude is exact. For the others, cryopod takes the session in the pod's folder that started
after the pod did, and refuses to freeze if two match.

## What is tested

- **Live with Claude Code** in Terminal.app, Ghostty, tmux and herdr: freeze, thaw by command
  and by key, auto-freeze, and refusal with unsent text. herdr still sees pods as Claude.
- **Not live yet:** Codex, Gemini CLI, opencode (tested against sample data only), and VS Code,
  iTerm2, kitty and WezTerm terminals. Reports welcome.
- Typing through cryopod adds about 0.05 ms per key.

Details: [docs/live-tests.md](docs/live-tests.md).

## Limits

- Settings changed inside a session (`/model`, permission mode, `/add-dir`) are not restored
  on thaw. Startup flags are.
- Scheduled tasks Claude creates by itself are not detected, and freezing loses them.
- Thawing restarts the agent, so MCP servers restart too.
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

Hibernaut also covers Windows and VS Code's chat panel. claude-hibernate keeps unsent text and
the permission mode across a sleep. cryopod is the one that covers Codex, Gemini CLI and
opencode.

## License

MIT
