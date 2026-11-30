# cryopod v2 design (Go rewrite)

Date: 2026-11-30. Status: draft for approval.

## Why

People who run many AI coding agent sessions at once (Claude Code, Codex, Gemini CLI, opencode)
run out of RAM. Each idle session holds 150 to 700 MB. They don't want to close sessions they
will need later.

Tools for this exist but are Claude-only and tiny: claude-hibernate (Rust, 0 stars, Oct 2026)
and Hibernaut (Rust, 2 stars, Nov 2026). Nobody owns this space yet. The owner wants cryopod
to be the tool people choose. Other people using it matters more than the owner's own Mac,
though both matter. The owner runs about 20 Claude sessions inside herdr on a 16 GB Mac.

cryopod v0.1 (Python, single file, in this repo) works: manual freeze and thaw, adapters for
four agents, 16 tests, and one live Claude freeze/thaw. v2 is a rewrite in Go that matches the
competitors on safety and convenience, and keeps the edge they don't have: every agent.

## Goals

1. **Sleeps on its own.** A pod freezes itself after N idle minutes (default 30) when every
   safety check passes. No daemon needed: each pod runs its own timer.
2. **Wakes on any key.** In a frozen tab, any key thaws it. The key that woke it is passed on to
   the agent once the agent is ready, so nothing typed is lost.
3. **Never loses anything.** No chat, and no half-typed message (see Safety).
4. **Every agent.** Claude Code, Codex, Gemini CLI, opencode, with the v0.1 adapters ported.
   Adding an agent is one adapter file.
5. **Adopts running sessions.** `cryopod adopt` moves agents already running in herdr or tmux
   panes under cryopod in place, resuming the same chat. Busy ones are skipped.
6. **Easy to install and trust.** `brew install lncch/tap/cryopod`, a curl script, and GitHub
   Release binaries for macOS and Linux, arm64 and amd64. `cryopod setup` adds the shell aliases
   (after asking). `cryopod uninstall` removes them. README with a demo GIF and an honest
   comparison table.
7. **Feels invisible while awake.** No visible typing lag. Colors, mouse, bracketed paste,
   kitty keyboard protocol, inline images and window resize all work as without cryopod.

## Non-goals (v2)

- Windows.
- The chat panel inside VS Code or other editors (Hibernaut does this). Agents run in VS Code's
  terminal still work.
- A menu bar or tray app. Possible later on top of `cryopod list --json`.
- Restarting sessions that leak memory (Hibernaut does this). Possible later.
- A background daemon or start-at-login service.

## Anti-goals (failure even if it technically works)

- Losing a conversation, a pending permission prompt, or unsent typed text.
- Freezing an agent that is working, or one whose background command is still running.
- Typing feels slower, or an agent's screen draws wrong under cryopod.
- Thawing into the wrong conversation (for example two sessions in the same folder).
- A setup step that edits shell files without asking.

## Approaches considered

| | A) Python + PTY | B) Go rewrite + PTY (chosen) | C) Python, no PTY |
|---|---|---|---|
| Install | brew/curl, needs Python | one binary, brew | brew/curl, needs Python |
| Sees keystrokes (unsent text, wake key) | yes | yes | no |
| Time | ~1 day | ~3 to 4 days | ~half a day |

The owner picked **B**. Go over Rust is the builder's call, already made: faster to write,
`github.com/creack/pty` is well proven, and goreleaser builds all four binaries and the brew
formula from one config.

## How it works

### The pod

`cryopod run <agent> [args...]` starts a pod. The user's shell alias makes plain `claude` do this.

```
 keyboard ──> real terminal (raw mode) ──> cryopod pod ──> PTY ──> agent
 screen   <── real terminal            <── cryopod pod <── PTY <── agent
                                             │
                                             ├─ state file + control socket
                                             └─ idle timer, safety checks
```

- The pod puts the real terminal in raw mode, creates a PTY, and starts the agent on it. It
  copies bytes both ways and passes window size changes (SIGWINCH) to the PTY.
- Pass-through, not a pod: when stdin or stdout is not a terminal, or the agent's arguments
  mean a one-shot run (`claude -p`, `claude mcp ...`, `gemini "question"`, `codex exec`), cryopod
  execs the agent directly. v0.1 rules (help parsing per agent version, cached) carry over.
- The pod tracks: time of last key, time of last agent output, and the **unsent line**: bytes
  typed since the last Enter. Enter, Ctrl+C and Ctrl+U clear it. This is best effort; anything
  the pod cannot classify counts as unsent (safe side).

