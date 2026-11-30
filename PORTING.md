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

## API mapping (Task 3)

| Go | Rust |
|---|---|
| `help.Kind`, `help.Help` | `help::Kind`, `help::Help { flags: HashMap<String, Kind>, cmds: HashSet<String> }` |
| `help.Parse`, `help.Positionals` | `help::parse`, `help::positionals` |
| `help.Clean(.., keepPositionals bool)` | `help::clean(.., mode: help::Positionals)` with `Keep` / `Drop` (no bool parameter) |
| `help.Load(stateDir, bin, sub...)` | `help::load(&Path, &Path, &[&str])` |
| `procs.Proc`, `procs.Table` | `procs::Proc` (`pid: i32, ppid: i32, uid: u32, rss_kb: u64, elapsed: Duration`), `procs::Table` |
| `procs.Snapshot`, `Table.Descendants/TreeMB/Ancestors/BusyShells/AgentChildren` | `procs::snapshot`, `Table::{descendants, tree_mb, ancestors, busy_shells, agent_children}` |
| `procs.Argv`, `procs.ExecPath` | `procs::argv`, `procs::exec_path` (`procs/argv.rs` holds the per-OS readers) |
| `procs.StartTime` (zero time if unknown) | `procs::start_time -> Option<SystemTime>` |
| `unix.SysctlRaw("kern.procargs2", pid)` | `sys::procargs2(pid)` (the only new `unsafe`, macOS) |
| `base.Interactive` (flag and subcommand rule) | `cli::interactive(args, load)`; the per-agent flag list and `ok` set move to the adapters in Task 5 |
| `state.StateDir` (copy, for the help cache) | `cli::state_dir`; moves to the state module in Task 4 |

New dependency: `sha1_smol` 1.0 (no dependencies of its own; smaller than `sha1`, which pulls in
the `digest` stack). It computes the help cache key. No `regex` and no `serde_json`: the help
parser is hand-written (checked case by case against the Go regexes) and the cache file is read
and written by a 60-line reader/writer.

## Test mapping (Task 3)

| Go test | Rust test |
|---|---|
| `TestCommanderStyle`, `TestClapStyle`, `TestYargsStyle` | `help::tests::{commander_style, clap_style, yargs_style}` |
| `TestPromptNeverKept`, `TestResumeFlagsDropped`, `TestOptionalValueDoesNotSwallowPrompt`, `TestUnknownFlagsKept`, `TestKeepPositionals` | `prompt_never_kept`, `resume_flags_dropped`, `optional_value_does_not_swallow_prompt`, `unknown_flags_kept`, `keep_positionals` |
| `TestPositionals` | `positionals_skip_flag_values` |
| `TestLoadCaches` | `load_caches` |
| `TestParseProcargs` (6 cases) | `procs::argv::tests::parse_procargs_cases` |
| `TestParseEtime`, `TestTrimDeleted` | `parse_etime_cases`, `trim_deleted_cases` |
| `TestSnapshotFindsSelf`, `TestSnapshotUID` | `procs::tests::{snapshot_finds_self, snapshot_uid}` |
| `TestDescendantsAndBusyShells` | `descendants_and_busy_shells` |
| `TestArgvKeepsSpaces`, `TestArgvEmptyArgv0` (macOS) | `argv_keeps_spaces`, `argv_empty_argv0` (macOS only) |
| `TestAgentChildren` (+ `TestHelperSleep`) | `agent_children` (+ `helper_sleep`; a copy of the test binary named `claude`) |
| (new) | `help::tests::{cache_key_matches_go, reads_a_cache_file_written_by_go, json_round_trip_and_go_shape}`: key and JSON shape checked against Go output; `alias_marker_needs_aliase`, `wrapped_description_lines_are_skipped`, `first_flag_kind_wins`: Go quirks; `procs::argv::tests::ps_lines_from_linux` (Review Focus 5, a hand-built procps sample, labeled so); `exec_path_of_self`, `start_time_is_now_minus_elapsed`; `cli::tests::interactive_passes_subcommands_through` |

## Deliberate differences (Task 3)

- **Non-UTF-8 text** in `ps` output, argv and help text is converted lossily (Go kept bytes).
  On Linux a non-UTF-8 `exec_path` is also lossy.
- **Cache file bytes.** Go's `encoding/json` also escapes `<`, `>`, `&`; this writer does not.
  Both read each other's files (a flag name or alias holding those characters is the only case).
  A cache with a `\u` surrogate pair, or any value this reader does not know, is ignored and
  rebuilt by running the agent again.
- **Relative `bin` path.** The key uses `canonicalize` (absolute); Go's `EvalSymlinks` keeps a
  relative path relative. `look_path` returns absolute paths in the normal case, so the keys match.
- **Help timeout.** Same 30 s and 1 s output grace as Go; on timeout the child is killed, not
  its process group (as Go).
- **`Descendants` cycle guard added** (a bug fix). Go v0.2.1 looped forever on a cycle, such as
  pid 0 with ppid 0 on macOS; the Rust walk skips pids it has seen (`descendants_survive_cycles`).
- **Dead-code expectation.** `help.rs` and `procs/mod.rs` carry a module-level
  `cfg_attr(not(test), expect(dead_code))`: their callers (adapters, list, freeze, adopt) arrive
  in Tasks 5-9. Remove it as each caller lands (the build then names what is still unused).
- **`cli::interactive`** now takes the help loader as a closure, so its flag tests need no agent
  on disk. `claude`'s `--help` is run only when no one-shot flag decided the question.

## Preserved quirks (Task 3)

- `aliasRe` is `\[aliases?: `, which is "aliase" plus an optional "s": `[alias: x]` is not an
  alias list.
- `comm` is `Base(first word of args)` with leading `-` trimmed: a login shell `-bash` is `bash`;
  an argv[0] with spaces in its path, or a kernel thread `[kworker/0:1-events]` (cut at the
  slash), gets the Go answer. The agent and shell lists never contain those.
- `kern.procargs2` padding is computed from the offset after the argc word, as in Go.
- A cache key for a missing binary is `bin + sub` with no separator.
- `Positionals`/`Clean` treat `-` alone as a word, and `--x=y` never takes the next word.

## Step 3b (rust-anything bridge, record, diff)

Not attempted: no time left in the 30-minute cap. Instead the cache key and JSON shape were
checked against real Go output (a throwaway Go test, removed), and every Go test case was ported.

## Verification (Task 3)

See `.superpowers/sdd/2026-12-01-cryopod-rust-port/task-3-report.md`.
