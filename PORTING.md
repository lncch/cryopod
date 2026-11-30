# Porting notes: cryopod Go v0.2.1 to Rust v0.3.0

Each port task adds its part here. Spec: `docs/superpowers/specs/2026-12-01-cryopod-rust-port-design.md`.

## Footprint (bench/footprint.sh)

`bench/footprint.sh <binary>`: private tmux server, e2e fake agent as the idle child, 20 s idle,
`phys_footprint` of the pod process (found by its executable), 3 runs, median.

| Binary | Runs (KB) | Median | Binary size |
|---|---|---|---|
| Rust 0.3.0-dev, Task 2 (pass-through pod: PTY, raw mode, copy, resize; no socket, timer or state file yet) | 1344, 1328, 1344 | 1344 KB | 372,288 B (364 KB) |
| Go v0.2.1 (`go build .`, full pod) | 8576, 8496, 8576 | 8576 KB | 10,962,338 B (unstripped) |

Measured 2026-12-01 on the owner's Mac. The two pods are not equal yet: the Go pod also runs the
control socket, the ticker and the state file. Task 7 measures again once the Rust pod has them.

## API mapping (Task 2)

| Go | Rust |
|---|---|
| `cli.Main` | `cli::main(Vec<String>) -> i32` |
| `cli.Version` (ldflags) | `cli::VERSION` = `CARGO_PKG_VERSION` |
| `cli.run`, `cli.podMain` | `cli::run`, `cli::pod_main` (private) |
| `exec.LookPath` | `cli::look_path` (private) |
| `syscall.Exec` | `sys::exec_as` (std `CommandExt::exec` with `arg0`) |
| `pty.StartWithSize` | `sys::openpty` + `sys::spawn_on_pty` |
| `pty.GetsizeFull`, `pty.InheritSize` | `sys::winsize`, `sys::set_winsize` |
| `term.MakeRaw` / `term.Restore` | `sys::RawMode::enable` / `Drop`, plus `sys::restore_on_panic` |
| `pod.startProc`, `proc.end`, the loop's signal and exit cases | `pod::run` (threads + one channel) |

## Test mapping (Task 2)

| Behavior | Rust test |
|---|---|
| `version`, `--version`, `-V` | `tests/pod.rs::version_prints_cargo_version` |
| usage, `run` without agent, unknown agent (127) | `usage_errors` |
| pass-through when stdin is not a TTY | `pass_through_when_not_a_terminal` |
| pass-through for one-shot flags | `pass_through_for_one_shot_flags_on_a_terminal`, `cli::tests::interactive_rejects_one_shot_flags` |
| pass-through for an unsupported agent | `pass_through_for_unsupported_agent_on_a_terminal` |
| pod: argv kept, `CRYOPOD_POD`/`CRYOPOD_AGENT` stripped, raw mode, keys, SIGWINCH, exit code, restore | `pod_proxies_keys_resizes_and_exits_with_agent` |
| agent killed by a signal: 128 + n | `pod_exit_code_is_128_plus_agent_signal` |
| SIGTERM to the pod is forwarded: 143 | `pod_forwards_sigterm_and_exits_143` |
| panic with `panic = "abort"` restores the terminal (Review Focus 2) | `panic_restores_terminal` |

## Deliberate differences (Task 2)

- **Temporary seams.** Only `claude` runs in a pod (`cli::supported`); codex, gemini and
  opencode pass through until Task 5. One-shot detection (`cli::interactive`) knows only the
  flags `-h --help -v --version -V -p --print`; v0.2.1's help-based subcommand detection
  (`claude mcp list` passes through) comes in Tasks 3 and 5.
- **Not yet ported:** list, freeze, thaw, adopt, alias, setup, uninstall print the usage and exit 2.
- **Panics restore the terminal.** Releases build with `panic = "abort"`, so a panic hook puts back
  the saved termios before the abort; dev builds abort too, so the test runs the same path.
- **Non-UTF-8 arguments** are converted lossily (Go passed the bytes through).
- **Error text** for exec failures uses Rust's `io::Error` wording (`No such file or directory
  (os error 2)`) instead of Go's. These lines are not in the byte-for-byte list.
- **Env stripping** uses `env::remove_var` at the start of the pod, before any thread exists,
  as Go's `os.Unsetenv` did.

## Preserved quirks

- Raw mode uses Go's `term.MakeRaw` flag set, not `cfmakeraw` (macOS's `cfmakeraw` also sets
  IGNBRK and clears more input flags).
- `exec.LookPath` rules: a name with a slash is used as is; a match in a relative `PATH` entry is
  refused (Go's `ErrDot`) rather than skipped.
- SIGINT and SIGQUIT sent to the pod are ignored; SIGHUP, SIGTERM and stdin EOF are forwarded to
  the agent, which gets 10 s before the pod exits with 128 + signal.

## Verification (Task 2)

See `.superpowers/sdd/2026-12-01-cryopod-rust-port/task-2-report.md`.
