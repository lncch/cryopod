# How cryopod finds each session, and its limits

A frozen agent comes back with `--resume <id>` (or the agent's own flag), so cryopod must know
the session id of every pod. A wrong id would thaw you into the wrong chat, so when two
sessions could be the pod's, cryopod refuses to freeze.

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
| crush | `sessions` in the project's `.crush/crush.db` (nearest `.crush` up from the folder) | `crush <opts> -s <id>` |
| copilot | the pod names it: the first start adds `--session-id <new uuid>` | `copilot <opts> --session-id <id>` |
| cursor-agent | `~/.cursor/chats/<md5(folder)>/<id>/meta.json` and `store.db` | `cursor-agent <opts> --resume <id>` |
| goose | `sessions` in `~/.local/share/goose/sessions/sessions.db` (`working_dir`) | `goose session <opts> --resume --session-id <id>` |
| droid | `~/.factory/sessions/<folder>/<id>.jsonl` (born time: the file's birth time) | `droid <opts> --resume <id>` |
| auggie | `~/.augment/sessions-v2/--<git root>--/<id>.jsonl` | `auggie <opts> --session <id>` |
| openhands | `~/.openhands/conversations/<id>/base_state.json` and `events/` | `openhands <opts> --resume <id>` |
| agy | the pod's own log `~/.gemini/antigravity-cli/log/cli-*.log` (first line names its pid; "Streaming conversation <id>"); title from `history.jsonl` | `agy <opts> --conversation <id>` |

On a thaw, codex also gets `-c check_for_update_on_startup=false` and opencode gets
`OPENCODE_DISABLE_AUTOUPDATE=1`: their update screens would otherwise eat the key that thaws
them (codex's opens with "Update now" selected). A first start keeps your own settings.

## Exact and folder-based

Claude, grok and qwen are exact: a file maps the agent's pid to its session. Copilot is exact
too: cryopod picks the new session's id itself and passes it on the first start (not when you
name or resume a session yourself), and freezes only while copilot's in-use lock on that
session belongs to the pod. Hermes and kimi use such a file when it is there and trustworthy
(hermes refuses when its leased session ended, because the chat moved to another one).

For the rest, cryopod takes the session in the pod's folder that started after the pod did.
It refuses to freeze if two match, if another pod in the same folder may own that session, or
if the pod resumed a session by position (`codex resume --last`, `gemini --resume latest`,
`opencode -c`): start it with the session id instead. Crush and auggie keep sessions per
project, so there "folder" means the project, and a pod anywhere in it counts.

## Agents that write a session on the first prompt

Crush, auggie and openhands write a session only after the first prompt. agy does too, but its log names the pod's own process, so cryopod waits for that instead. Until you press Enter
on a line you typed something into (or a key cryopod cannot read, like a keypad Enter), cryopod
takes no new session for the pod; after that, only sessions born after your first key. A
session born before that key is another run's (a script's `crush run`) and is never taken; one
used after it refuses, and so does any new one in an adopted pane. A blank Enter, keys with no
Enter and terminal replies open nothing.

## Chat switches inside one run

Crush, cursor-agent, goose, droid, auggie, openhands and agy can switch chats inside one run
(`/new`, and except for goose `/resume` or `/fork`). cryopod refuses when it sees that: a
second new session, an older session written since the pod started, or a new forked session.
A switch to an older chat that writes nothing to it is not seen; the thaw then reopens the
chat the pod started with.

## Agent limits

- Two running pods of the same agent in the same folder (the same project for crush and
  auggie) usually both refuse to freeze once each has a session. To keep both freezable,
  freeze the first before the second starts its session, or close one. Starting a pod with a
  session id does not help while another pod's newer session is in the folder. Claude, grok,
  qwen and copilot are not affected (their session id is exact). A running pod's session can
  change at any time (`/new`), so cryopod trusts only a frozen pod's session when it decides
  whose a new session is.
- Gemini deletes a chat it judges not resumable when it exits (seen with a cancelled prompt
  that got no reply). cryopod checks after the freeze; the frozen screen then says so, and a
  key starts a new chat.
- cursor-agent: `/resume` inside the agent lists chats of every folder. If you pick a chat from
  another folder, cryopod still sees the chat this folder started with, and a thaw reopens that
  one. Resume another folder's chat from that folder instead.
- Crush, auggie and openhands: once you press Enter on a line you typed into, even if that made
  no session (a slash command, a cancelled prompt), a one-shot run of the same agent in that
  folder afterwards (a script's `crush run`) can be taken as the pod's session while the pod
  has none of its own.
- With auto-freeze on for an agent whose busy state cryopod cannot read (all but claude, kimi
  and openhands), "idle" means no key and no output for that long. An open permission prompt
  looks idle, so the pod can freeze with the prompt open.

## General limits

- Settings changed inside a session (`/model`, permission mode, `/add-dir`) are not restored
  on thaw. Startup flags are.
- Scheduled tasks Claude creates by itself are not detected, and freezing loses them.
- Thawing restarts the agent, so MCP servers restart too.
- Windows is not supported.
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
