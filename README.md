# cryopod

Freeze idle AI coding agent sessions to free memory. Thaw them later with the same chat.

If you keep many Claude Code, Codex, Gemini CLI or opencode sessions open, each one holds
150 to 700 MB even when you are not using it. On a 16 GB machine that fills RAM and swap,
and the whole computer slows down. You don't want to close them, because you need them later.

cryopod works like "sleeping tabs" in a browser:

```
 awake                           frozen                            thawed
 ┌───────────────────────┐       ┌──────────────────────────────┐       ┌───────────────────────┐
 │ claude                │freeze │ ❄  my-project   (claude)     │ Enter │ claude --resume <id>  │
 │ uses 400 MB           │──────>│ Press Enter to thaw it.      │──────>│ same chat, same tab   │
 └───────────────────────┘       │ uses ~0 MB                   │       └───────────────────────┘
                                 └──────────────────────────────┘
```

Freezing stops the agent program. Its memory is freed. The terminal tab stays open and shows a
frozen screen. Press Enter, and cryopod starts the agent again with its resume flag, in the same
folder, with the same options. Nothing is deleted: every agent already saves the whole
conversation to disk as it goes.

Works in any terminal: Terminal, iTerm2, Ghostty, kitty, VS Code, tmux, herdr.

## Install

Needs Python 3.9 or newer and macOS or Linux. One file, no dependencies.

```sh
curl -fsSL https://raw.githubusercontent.com/lncch/cryopod/main/cryopod -o ~/.local/bin/cryopod
chmod +x ~/.local/bin/cryopod
```

Then start your agents through cryopod. Add this line to `~/.zshrc` or `~/.bashrc`:

```sh
eval "$(cryopod alias)"
```

It adds one alias for each agent it finds, for example `alias claude='cryopod run claude'`.
You keep typing `claude` as before. Only sessions started this way can be frozen.

## Use

```sh
cryopod list                      # every pod: agent, state, memory, idle time
cryopod freeze 4821               # freeze one pod (the id comes from `list`)
cryopod freeze --idle 3h          # freeze every pod idle for 3 hours or more
cryopod freeze --idle 3h --dry-run
cryopod thaw 4821                 # or press Enter in the frozen tab
cryopod thaw --all
```

```
     ID  AGENT    STATE       MEMORY         IDLE  TITLE / FOLDER
   4821  claude   can freeze   412 MB   5 h 12 min  api refactor
   5133  codex    can freeze   188 MB   2 h 40 min  fix flaky test
   6020  claude   frozen         0 MB       1 h 3 min  landing page
   7311  gemini   awake        240 MB        4 min  docs   (used 4 min ago)

Freezing every 'can freeze' pod frees about 600 MB.
```

In a frozen tab, press Enter to thaw. Type `q` and Enter to leave it closed; cryopod prints the
command that opens the chat again later.

## Safety rules

cryopod will not freeze a pod when:

- the agent is busy (Claude reports this; for others, recent activity counts as busy)
- the session was used in the last 20 minutes (change with `--min-idle 60` or `$CRYOPOD_MIN_IDLE`)
- a background command the agent started is still running
- it is the session running `cryopod` itself
- it cannot tell for sure which saved session belongs to the pod

`--force` skips the first three checks. It never skips the last two.

When thawing, cryopod keeps your options (like `--model`) and drops the first prompt, so a
prompt you started with is never sent a second time.

## How it finds each session

| Agent    | Where the session id comes from                                   | Thaw command               |
|----------|-------------------------------------------------------------------|----------------------------|
| claude   | `~/.claude/sessions/<pid>.json`, written by Claude Code itself     | `claude --resume <id>`     |
| codex    | the `threads` table in `~/.codex/state_*.sqlite`                   | `codex resume <id>`        |
| gemini   | `~/.gemini/tmp/*/chats/session-*.jsonl`                            | `gemini --resume <id>`     |
| opencode | `opencode session list --format json`                              | `opencode -s <id>`         |

Claude is exact: it records which process owns which session. For Codex, Gemini and opencode,
cryopod looks for the session started in the pod's folder after the pod started. If two sessions
match (two agents of the same kind started in the same folder), it refuses to freeze rather
than guess.

Option parsing reads each agent's own `--help` output, so new flags keep working. The parsed
help is cached per agent version in `~/.local/state/cryopod/help/`.

## What is tested

- `python3 -m unittest discover -s tests` runs 16 tests. One of them drives a real pod in a tmux
  terminal with a fake agent: freeze, thaw from the command line, thaw with Enter, and leave
  closed with `q`.
- Claude Code: tested live. Freeze, thaw, and a second freeze all worked; the chat came back
  and the first prompt was not sent again.
- Codex, Gemini CLI and opencode: tested against sample session stores built in the same
  format as the real ones, not yet in a live session. Reports welcome.

## Limits

- Only sessions started through `cryopod run` (the alias) can be frozen.
- If you switch to another conversation inside a Codex, Gemini or opencode session, thaw may
  open the session it found by folder and start time. Claude does not have this problem.
- A flag that takes a list (like Claude's `--allowedTools a b`) followed directly by a prompt
  keeps that prompt as part of the list. Put the prompt first or use `--`.

## License

MIT
