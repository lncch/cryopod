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
</p>

![cryopod demo](demo/demo.gif)

An open Claude Code or Codex session holds 150 to 700 MB of memory, even when it sits idle.
cryopod works like sleeping tabs in a browser. It stops an idle agent and frees its memory, and
the tab stays open. Press any key and the agent comes back in the same chat. Nothing is
deleted, because every agent already saves its chat to disk.

It works with 16 coding agents ([list](#supported-agents)) on macOS and Linux. Each pod uses
about 2.4 MB.

## Install

```sh
brew install lncch/tap/cryopod
cryopod audit    # read-only: the agents running now and the memory they hold
cryopod setup
```

`setup` shows the lines it will add to your shell file and asks first. It adds one alias per
agent on your PATH (`alias claude='cryopod run claude'`), so you keep typing `claude`. Only
sessions started this way can be frozen. `cryopod uninstall` removes the lines.

Already have an alias like `alias claude='claude --model opus'`? Change it to
`alias claude='cryopod run claude --model opus'`. `setup` points these out.

No brew? Use `curl -fsSL https://raw.githubusercontent.com/lncch/cryopod/main/install.sh | sh`,
or a binary from [Releases](https://github.com/lncch/cryopod/releases) (macOS needs
`xattr -d com.apple.quarantine ./cryopod` for a browser download).

## Use

Most of the time you do nothing. A pod freezes itself when it has been idle and every safety
check passes. Press any key in the frozen tab to thaw.

```sh
cryopod list                # every pod: agent, state, memory, idle time
cryopod freeze 4821         # freeze one pod (the id comes from `list`)
cryopod freeze --idle 3h    # freeze every pod idle for 3 hours or more
cryopod thaw 4821           # or press any key in the frozen tab
cryopod pause --for 2h      # stop auto-freeze for a while (`resume` turns it back on)
cryopod pin 4821            # keep one pod awake
```

`cryopod help` lists the rest: `status`, `close`, `prune`, `forget`, `config` and `adopt`
(moves agents already running in tmux panes under cryopod).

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
minutes unless you pass `--min-idle 5m` or `--force`.

The key you press to thaw goes to the agent once it is ready. A lone `q` on the frozen screen
leaves it closed and prints the command to reopen the chat.

## Auto-freeze

Auto-freeze is on for Claude only: a pod freezes after 30 minutes idle. Claude writes its state
to disk, so cryopod can tell when it is working or a permission prompt is open. Most other
agents show no such signal, so for them you freeze by hand, or turn auto-freeze on per agent in
`~/.config/cryopod/config.toml`:

```toml
idle_minutes = 30          # claude only; 0 means never auto-freeze
wake_on_focus = false      # true: a frozen tab thaws when it gains terminal focus

[agents.codex]
idle_minutes = 30

[agents.claude]
idle_minutes = 60
```

For an agent whose busy state cryopod cannot read (all but claude, kimi and openhands), "idle"
means no key and no output for that long, so an open permission prompt looks idle. A value
cryopod cannot read makes it ignore the whole file and print why when a pod starts.

## Safety rules

cryopod will not freeze a pod unless all of these pass:

- idle for N minutes, and the agent is not working or waiting on a prompt
- no unsent typed text (anything cryopod cannot read counts as unsent)
- no background command or sub-agent still running
- the session id is known and not ambiguous
- no `/loop` or `/schedule` sent in that session, and Claude Remote Control is off

On thaw, cryopod keeps your startup options (like `--model`) and never sends your first
prompt again.

## Supported agents

| Status | Agents |
|---|---|
| Tested live on macOS | Claude Code, Codex, Gemini CLI, opencode, Hermes, Kimi Code |
| Tested against sample data only | Grok Build, Qwen Code, Kilo Code, Crush, Copilot CLI, Cursor Agent, Goose, Droid, Auggie, OpenHands |

Live means a real session froze, freed its memory and came back in the same chat, in tmux,
Terminal.app or Ghostty, each check run once ([log](docs/live-tests.md)). Not tested yet: iTerm2,
VS Code, kitty and WezTerm, and real agents on Linux (the test suites pass there). Reports
welcome.

How cryopod finds each agent's session id: [docs/sessions.md](docs/sessions.md).

## Limits

- Settings changed inside a session (`/model`, permission mode, `/add-dir`) are not restored
  on thaw. Startup flags are.
- Scheduled tasks Claude creates by itself are not detected, and freezing loses them.
- Thawing restarts the agent, so MCP servers restart too.
- Windows is not supported.
- Two pods of the same agent in one folder usually both refuse to freeze, unless the agent's
  session id is exact (Claude, Grok, Qwen, Copilot). This and other per-agent limits:
  [docs/sessions.md](docs/sessions.md#agent-limits).
- A pod killed without cleanup (`kill -9`, a crash) can leave its file behind, and `list` may
  keep showing it. Clear it with `cryopod forget <id>`, which refuses a live pod.
- If an agent fails within 10 s of a thaw (its chat is gone, or a new version changed its
  resume flag), the pod stays frozen with the agent's message on screen; a key tries again.
  This also catches an agent you quit with an error code right after thawing it: press `q`.
- The key you press to thaw can be lost when the agent starts slowly (Hermes takes about
  10 s). The thaw itself works; press the key again.
- In zsh and bash, a function named like an agent (`goose() { ... }`) must come before the
  cryopod lines in your shell file, or be written `function goose { ... }`.
- **Not supported:** aider and continue (no resume by id), amp (threads live on Amp's
  servers), kiro (store undocumented), and cline: its interactive mode usually runs the agent in
  a shared background hub process, which keeps the session and its memory when the `cline`
  window exits, so freezing would free little and a running turn would go on unseen.

## License

MIT
