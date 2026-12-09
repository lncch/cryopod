# Windows port, stage 1

Goal: `cryopod` builds and runs natively on Windows 10 1809+ / Windows 11 (x86_64-pc-windows-msvc).
A pod runs an agent (Claude Code first) on a ConPTY, proxies keys and output, freezes it when idle
(the agent process tree is killed, memory freed) and thaws it on a key with the same chat.
`cryopod list`, `status`, `freeze`, `thaw`, `close`, `audit` work. macOS and Linux behave exactly
as before: no change to their code paths, every existing test still passes on the Mac.

## Rules

- Branch `windows` in ~/cryopod. Do not commit; the supervisor reviews and commits.
- Keep every `unsafe` block in `src/sys.rs` (or a new `src/sys/` module), each with a `// SAFETY:` comment, as now.
- Unix code stays as it is. Split by `#[cfg(unix)]` / `#[cfg(windows)]`, not by rewriting shared logic.
- Shared logic (unsent.rs, safety.rs, agents/, state JSON, screen.rs text) must not fork per OS.
- New dependencies only under `[target.'cfg(windows)'.dependencies]`. Allowed: `windows-sys`
  (pick the features you need), `uds_windows` (AF_UNIX sockets on Windows 10+). Ask before any other.
- Do not weaken or delete tests. A test that can only run on Unix (spawns `sleep`, uses a PTY,
  `killpg`) gets `#[cfg(unix)]`; list every one you gate in your final message.
- `cargo fmt` and `cargo clippy --all-targets -- -D warnings` clean on the Mac.

## What changes

| Area | Unix today | Windows |
|---|---|---|
| `sys::openpty` / `spawn_on_pty` / `set_winsize` | openpty, setsid, TIOCSCTTY, TIOCSWINSZ | `CreatePseudoConsole` with two pipes, `ResizePseudoConsole`, child via `CreateProcessW` + `STARTUPINFOEXW` with `PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE`. The child goes in a Job Object (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`) so its whole tree can be killed. |
| `sys::winsize(stdin)` | TIOCGWINSZ | `GetConsoleScreenBufferInfo` on the stdout handle (window rect) |
| `sys::RawMode` | termios raw | `SetConsoleMode`: stdin off `ENABLE_LINE_INPUT|ENABLE_ECHO_INPUT|ENABLE_PROCESSED_INPUT`, on `ENABLE_VIRTUAL_TERMINAL_INPUT`; stdout on `ENABLE_VIRTUAL_TERMINAL_PROCESSING|DISABLE_NEWLINE_AUTO_RETURN`. Save and restore both modes (drop + panic hook, as now). Also `SetConsoleCP/SetConsoleOutputCP(65001)`, restored on exit. |
| signals (SIGWINCH, SIGHUP, SIGTERM, SIGINT) | signal-hook thread | a thread that polls the console size every 250 ms and sends `Event::Signal(SIGWINCH)` when it changes; `SetConsoleCtrlHandler` maps CTRL_CLOSE / CTRL_LOGOFF / CTRL_SHUTDOWN to SIGHUP and CTRL_BREAK to SIGTERM. Ctrl+C reaches us as a key byte (0x03) in raw mode, same as Unix. Use plain i32 constants on Windows (SIGWINCH=28, SIGHUP=1, SIGTERM=15, SIGINT=2, SIGQUIT=3) so `Event::Signal(i32)` and the loop stay shared. |
| `Proc::signal(SIGTERM)` on freeze | kill(pid, SIGTERM), wait TERM_WAIT, then SIGKILL | Windows has no SIGTERM: write nothing, close the pseudoconsole (`ClosePseudoConsole` sends CTRL_CLOSE to attached processes), wait TERM_WAIT, then `TerminateJobObject`. SIGKILL = `TerminateJobObject` at once. |
| `read_output` stop pipe | UnixStream pair + poll | ConPTY output pipe read on a thread; stopping = drop the generation (the existing `screen.set_generation(None)` already discards late output) and close the handle. |
| `exit_code` | `ExitStatusExt::signal` | code only |
| `exec_as` (cli/run.rs) | exec | spawn the child with inherited stdio and the env, wait, `std::process::exit(code)`. `arg0` cannot be set: the pod gets its agent name from `CRYOPOD_AGENT` already. |
| `procs::snapshot_where` | `ps -axo pid,ppid,uid,rss,etime,args` | `CreateToolhelp32Snapshot` for pid/ppid/exe name; `GetProcessMemoryInfo` (PrivateUsage or WorkingSetSize: use WorkingSetSize to match rss) for memory; `GetProcessTimes` for elapsed; command line via `NtQueryInformationProcess(ProcessCommandLineInformation)` only for rows `keep` accepts (it costs an OpenProcess each). `comm` = exe file name without `.exe`, lower-cased. uid: 0 for all (same user check is done by OpenProcess succeeding). Fill the same `Proc` struct. |
| `procs::argv` / `exec_path` | procargs2 / /proc | command line split with `CommandLineToArgvW`; `QueryFullProcessImageNameW` |
| `procs::foreground` | ps pgid/tpgid | return `Ok(true)` for any process attached to our pseudoconsole: simplest correct answer is "true if it is in the agent's job". If you cannot tell cheaply, return Ok(true) and say so. |
| `state::alive(pid)` | kill(pid, 0) | `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` + `GetExitCodeProcess == STILL_ACTIVE` |
| state dir, socket path | `$TMPDIR/cryopod-<uid>`, unix socket | `%LOCALAPPDATA%\cryopod`; control socket stays AF_UNIX via `uds_windows` (`UnixListener`/`UnixStream`), path `<pods dir>\<id>.sock`. Skip the uid/mode checks in `ensure_dir` on Windows (the dir is in the user profile). |
| `sys::utc_offset` | localtime_r | `GetTimeZoneInformation` / `GetDynamicTimeZoneInformation` bias (handle DST) |
| `sys::release_free_memory` | malloc relief | no-op |
| `cryopod setup` | edits shell rc, symlinks | stage 1: print "cryopod setup is not supported on Windows yet; run `cryopod run claude`" and exit 1 |
| `adopt` (herdr, tmux), `help.rs` process-group parts | | `#[cfg(unix)]`; on Windows the commands print "not supported on Windows" |
| `look_path` | PATH search | also try PATHEXT (`.exe`, `.cmd`, `.bat`, `.ps1` is not runnable: skip). Claude Code installed by npm is `claude.cmd`; spawning a `.cmd` needs `cmd.exe /d /s /c` in the command line. Prefer the real `node.exe` + script if the `.cmd` shim points to one; else run via cmd. |

## Checks (run all; paste the last lines of each in your final message)

1. Mac: `cargo test` passes (same count as before: run it first to get the baseline).
2. Mac: `cargo clippy --all-targets -- -D warnings` and `cargo fmt --check`.
3. Windows: `tools/win.sh cargo build --release` then `tools/win.sh cargo test`. The script copies
   the tree to the test PC over SSH and runs the command there. If the PC does not answer, stop and say so.
4. Windows smoke (no agent login needed): `tools/win.sh target\release\cryopod.exe list` prints a table
   or "no pods"; `tools/win.sh target\release\cryopod.exe audit` lists processes.

Live tests with Claude Code in Windows Terminal are done by the supervisor, not you.

## Final message

Files changed, tests gated with `#[cfg(unix)]` (names), the check outputs, and anything you
stubbed or could not finish.