### State and control

- State dir: `$XDG_STATE_HOME/cryopod` or `~/.local/state/cryopod`. One JSON file per pod
  (`pods/<id>.json`) for `list`, and one Unix socket (`pods/<id>.sock`) for commands
  (`freeze`, `thaw`, `status`). Stale files from dead pods are removed by `list`.
- Pod id: short and stable for the pod's life (the pod's PID is fine, as in v0.1).
- Config: `~/.config/cryopod/config.toml`. Keys: `idle_minutes` (default 30, 0 = never auto
  freeze), `wake_on_focus` (default false), and per-agent overrides of both. Env vars override
  the file: `CRYOPOD_IDLE_MINUTES`.

### Freezing

A pod freezes when asked (`cryopod freeze <id>`, `cryopod freeze --idle 3h`) or when its idle
timer fires. Steps:

1. Run the safety checks. If any fails, stay awake and record why (shown in `list`).
2. Find the session id with the agent's adapter. If it is unknown or ambiguous, stay awake.
3. Send SIGTERM to the agent. Wait up to 20 s. If it is still running, stay awake.
4. Restore the real terminal (leave alternate screen, show cursor, reset modes the agent turned
   on: mouse, bracketed paste, kitty keyboard, focus reporting).
5. Draw the frozen screen and set the tab title to `❄ <title>`.

```
   ❄  api refactor   (claude)

   Frozen at Mon 19:02 to free memory (about 412 MB).
   Nothing is lost. The whole conversation is saved.

   Press any key to thaw it.
```

### Safety checks (all must pass for an automatic freeze)

| Check | How |
|---|---|
| Idle for N minutes | no key and no agent output for N minutes; for Claude also the session log mtime |
| Agent not working | Claude: `status` in `~/.claude/sessions/<pid>.json` is `idle`. Others: no output for N minutes |
| No unsent typed text | the pod's unsent line is empty |
| No dialog or permission prompt open | Claude: status is not waiting on the user; others: unsent rule plus output quiet |
| No background command | no shell under the agent running for over 15 s (v0.1 rule); also no subagent processes |
| Not the session running cryopod | the cryopod command is not a descendant of the agent |
| Session id known and unambiguous | adapter result |

Manual `freeze` uses the same checks. `--force` skips the first two only. It never skips unsent
text, background commands, self, or session id.

Builder to investigate for Claude: whether a pending `/loop`, scheduled cron task, or Remote
Control session is visible from outside (pid file fields, `~/.claude` files). Add a check for
each one that is visible. Document the ones that are not.

### Thawing

- Any key in a frozen tab thaws it. That key is held and sent to the new agent after it is
  ready: its first output has gone quiet for 300 ms, or 5 s at most. Keys typed meanwhile are
  queued in order.
- `cryopod thaw <id>` and `cryopod thaw --all` thaw from outside.
- `wake_on_focus = true`: the frozen screen turns on terminal focus reporting and thaws when the
  tab gains focus.
- Thaw runs the adapter's resume command in the pod's folder with the original options kept and
  the first prompt dropped (v0.1 rules: a prompt is never sent twice). If the session had no
  saved messages, it starts fresh.
- `q` on the frozen screen leaves it closed, prints the resume command, and ends the pod.

### Adapters (ported from v0.1)

| Agent | Session id | Resume |
|---|---|---|
| claude | `~/.claude/sessions/<agent pid>.json` (exact) | `claude <opts> --resume <id>` |
| codex | `threads` in the highest `~/.codex/state_*.sqlite`, same cwd, created after start, `source != exec` | `codex resume <id> <opts accepted by resume>` |
| gemini | `~/.gemini/tmp/*/chats/session-*.jsonl` where `.project_root` = cwd, started after start | `gemini <opts> --resume <id>` |
| opencode | `opencode session list --format json`, same directory, created after start | `opencode <opts> -s <id>` |

Respect `CLAUDE_CONFIG_DIR` and `CODEX_HOME`. For codex, gemini and opencode: if more than one
session matches, refuse (ambiguous). Option parsing reads the agent's own `--help`, cached per
binary version (v0.1 `parse_help`, `clean_args`, `positionals` and their tests carry over).

### Adopt

`cryopod adopt [--dry-run]`:

- herdr: list agent panes (`herdr agent list`, `herdr pane process-info`). tmux: list panes
  (`tmux list-panes -a -F ...`) and their foreground processes.
