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

Every open Claude Code, Codex, Gemini CLI, opencode, Hermes, Kimi Code, Grok Build, Qwen Code or
Kilo Code session holds 150 to 700 MB, even when idle. cryopod works like sleeping tabs in a browser: it stops an idle agent and frees its
memory, the tab stays open, and any key brings the agent back with the same chat. Nothing is
deleted, because every agent already saves the conversation to disk.

cryopod is written in Rust. An idle pod uses 2.4 MB, against 12 MB for the Go v0.2.1 build
(measured, [docs/live-tests.md](docs/live-tests.md)).

Tested live in Terminal.app, Ghostty and tmux on macOS (herdr: detection only). On Linux the
unit tests and the end-to-end suite pass in a Debian 12 container; no real agent ran there yet.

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
minutes (opening it counts as use) unless you pass `--min-idle` or `--force` (which skips only
the idle and busy checks).

The key you press to thaw is sent to the agent once it is ready. A lone `q` on the frozen
screen leaves it closed and prints the command to reopen the chat.

`cryopod adopt` restarts Claude sessions already running in herdr or tmux panes under cryopod,
with the same chat. It skips any session that is busy or has text in its prompt.

## Auto-freeze

| Agent | Default |
|---|---|
| claude | freezes after 30 minutes idle |
| codex, gemini, opencode, hermes, kimi, grok, qwen, kilo | off |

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
| hermes | `~/.hermes/runtime/active_sessions.json` (pid), checked against `~/.hermes/state.db`; else the folder rule | `hermes <opts> --resume <id>` |
| kimi | `~/.kimi-code/locks/sessions/<id>.lock` held by the pod (pid, during a turn); else `sessions/*/*/state.json` | `kimi <opts> -S <id>` |
| grok | `~/.grok/active_sessions.json` (pid) only | `grok <opts> --resume <id>` |
| qwen | `~/.qwen/sessions/<pid>.json`; else `projects/*/chats/<id>.runtime.json` (pid) | `qwen <opts> --resume <id>` |
| kilo | `kilo session list --format json` | `kilo <opts> -s <id>` |

Claude, grok and qwen are exact: a file maps the agent's pid to its session. Hermes and kimi use
such a file when it is there and trustworthy (hermes refuses when its leased session ended,
because the chat moved to another one). For the rest, cryopod takes the session in the pod's
folder that started after the pod did. It refuses to freeze if two match, if another pod in the same folder may own
that session, or if the pod resumed a session by position (`codex resume --last`,
`gemini --resume latest`, `opencode -c`): start it with the session id instead.

## What is tested

- **Live with Claude Code** (v0.3.0, macOS, each check once): freeze and thaw by command in
  Terminal.app, Ghostty and tmux; thaw by key, auto-freeze and refusal with unsent text in tmux
  only. herdr: detection only (it still sees pods as Claude); no freeze or thaw under herdr.
- **Linux** (Debian 12 container, not live): the unit tests and the end-to-end suite pass, also
  against the static release binaries (arm64: 40 of 40 runs; amd64 under emulation). No real
  agent or terminal app was tested on Linux.
- **Not live yet:** Codex, Gemini CLI, opencode (tested against sample data only), and VS Code,
  iTerm2, kitty and WezTerm terminals. Reports welcome.
- **New in v0.4.0:** Hermes and Kimi Code were tested live on macOS (2026-12-01, once each): a
  pod froze, freed its memory, and thawed into the same chat. Grok Build, Qwen Code and Kilo
  Code are unit-tested against sample stores only.
- **Known limit:** the key you press to thaw can be lost when the agent starts slowly (Hermes
  takes about 10 s). The thaw itself works; press the key again once the agent is up.
- Typing through cryopod adds about 0.05 ms per key.

Details: [docs/live-tests.md](docs/live-tests.md).

## Limits

- Settings changed inside a session (`/model`, permission mode, `/add-dir`) are not restored
  on thaw. Startup flags are.
- Scheduled tasks Claude creates by itself are not detected, and freezing loses them.
- Thawing restarts the agent, so MCP servers restart too.
- Windows is not supported.

## License

MIT