- For each agent process not already under a pod, that passes the safety checks (as seen from
  outside: Claude pid-file status, idle time, no background shells): stop it with SIGTERM, then
  type `cryopod run <agent> <resume command args>` into that pane (`herdr pane run`,
  `tmux send-keys`). Skip and report the rest.
- Plain terminal tabs cannot be typed into from outside: list them with the command to run.
- The owner's existing `~/agent-nap` herdr tool shows the herdr commands that work.

### Commands

```
cryopod run <agent> [args]        start an agent in a pod (the aliases call this)
cryopod list [--json]             pods: id, agent, state, memory, idle, title, why awake
cryopod freeze <id>... | --idle 3h [--dry-run] [--force]
cryopod thaw <id>... | --all
cryopod adopt [--dry-run]
cryopod setup                     add aliases to the shell rc file, after asking; idempotent
cryopod uninstall                 remove them
cryopod alias                     print alias lines (for people who manage rc files themselves)
cryopod version
```

## Testing and release

- Go unit tests: help parsing, option cleaning, each adapter against sample stores (port the
  v0.1 tests).
- PTY end-to-end tests in Go with fake agents (port `tests/fake/claude`): manual freeze, thaw
  by command, thaw by key with the key delivered, auto-freeze after a short idle, refusal with
  unsent text, refusal with a background shell, `q` leaves closed, window resize reaches the
  agent.
- Live tests before release: Claude now. Codex after its quota resets (2026-12-19). Gemini
  needs the owner to sign in. opencode with a free model if one exists. The README states
  exactly which agents were tested live.
- Typing lag check: compare a scripted echo round trip with and without cryopod.
- Release: goreleaser to GitHub Releases, a `lncch/homebrew-tap` formula, and a curl install
  script. Tag the Python version `v0.1.0` first; v2 replaces it on `main` as `v0.2.0`.
- README: demo GIF recorded with `vhs`, install, use, safety rules, how sessions are found,
  what is tested, and a comparison table with claude-hibernate and Hibernaut (facts from their
  READMEs only).

## Left to the builder

- Package layout, PTY and terminal libraries, config parsing library.
- Exact readiness rule for delivering the wake key, within the bounds above.
- Exact reset sequences for the real terminal.
- How the unsent-line tracker treats escape sequences (arrow keys, paste), as long as unknown
  input counts as unsent.

## Decisions after the builder check (2026-11-30)

These are the designer's calls, made after a builder review. The owner can override any of them.

1. **Pending approval prompts.** Claude writes `status` values `idle`, `busy`, `waiting`,
   `blocked` and `shell` (seen in `~/.claude/sessions/*.json` and the 2.1.332 binary). Only
   `idle` passes, so open dialogs block a freeze. Codex, Gemini and opencode expose no such
   signal, so **auto-freeze is off by default for them** (`idle_minutes` default 0 for those
   three). Manual freeze still works. Users can turn auto-freeze on per agent in the config. No
   terminal emulator inside the pod.
2. **Adopt safety.** Adopt reads the pane's screen and needs an empty Claude prompt line. Other
   agents are skipped unless `--include-unverified`.
3. **herdr keeps seeing pods.** Tested: herdr detects an agent behind an extra PTY only when the
   pane's foreground process is named like the agent (`exec -a claude script ... claude` was
   detected with session id and status; plain `script ... claude` was not). So the pod process
   re-executes itself with `argv[0]` set to the agent's name. herdr starts agents by typing into
   the pane's shell, so the alias applies there.
4. **Settings changed inside a session** (`/model`, permission mode, `/add-dir`) are not
   restored on thaw. Startup flags are kept. Documented under Limits in the README.
5. **No Apple Developer ID.** Brew and the curl script avoid Gatekeeper. The README tells
   people who download a release binary in a browser to run `xattr -d com.apple.quarantine`.
   The builder creates `lncch/homebrew-tap` with `gh` and uses `gh auth token` for goreleaser.
6. **If time runs short,** cut in this order: demo GIF, tmux adopt (keep herdr), the opencode
   adapter (ship in v0.2.x). Safety, auto-freeze, any-key thaw and Claude support never get cut.
7. **"Subagent processes"** means agent binaries (claude, codex, gemini, opencode) running
   under the agent. They block a freeze like a background shell. MCP servers, language servers
   and other long-running children do not.

## Owner actions (not the builder's)

- Sign in to Gemini CLI for its live test.
- Approve adding the alias to their own `~/.zshrc`.
- Posting about the launch (Hacker News, Reddit, DEV) is the owner's to do.
