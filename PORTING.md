# Porting notes: cryopod Go v0.2.1 to Rust v0.3.0

Each port task adds its part here. The design spec and plan are in git history (`git show v0.3.0:docs/superpowers/specs/2026-12-01-cryopod-rust-port-design.md`).

## Footprint (bench/footprint.sh)

`bench/footprint.sh <binary>`: private tmux server, e2e fake agent as the idle child,
`phys_footprint` of the pod process (found by its executable), 3 runs, median. Until Task 7's
review it read once at 20 s idle. Since then it runs the pod with `CRYOPOD_TICK=5s` and reads
at 20 s and at 60 s (steady state, 11 or more ticks); the gated number is the 60 s median.

| Binary | Runs (KB) | Median | Binary size |
|---|---|---|---|
| Rust 0.3.0-dev, Task 2 (pass-through pod: PTY, raw mode, copy, resize; no socket, timer or state file yet) | 1344, 1328, 1344 | 1344 KB | 372,288 B (364 KB) |
| Rust 0.3.0-dev, Task 7 (full pod: socket, ticker, state file, freeze/thaw; first tick at 30 s, so no `ps` gather inside the 20 s window) | 1616, 1600, 1616 | **1616 KB** | 1,646,192 B (1.6 MB) |
| Rust 0.3.0-dev, Task 7 draft whose first tick fired at start (one `ps` snapshot + claude Find inside the window; worst case after a gather) | 2512, 2480, 2464 | 2480 KB | about 1.6 MB |
| Go v0.2.1 (`go build .`, full pod) | 8576, 8496, 8576 | 8576 KB | 10,962,338 B (unstripped) |

Steady-state bench (5 s tick; 20 s and 60 s reads):

| Binary | 20 s runs (KB) | 60 s runs (KB) | 20 s median | **60 s median (gated)** | Processes on the machine |
|---|---|---|---|---|---|
| Task 7 commit 8c6cef8 (full `ps` table each tick, no memory release) | 2352, 2752, 2432 | 2848, 3008, 3040 | 2432 KB | 3008 KB | 627 |
| Task 7 review fix (slim streamed `ps` table + `malloc_zone_pressure_relief` after each gather) | 2432, 2064, 2064 | 2304, 2496, 2464 | 2064 KB | **2464 KB** | 673 |

Measured 2026-12-01 on the owner's Mac. Task 2's pod lacked the socket, ticker and state file;
Task 7's has them all. The first Task 7 row read the pod before its first 30 s tick, so it
showed no gather; reviewers measured 3.4 to 3.8 MB in steady state with fast ticks (memory the
allocator kept after each gather's process table: vmmap "Malloc Small (empty)" about 1 MB).
The review fix (see "Pod memory per tick" in the Task 7 section) brings the steady state under
the gate (at most 3072 KB). A longer check (2 s tick, 200 s, 666 processes): awake pod flat at
2688-2896 KB, frozen pod 1744 KB; vmmap still shows about 0.5 MB of empty small-zone pages.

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
- **Help timeout.** Same 30 s and 1 s output grace as Go. The `--help` child runs in a new
  session (`sys::new_session`, `setsid`), so it leads its own process group and has no
  controlling terminal. On the timeout, or when the grace runs out with the pipe still open, the
  whole group is killed (Go killed only the child), so a grandchild holding the pipe dies and the
  reader thread ends. It does not get the terminal's Ctrl-C. A plain process group (the first
  polish-round version) sat in the background on the user's terminal, so any `/dev/tty` access
  stopped it (SIGTTIN/SIGTTOU) until the 30 s timeout, and a timed-out result is not cached;
  without a terminal, opening `/dev/tty` fails at once (`help_runs_in_its_own_session`).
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

## API mapping (Task 4)

| Go | Rust |
|---|---|
| `config.LoadConfig(agent)` | `config::load(agent)`; `config::load_with(agent, getenv)` takes the environment as a parameter |
| `state.StateDir`, `PodsDir` | `state::state_dir`, `state::pods_dir` (`cli::state_dir` seam removed) |
| `state.Save/Load/Remove/List` | `state::{save, load, remove, list}`, thin wrappers over `state::Store` (state dir + temp dir) |
| `state.Serve(id, h) (stop, err)` | `state::serve(id, h) -> io::Result<Server>`; `Server::stop()` or drop |
| `state.Call(id, req, timeout)` | `state::call(id, &req, timeout)` |
| `state.Pod/Request/Reply` | same fields and JSON names; Go `time.Time` is `Option<OffsetDateTime>` through `state/gotime.rs` (`None` = Go's zero time) |

New dependencies: `serde` (derive), `serde_json`, `toml` (parse + serde only), `time` (std + parsing,
for RFC 3339 parsing; formatting is hand-written to match Go). nix gained its `user` feature (`getuid`).
No async runtime. No new `unsafe`.

## Pod file and socket compatibility (decision 4)

- Fields, names and order are v0.2.1's; unknown fields are ignored; missing ones default; Rust adds none.
- Times: written as Go's `RFC3339Nano` (fraction trimmed of trailing zeros, left out when zero,
  `Z` for a zero offset, else `+03:00`). Unset is exactly `0001-01-01T00:00:00Z`; the zero instant in
  any offset also reads as unset. `null` and a missing key read as unset.
- Slices, what Go wrote in practice: `args` is `[]` from a running pod (null only from a nil slice),
  so Rust writes `[]`; `resume` is `null` until the pod froze, so Rust writes `null` when empty and
  the array otherwise. Both read `null` as empty. Checked byte for byte against the four real Go
  fixtures (`rust_writes_what_go_wrote`; only `args-null.json` differs, `null` becomes `[]`).
- Save: unique `<id>.<pid>-<n>.tmp` (mode 0600, `create_new`), rename; the temp file is removed on
  every failure. No fsync, as in Go (an fsync was added at first and removed after the final
  review: on macOS it is `F_FULLFSYNC`, 3.7 ms median and 13 ms under load, on the loop thread).
- Socket: same path rules (`pods/<id>.sock`, else `$TMPDIR/cryopod-<uid>/<id>.sock` when over 100
  bytes; dir not a symlink, owned by the user, tightened to 0700), file 0600, path recorded in the
  pod file, one JSON line each way, one connection at a time, 64 KB request cap, 10 s absolute read deadline,
  then a fresh 10 s write deadline. A failed accept pauses 50 ms and goes on.
- `list`: skips ids <= 0 and non-numeric names, deletes files of dead PIDs (ESRCH; EPERM is alive)
  even when unparsable, skips a live PID's file that does not parse or whose `id` differs.

## Test mapping (Task 4)

| Go test | Rust test |
|---|---|
| `TestConfigLayers`, `TestConfigDefaults`, `TestConfigBadFileFallsBack` | `config::tests::{config_layers, config_defaults, config_bad_file_falls_back}` (+ `config_path_uses_home_without_xdg`, `load_reads_the_process_env`) |
| `TestSaveLoadList` | `state::tests::save_load_list` (+ `save_records_the_socket_path_and_keeps_a_given_one`) |
| `TestControlRoundTrip` | `control_round_trip` (+ socket mode 0600) |
| `TestLongSocketPathFallback` | `long_socket_path_falls_back_to_tmpdir` (+ dir 0700) |
| `TestSlowHandlerStillReplies` | `slow_handler_still_replies` |
| `TestConcurrentSave` | `concurrent_save_leaves_no_temp_files` |
| `TestEnsureDir` | `ensure_dir_tightens_and_rejects_symlinks` |
| `TestListSkipsBadID` | `list_skips_bad_ids` |
| `TestListCleansV01Leftovers` | `list_cleans_v01_leftovers` |
| (new) | `loads_go_written_pods`, `rust_writes_what_go_wrote`, `go_reads_rust_pods` (runs `tests/e2e/cmd/readpod`), `unknown_fields_are_ignored_and_missing_ones_default`, `request_and_reply_json_names`, `state_dir_rules`, `silent_client_is_dropped_after_the_read_deadline`, `bad_and_oversized_requests_get_bad_request`, `accept_loop_survives_transient_errors`, `save_removes_its_temp_file_when_the_rename_fails`, `free_functions_use_the_process_env`, and 5 `gotime::tests` |

## Deliberate differences (Task 4)

- **Read deadline** is absolute per connection, as in Go: before each read the timeout is set to
  the time left, and the read fails once it has passed (changed in the polish round; it was per
  read, so a client dripping bytes could hold the loop).
- **`call` connects on a helper thread** to get a connect timeout (std has none).
- **`Server::stop` does not wait** for a request in flight, as Go's `stop` did.
- **Env parsing** of `CRYOPOD_IDLE_MINUTES` uses Rust `f64::from_str`: Go's hex floats (`0x1p-2`) are not accepted.
- **Ids** that do not fit an `i32` in a file name are skipped (Go's `Atoi` took 64 bits).
- **Dead-code expectation** on `config.rs` and `state/mod.rs` (callers arrive in Tasks 5-9). Their
  unit tests call the thin env wrappers once, in `free_functions_use_the_process_env` (sets
  `CRYOPOD_STATE`) and `load_reads_the_process_env` (sets `XDG_CONFIG_HOME`); all other tests pass explicit paths.

## Dependency (Task 5)

- `rusqlite` 0.43 with `bundled` (codex store; Go used the pure-Go `modernc.org/sqlite`). The
  store opens with `SQLITE_OPEN_READ_ONLY` on a plain path (no URI flag), so a folder named with
  `?`, `#` or `%` works (`codex_opens_a_folder_named_with_uri_characters`). `time` also gains
  the `formatting` feature as a dev-dependency (tests write RFC 3339 start times).
- Release binary (`cargo build --release`, `ls -l target/release/cryopod`): **412.7 KB before**
  (Task 4 code, no adapters, no sqlite) -> **1.4 MB after** (adapters + bundled SQLite).
  The adapters themselves are small; nearly all of the growth is SQLite.
- The linux type-check (`--target x86_64-unknown-linux-gnu`) cannot compile bundled SQLite on a
  Mac (no linux C compiler). It runs with a fake `CC`/`AR` that write empty objects; clippy only
  needs the crate's metadata, not its C code.

## Test mapping (Task 5)

| Go test (`internal/agents/agents_test.go`) | Rust test (`agents::tests`) |
|---|---|
| `TestClaudeReadsItsPidFile`, `TestClaudeIdleAndEmptyTranscript`, `TestClaudeRemoteControlPins`, `TestClaudeFindsChildInTree`, `TestClaudeMissingStatusIsUnknown`, `TestClaudePidFilesDoNotLeak` | `claude_reads_its_pid_file`, `claude_idle_and_empty_transcript`, `claude_remote_control_pins`, `claude_finds_child_in_tree`, `claude_missing_status_is_unknown`, `claude_pid_files_do_not_leak` |
| `TestCodexPicksSessionBornAfterStart`, `TestCodexRefusesToGuess`, `TestCodexFallsBackToRecordedID` | `codex_picks_session_born_after_start`, `codex_refuses_to_guess`, `codex_falls_back_to_recorded_id` |
| `TestGeminiReadsChatFilesForThisFolder`, `TestGeminiIgnoresOldSessionAndFallsBackToRecorded`, `TestGeminiAmbiguousAndMissingHome` | `gemini_reads_chat_files_for_this_folder`, `gemini_ignores_old_session_and_falls_back_to_recorded`, `gemini_ambiguous_and_missing_home` |
| `TestOpenCodeUsesSessionList`, `TestOpenCodeFiltersFolderAndAge`, `TestOpenCodeIgnoresOldSessionInSameFolder`, `TestOpenCodeAmbiguousAndMissingBinary` | `opencode_uses_session_list`, `opencode_filters_folder_and_age`, `opencode_ignores_old_session_in_same_folder`, `opencode_ambiguous_and_missing_binary` |
| `TestResumeArgv` (5 cases), `TestInteractiveAndRecorded` | `resume_argv`, `interactive_and_recorded` |
| `TestRecordedPodRefusesAnotherFreshSession`, `TestPickRecordedThatIsFresh` | `recorded_pod_refuses_another_fresh_session`, `pick_recorded_that_is_fresh` |
| (cli seam tests, Task 3) | `interactive_rejects_one_shot_flags` (moved from `cli::tests`) |
| (new) | `claude_no_pid_file_or_no_session_id_is_none`, `claude_without_a_transcript_uses_updated_at`, `codex_missing_store_is_none`, `codex_store_without_threads_is_a_store_error`, `codex_takes_the_highest_numbered_store`, `codex_seconds_fallback_and_archived_rows`, `codex_title_is_cut_to_60_characters`, `codex_opens_a_folder_named_with_uri_characters`, `gemini_skips_subagent_chats_bad_times_and_reads_whole_json_files`, `opencode_project_argument_names_the_folder_and_the_env_overrides_the_binary`, `opencode_output_times_out_and_kills`, `codex_resume_drops_flags_resume_does_not_take`, `home_uses_the_env_then_home`, `clean_path_is_lexical`, `recorded_id_of_empty_value_is_none` |

## Deliberate differences (Task 5)

- **Types**: `PodView.recorded` and `home` are `Option` (Go: empty string); `Info.active` is
  `Option<SystemTime>` (Go: zero time). `recorded_id()` returns `Option<String>`.
- **Codex home that cannot be listed** (any error but not-found) is `FindError::Io`; Go ignored it
  and said "none". A missing home is still `Ok(None)`. Both end as "cannot freeze".
- **Claude transcripts** are found by `stat <home>/projects/<dir>/<sid>.jsonl` for each dir, not by
  glob: a session id with glob characters matches only itself.
- **Gemini chat files** use Go's glob rule `session-*.json*` written out by hand.
- **Codex column types**: a REAL column is truncated to an integer (saturating), as `int64(f)` did.
- **opencode timeout**: the 30 s limit kills the child, but a grandchild that keeps stdout open is
  not waited for (Go's `Output` would wait). The reader thread then ends when that pipe closes.
- **`Agent` has a `base()` accessor** with default methods (`name`, `home`, `interactive`) instead
  of one embedded struct; the four adapters share `Base`.
- **`cli::run`** checks the terminal before it calls `interactive` (which may run `--help`), as
  v0.2.1 did; an unsupported name still passes through unchanged.

## Unsent tracker and safety (Task 6)

Go `unsent_test.go` -> `src/pod/unsent.rs` (8 tests, 46 table rows run whole and one byte at a time,
14 sent-line rows, Ghostty capture, line cap, OSC cap, Esc-then-type split). Go `safety_test.go` ->
`src/pod/safety.rs` (8 tests: order of all refusals, Force, pinned without reason, busy-known idle
reference, transcript activity, epoch fallback, frozen reason strings, `ago`). Go's `printable` and
`ShellQuote` test belongs to later tasks.

- **Types**: `Input.last_key`/`last_output` are `Option<SystemTime>` (Go: zero time); `find_err` is
  the error text; `busy_shells`/`agent_children` are counts (Go: pid slices; only `len` was read).
  `Check` returns `Option<String>` (None = may freeze). `Force` is an enum.
- **Idle in the future**: a last-use time after `now` refuses, as Go's negative idle did, even
  when `idle_for` is zero; the text shows `used 0 s ago` (Go printed a negative age).
- **Line text**: a line cut inside a UTF-8 character (256-byte cap) is read lossily; Go copied the bytes.
- **Dead-code expectation** on both files until the pod loop and freeze (Tasks 7-9) call them.

## Pod, run, list, freeze, thaw (Task 7)

### API mapping

| Go | Rust |
|---|---|
| `pod.Run(a, name, args, cfg)` | `pod::run(Box<dyn Agent>, &str, &[String], Config) -> i32` (`src/pod/mod.rs`) |
| `loop` struct, `loop.run` select | `pod::event_loop::Loop` and `Loop::run`: one owner thread, one `mpsc` channel of `Event` (stdin chunk with `Instant`, input closed, `Exited(generation)`, signal, tick, `Facts`, control request + reply sender) |
| `gather`, `facts` | `event_loop::gather`, `Facts { generation, found: io::Result<(Table, Result<Option<Info>, FindError>)> }` |
| `startProc`, `proc.end`, `proc.resize` | `pod::proxy::{start, Proc::end, Proc::resize}`; exit and output-done are a `Mutex` + `Condvar` the agent's threads update |
| `screen`, `frozenScreen`, `printable`, `ShellQuote`, `reset` | `pod::screen::{Screen, frozen_screen, printable, shell_quote, RESET}` (focus-on is appended by the caller: no bool parameter) |
| `envDuration`, `envSeconds` | `pod::{env_duration, env_seconds, go_duration}` |
| `cli.list`, `cli.freeze`, `cli.thaw`, `cli.title`, `parseDuration` | `cli::list::{list, render}`, `cli::freeze::{freeze, ask, thaw, title}`, `cli::parse_duration` (`src/cli/{mod,run,list,freeze}.rs`) |
| `time.Now()` local zone (pod times, "Mon 15:04") | `pod::screen::local` over `sys::utc_offset` (`localtime_r`) |

### Test mapping

| Go | Rust |
|---|---|
| `TestPrintableAndQuote` | `pod::screen::tests::printable_and_quote` (+ `shell_quote_empty_word_is_quoted`) |
| (golden) `frozen_screen.bin` | `pod::screen::tests::frozen_screen_matches_golden`, `frozen_screen_with_arabic_title_matches_golden` |
| (golden) `list.txt`, `list.json`, `list_empty.*` | `tests/list.rs::{list_text_matches_golden, list_json_matches_golden, list_empty_matches_golden}` (state built like `tools.py mkstate`; the 20 s row is asserted in 20..25 s, then masked) |
| `parseDuration` (no Go test) | `cli::tests::parse_duration_units` |
| Review Focus 2 | `tests/pod.rs::panic_in_the_loop_restores_terminal` (panic in the loop on the first key; `stty -a` shows `icanon` and `echo`) |
| Review Focus 3 | `tests/pod.rs::arabic_title_round_trips_draws_and_aligns` (`-n 'حنش dev'`, session renamed, frozen screen vs golden, pod file raw UTF-8, `list` column of the title and state by characters), `cli::list::tests::non_ascii_titles_align_and_cut_by_characters` (40-character cut, not bytes) |
| Review Focus 4 | `tests/pod.rs::freeze_and_thaw_after_the_binary_is_deleted` |
| carried from Task 2 review | `tests/pod.rs::sigint_and_sigquit_leave_pod_agent_and_raw_mode` |
| (new) | `pod::tests::go_durations`, `event_loop::tests::{focus_sequences_are_removed_in_order, secs_saturates_like_go}`, `screen::tests::local_matches_the_c_library_offset`, `cli::list::tests::zero_idle_time_shows_a_question_mark`, `cli::tests::first_chars_counts_characters_not_bytes` |
| `pod.go` loop behavior (q window, wake keys, pending freeze, focus, slow tick, socket thaw, auto-freeze, refusals) | the Go e2e suite `tests/e2e` (black box, against the release binary) |

### Pod memory per tick (review fix)

- The pod's process table comes from `procs::snapshot_for_pod(names)`: `ps` is read line by
  line from its pipe (one reused line buffer), every row keeps its numbers (tree, memory,
  ancestors for the self check), and only shells and agents keep `comm` and `args`, the only
  text the checks read. `procs::snapshot` (full text) stays for adopt.
- After each gather's facts are dropped (tick or control request), `sys::release_free_memory`
  calls `malloc_zone_pressure_relief(NULL, 0)` on macOS and `malloc_trim(0)` on Linux glibc
  (no-op elsewhere), so pages freed by the table do not stay dirty in the footprint.

### Deliberate differences

- **Panic epilogue.** `panic = "abort"` skips the pod's cleanup, so a pod panic hook writes
  `ESC[?1004l` when focus reporting is on (Go's deferred focusOff), then restores the terminal,
  then removes the pod file and socket (Go's deferred `state.Remove`); `list` would also remove
  the files of a dead pod. Terminal first: file cleanup may be slow.
- **Channels.** Go's `select` over several channels is one `mpsc` channel plus `recv_timeout`
  for the q window and the 50 ms wake poll. While the loop is busy (a freeze's 20 s wait),
  stdin chunks and ticks queue without bound; Go buffered 64 chunks and dropped ticks. A queued
  tick is harmless: a gather already running or the waking state skips it.
- **Agent exit.** Go closed channels; Rust posts `Exited(generation)` and also sets a
  condvar-guarded status, so a freeze or hangup can wait for exit inside the loop. An exit event
  from a run that already ended (the freeze waited for it) is ignored by its generation.
- **PTY reader shutdown.** Go closed the PTY file under the blocked reader. Rust's reader polls
  the PTY and a socket pair; `Proc::end` closes its end, so the reader drops its copy of the
  master even when a leftover grandchild holds the PTY open. nix gains its `poll` feature.
- **Signals to a reaped agent** are not sent (its pid may be reused); Go's `os.Process.Signal`
  also refused after `Wait`.
- **Signals before raw mode.** The pod catches SIGWINCH/SIGHUP/SIGTERM/SIGINT/SIGQUIT before it
  enables raw mode, so a SIGTERM in between cannot leave the terminal raw (Go: after).
- **Panic hook.** It retries the termios lock for up to 500 ms; if still busy it prints a line
  asking the user to run `stty sane`, and goes on. The test hook
  `CRYOPOD_TEST_PANIC=1` panics on the first key in the loop; it is compiled into release builds
  (an env var nobody sets; it only aborts the pod, after restoring the terminal).
- **Local time** comes from `localtime_r` (`sys::utc_offset`, new `unsafe`, documented); if it
  fails, times are written in UTC (Go always had the zone).
- **Error text** after `no answer from the pod:` is Rust's `io::Error` text (Go: `dial unix ...`).
- **Ages in the future** (clock skew) show `0 s` in `list` (Go: negative seconds). A frozen pod
  with no `frozen_at` shows Go's saturated age, `2562047 h 47 min`, as Go did.
- **Env durations** (`CRYOPOD_TICK`, `CRYOPOD_TERM_WAIT`) use a hand-written Go `ParseDuration`
  for non-negative values; anything else falls back to the default, as in Go.
- **`list --json`** inherits Task 4's difference: Go escaped `<`, `>`, `&` in strings.
- **Dead-code expectations** were removed from `config`, `state`, `agents`, `procs`, `safety`
  and `unsent`. Go's unused state API still waits: `state::{pods_dir, load}`. (The adopt ones were removed in Task 8.)

### Preserved quirks

- A `q` closes only after the frozen screen is drawn and with nothing else within 300 ms; a key
  thaw puts a waiting q first in the wake keys; a socket thaw drops it.
- `IdleSince` is Go's zero time (`list` shows `?`) only when the agent's busy flag is known and
  there is no key or session activity; otherwise it is at least the epoch, because Go's
  last-output time starts at `time.Unix(0, 0)`.
- The first tick comes one period after the start (Go's ticker); with auto-freeze off, ticks
  refresh `list` only every 5 minutes.
- `/loop` and `/schedule` pin the pod for its whole life (never cleared).

### Verification

See `.superpowers/sdd/2026-12-01-cryopod-rust-port/task-7-report.md`.

## adopt, setup, uninstall, alias (Task 8)

### API mapping

| Go | Rust |
|---|---|
| `adopt.Find`, `Apply`, `Report` | `Adopter::{find, apply, report}` (`src/adopt/mod.rs`) |
| `Candidate.Skip` string, constants `Unverified`, `PlainTab`, `UnderPod` | `Option<Skip>` enum, `Skip::text()` gives Go's text |
| `Candidate.Mux` string | `Mux::{Herdr, Tmux, Terminal}` |
| `Report(cs, dry, includeUnverified, w)` | `report(cs, Run, Verify, w)` (no bool parameters) |
| test hooks `findInfo`, `cryopodCmd`, `inMuxOrAgent`, `PATH` env | fields of `Adopter`; tests set `path` instead of the process `PATH` |
| `herdr.go`, `tmux.go` | `src/adopt/{herdr,tmux}.rs` |
| `promptEmpty`, `emptyAfterPrompt`, `sgrFaint` | `src/adopt/screen.rs` (no regex crate: hand-written ANSI matcher) |
| `cli.aliasRun`, `setupRun`, `uninstallRun`, `writeThrough` | `src/cli/setup.rs`; `setup_run` takes `home`, `$SHELL` and an `Input` (`Terminal` or `Piped`) |

### Test mapping

| Go | Rust |
|---|---|
| `adopt_test.go`: 21 tests (`TestHerdrCandidates` ... `TestPromptContinuationLines`) | `adopt::tests`, same names in snake case (21) |
| `TestMain` leak guard (orphan claude of the test binary) | `Detached::drop`: kills the stand-in's process group, waits until the group is gone, fails the test (`LEAK`) if not; `leak_guard_reaps_stand_ins` |
| `setup_test.go`: 10 tests | `cli::setup::tests`, same names (10), plus `uninstall_without_end_marker_changes_nothing` |
| goldens `alias*`, `setup_*`, `adopt_*`, `adopt-typed` | `tests/shell_golden.rs`: runs `tests/golden/capture.sh` against the Rust binary and compares 12 files byte for byte |

### Deliberate differences

- **Stand-ins are detached.** Go started them as children of the test; they sat under whatever
  pod ran the tests. Here `sh -c '"$@" & echo $!'` forks them, so init adopts them; a pane
  shell is a detached `sh`. The stand-in is a symlink named `claude` to the test binary, run with
  `--exact adopt::tests::helper_sleep --test-threads=1` (so its argv holds those two flags, which
  the resume command keeps; the tests expect them). The fake `claude --help` lists a `--skip
  <filter>` value flag (a libtest flag) to carry a value with a space.
- **Leak guard per test, not per run.** libtest has no after-all hook, so each test's guard
  checks its own groups. The `ps` check from the task (`$2==1 && $3=="claude"`) is run by hand.
- **`under_pod` is deterministic.** Go walked a map: with a pod and an unreadable ancestor the
  answer depended on order. Rust checks every ancestor: a pod wins, else any unreadable
  same-user ancestor is an error, else not a pod. Both skip; only the reason text can differ.
- **`abs_cryopod` returns "" (skip) when the executable path is not UTF-8 or no longer exists.**
  Go typed the path anyway.
- **Messages.** The no-exit message reads `did not exit in 20s` (as Go). Errors that wrap an OS
  error use Rust's wording (`ESRCH: No such process`, `exit status: 1`). Not in the goldens.
- **Rc files are read and written as bytes**, so a file that is not UTF-8 is not damaged.
- **JSON.** herdr replies are read with serde; a missing `result` is an error, `null` is empty,
  as in Go. Go's case-insensitive field names are not.
- **`Info.active` unknown** (`None`) counts as idle for years, like Go's zero time.
- `Table` gained `pids()`; `agents::clean_path` and `cli::look_path_in` are `pub(crate)`.
  Dead-code expectations for `procs::{snapshot, argv, exec_path, start_time}`, `procs/argv.rs`
  and `sys::procargs2` were removed (adopt calls them).

### Preserved quirks

- `emptyAfterPrompt` returns `!seen` for an escape it cannot parse, and a bad SGR parameter keeps
  the faint state the earlier parameters set.
- `adopt` lists every agent on the machine outside herdr and tmux as a plain tab, then runs
  `lsof` for each one's folder.

## Task 9: mixed versions, footprint, live checks

All passed on 2026-12-01 (see limits in docs/live-tests.md); details in `docs/live-tests.md`, section "v0.3.0 (Rust)". Final
footprint: Rust 2448 KB (60 s median) at 1,696,336 B, against Go v0.2.1 at 12080 KB and
10,962,338 B. Go and Rust pods and binaries drive each other (same sid after freeze and thaw).

## Task 10: CI, release, Go removed

- The Go implementation (`main.go`, `go.mod`, `go.sum`, `internal/`) is gone from main. It stays in
  history at the `v0.2.1` tag. `tests/e2e` keeps its own `go.mod` and drives the Rust binary.
- `tests/golden/gen_args_null.go` imports the removed Go `state` package. It only runs from a
  `v0.2.1` checkout; the file it wrote is committed, so nothing needs regenerating.
- CI (`.github/workflows/test.yml`, ubuntu and macOS): fmt, clippy `-D warnings`, `cargo test`,
  release build, then the Go e2e suite against `target/release/cryopod`.
- Release (`.goreleaser.yaml`): goreleaser's Rust builder. macOS targets use `cargo` on the macOS
  host; linux targets use `cargo-zigbuild` (zig compiles the bundled SQLite). Archive names,
  checksums and the brew formula are unchanged. The version comes from `Cargo.toml` (0.3.0).
- Linux release binaries are static musl builds (see "Final review fixes"). CI builds the
  x86_64 musl binary too and runs the e2e suite against it. Both were run in a Linux container
  (see `docs/live-tests.md`, "Linux").
- A snapshot archive is named after the last git tag (`0.2.1-SNAPSHOT-...`) while the binary prints
  `cryopod 0.3.0`. A real `v0.3.0` tag makes both say 0.3.0.
- Tagging, pushing and publishing wait for the owner.

## Final review fixes

- **Non-blocking terminal.** The pod clears `O_NONBLOCK` on fds 0 and 1 at start
  (`sys::clear_nonblocking`). If something sets it again mid-session, a stdin read that would
  block polls for input and reads again, and a screen write that would block polls for room and
  goes on (`sys::wait_ready`): no output is dropped and the pod does not hang up. Before this
  fix the pod read `EAGAIN` as "terminal gone" and exited 129; Go's poller coped. The flag stays
  cleared after the pod exits (Go left it as found): the shell after the pod expects a blocking
  terminal, and restoring a non-blocking one would only hand the problem back.
  Tests: `tests/pod.rs::pod_survives_a_non_blocking_terminal`,
  `pod::screen::tests::write_all_waiting_keeps_every_byte_on_a_full_non_blocking_fd`.
- **Startup order.** The pod removes a dead pod's files under its own pid, binds the socket,
  starts the agent, then saves the pod file. A command sent as soon as the file appears finds
  the socket; requests wait in the channel until the loop runs (Go: start, save, then bind).
  Test: `pod_socket_is_bound_before_the_pod_file_appears`.
- **Linux release binaries are static.** goreleaser builds `x86_64-unknown-linux-musl` and
  `aarch64-unknown-linux-musl` with cargo-zigbuild (`file`: "statically linked"), like v0.2.1's
  static Go binaries; the gnu builds needed glibc 2.30 or newer. `sys::release_free_memory`
  calls `malloc_trim` only on glibc, so on musl it is a no-op. `sys::utc_offset` passes
  the `i64` straight to `localtime_r` without naming `time_t` (deprecated on musl): `time_t` is
  `i64` on every release target, and a 32-bit target would fail to compile, not misbehave. The CI test job builds
  natively (gnu) on ubuntu, then builds the x86_64 musl binary (musl-tools) and runs the e2e
  suite against it. Releasing needs `rustup target add x86_64-unknown-linux-musl
  aarch64-unknown-linux-musl` on the release Mac.
- **Idle time uses the wall clock.** Key and output times are `SystemTime`; Go's `time.Since`
  used the monotonic reading. After a laptop sleep (or a clock change) the Rust idle time counts
  the time asleep, so a pod can be past its idle limit right after wake and auto-freeze on the
  next tick if every other check allows it. Go's monotonic idle may leave the sleep out,
  depending on the OS clock.
- **Test-only `unsafe`.** `tests/pod.rs` (`Pty::resize`, the TIOCSWINSZ ioctl) has one `unsafe`
  block with a `// SAFETY:` comment. It is test code outside `src/`, so the rule "all `unsafe` in
  `src/sys.rs`" covers the binary, not this test.
- **Codex store side files.** Opened read only, a store in the default journal mode gets no
  `-journal`, `-wal` or `-shm` file (`codex_find_creates_no_sqlite_side_files`). A WAL-mode
  store that Codex closed cleanly does get empty `-wal` and `-shm` files on open: SQLite needs
  them to read while a writer may be active. Go's `mode=ro` did the same. `immutable=1` would
  avoid them but could read a torn store while Codex writes, so it is not used.
- **setup** refuses an rc file it cannot read (anything but "not found") and a symlink to a
  missing file, with exit 1 and nothing written (Go read errors as an empty file).
- **Pod saves** no longer fsync (see "Pod file and socket compatibility").
- **Footprint after these fixes** (`bench/footprint.sh target/release/cryopod`, 666 processes):
  60 s runs 2288, 2432, 2672 KB, median **2432 KB** (gate 3072); binary 1,712,880 B.

## v0.3.1: fixes from an outside review (Gemini 4 Neon, 2026-12-01)

All ten were in Go v0.2.1 too; each fix has a test that failed before it.

- **Unsent text** (`pod/unsent.rs`). Alt+Enter (`ESC \r`, also Shift+Enter as Claude's
  `/terminal-setup` maps it) and `\` + Enter add a line instead of counting as a send. Ctrl+U
  clears the draft only when it is one known line; otherwise the text counts as unknown. Cursor
  and edit keys (Ctrl+A/B/D/E/F/K/N/P/T/W/_) mark the text unknown. Esc then Enter with nothing
  between parses like Alt+Enter and stays pending: the safe side. The table case
  `(b"\x1b\r", false)` from Go became `true`.
- **Wrong chat for codex, gemini, opencode** (`agents/mod.rs` `pick`). A pod that resumed by
  position (`codex resume --last`, `gemini --resume latest` or `-r 1`, `opencode -c`) refuses to
  freeze: it cannot know its session. A session born after the pod started is not taken when
  another live pod of the agent in the folder started before it and does not claim a different
  session in its pod file (`agents::rivals`). Two pods there that both have no session yet both
  refuse until one has one.
- **Opening a chat is use** (`pod/safety.rs` `idle_ref`). The agent run's start counts, so a
  resumed old chat is not idle since its transcript's last write. `freeze <id>` right after a
  start now needs `--force` or `--min-idle`, as after a thaw.
- **Unknown flags** (`cli/freeze.rs`). `freeze` and `thaw` stop with exit 2 on any flag they do
  not know (`--dryrun`, `--dry-run=true`), instead of taking it as a pod id.
- **Checks off the loop** (`pod/event_loop.rs`). `check` and `freeze` requests read ps and the
  session store on another thread, as ticks do; keys flow meanwhile and the checks see them.
  Test hook `CRYOPOD_TEST_GATHER_DELAY`.
- **tmux adopt** (`adopt/mod.rs`, `procs::foreground`). An agent that is not its terminal's
  foreground group (backgrounded, or stopped with Ctrl+Z) is skipped. `capture.sh` now runs the
  tmux stand-in on a terminal of its own, as in a real pane; the goldens are unchanged.
- **`/loop` edited with arrows or Tab** (`Unsent::take_maybe_schedule`). A submitted line whose
  text is unknown but starts like `/loop` or `/schedule` (`/lo` + Tab) pins the pod. A recalled
  history line shows no text and is still not caught.
- **Esc before a freeze** (`Unsent::reset`). Reset also returns the parser to ground, so the
  first key after a thaw is not eaten.
- **Wake keys while keys keep coming** (`event_loop`). Readiness is checked after every event, not
  only after 50 ms of quiet.
- **Keys typed while a freeze waits for a slow exit** (`event_loop` `send`). They are held, not
  sent to the exiting agent; its exit thaws the pod with them, or they go out in order when the
  wait lapses. The e2e test `TestSlowExitAfterTypingEndsPod` asserted the old behavior; with the
  owner's OK it became `TestSlowExitAfterTypingThawsWithTheKeys`.

## v0.4.0: new adapters (hermes, kimi, grok, qwen, kilo)

Written from each agent's source (hermes and kimi as installed on 2026-12-01; grok-build
@2bdd1d6, qwen-code v0.29.1, kilocode @bcf6434). Unit-tested against sample stores only.

- **Shared.** `agents/mod.rs` gains `flag_value`, `has_flag`, `PodView::pids`, `only` (two
  sessions refuse) and the SQLite `Row`/`open_ro`/`rows` moved out of codex. `config.rs`:
  top-level `idle_minutes` and `CRYOPOD_IDLE_MINUTES` now apply to claude only (was: everything
  but codex, gemini, opencode), so new agents never auto-freeze unless `[agents.<name>]` says
  so. The `config_layers` row for the unknown agent "other" changed from 10 to 0 with it.
  `help::parse` reads clap's `[<NAME>]` as an optional value (grok's `-r`).
- **hermes.** Lease in `runtime/active_sessions.json` (also under `profiles/*`), checked
  against `state.db`: Hermes keeps the start id in the lease across `/new`, `/resume`,
  `/branch` and its gateway's id swap, so a lease with no row falls back to the folder rule,
  a compressed row follows its one live child, and any other ended row refuses. The value
  flags are a built-in table (argparse help has no `<...>`); `--help` never runs.
- **kimi.** A session lock held by the pod's pid is exact and busy; else `pick` over
  `state.json` in `wd_<slug>_<hash>` folders (the slug is computed; the sha256 hash is not
  needed). `--environment(-cwd)` is dropped on resume besides the agent flags.
- **grok.** `active_sessions.json` only; no entry (or the community grok-cli) means none.
- **qwen.** `sessions/<pid>.json` (live-session registry), else the `.runtime.json` sidecar.
- **kilo.** The opencode adapter with another name and test hook (`CRYOPOD_KILO_BIN`).

### v0.4.0 review round (outside review, Gemini 4 Neon, 2026-12-01)

Thirteen findings, each with a test in `agents/tests/wave1.rs` (`review_01` to `review_13`)
or `help.rs` that failed before its fix.

- **Flags** (`agents/mod.rs`): `named` replaces `flag_value`. It stops at `--`, splits `=`,
  and treats a missing or empty value, two different values, or an attached/bundled short flag
  holding a session letter (`-rlatest`, `-yc`, `-pcoder`) as "unnamed" (refuse). `has_flag`
  stops at `--` and sees letters inside clusters. A fork flag (`--fork`, `--cloud-fork`,
  `--fork-session`) records no id and is not an unnamed resume, in opencode too.
- **help.rs:** a yargs type tag on a wrapped line makes the switch above a value flag; a
  dropped value flag never takes a following flag; a cluster holding a dropped letter is dropped.
- **Never a guessed "empty":** grok and qwen refuse when the summary or transcript is missing
  or unreadable; only grok's `num_messages: 0` or Hermes' `message_count = 0` is empty. qwen
  reads `QWEN_RUNTIME_DIR` inside a pod and looks for `<id>.jsonl` under every project.
- **hermes:** a row with a parent is never a fresh chat in the folder rule (only `live_tip`
  reaches it); `--in DIR` (another folder) and `-w` refuse; `-c NAME` is interactive.
- Changed expectations: `grok_refuses_what_it_cannot_prove` (no summary: none, was empty) and
  `qwen_falls_back_to_the_runtime_sidecar` (needs a transcript; without one: none, was empty).

### v0.4.0 review round 2

Tests `r2_01` to `r2_05` in `agents/tests/wave1.rs`, each failing first.

- **One value rule** (`help.rs` `positionals` and `clean`): after a flag that takes a value,
  the next word is its value unless it is a known flag of the agent. So `--resume -m x` keeps
  `-m x` (and stays interactive), and `-i "-- fix bug"` or a literal `--` is dropped with `-i`.
  A short cluster ending in a value flag with nothing attached (`-ym k2`, `-vq hello`) takes
  the next word too, kept or dropped with the cluster.
- **Fork switches:** `--fork=false` (yargs) is no fork; a value other than true/false refuses.
- **hermes `--in DIR`** elsewhere refuses in the folder rule: rivals are pods in this pod's
  folder, so a pod started in DIR would not count. An exact lease still works.
- Changed expectations: `review_12` (`--in` elsewhere: none, was the DIR session). The
  `QWEN_HELP` test fixture gained qwen's real `-y, --yolo` line (an unknown word after a bare
  value flag is now that flag's value).

### v0.4.0 review round 3 (final)

Tests `r3_01` to `r3_03` in `agents/tests/wave1.rs`, each failing first.

- **Value rule by shape** (`help.rs` `is_value`): after a flag that takes a value, the next
  word is its value unless it looks like a flag (`-x`, `-xyz`, `--long`, `--long=v`) or is
  exactly `--`, which ends the options. This replaces round 2's "known flag of the agent"
  test, which ate `--`, short clusters (`-vm gpt-4`) and switches missing from a flag table
  (Hermes' `--yolo`, yargs `--no-yolo`). "-- fix bug", "- hello", `-5` and paths are values.
- **Fork switches:** `--fork false`, `--no-fork` (and `--no-cloud-fork`, `--no-fork-session`)
  are off, `--fork true` is on, and the last one given wins.
- **Rivals:** a `hermes --in DIR` pod counts as a rival in every folder, since its pod file
  records only its own cwd.
- Changed expectation: `r2_05`, `qwen -i -- -m x` now resumes as `qwen --resume SID` (`--`
  ends the options), not `qwen -m x --resume SID`.

## v0.5.0: wave 2 adapters (crush, copilot, cursor-agent, goose, droid, auggie, openhands)

Written from each agent's source or shipped package (crush v0.104.0, goose v1.61 @8c075f52,
openhands CLI v1.16.0 with SDK excerpts, the closed bundles of Copilot CLI 1.0.118,
cursor-agent 2026.12.01-2cce722, droid 1.24.0 and auggie 1.2.3). None is installed here: each
is unit-tested against sample stores only. Tests in `agents/tests/wave2.rs`, each seen failing
against a stub adapter first.

- **Shared.** `Agent::preset_session` (default `None`) gives the args of the pod's first start;
  `pod/event_loop.rs` calls it only there, so a thaw (which starts from the resume command)
  never gets it. Only copilot uses it (`only_copilot_presets_a_session`; pod tests
  `copilot_pod_presets_its_session_id_once`, `copilot_pod_keeps_a_named_session`; the fake agent
  gains a `copilot` link). `new_uuid` reads `/dev/urandom`. `md5.rs` (RFC 1321 vectors) names
  cursor-agent's chat buckets. `rivals` now compares a per-agent scope: crush and auggie keep
  sessions per project (nearest `.crush`, git root), so pods in two folders of one project are
  rivals; a pod run with a flag that moves its folder or store (`elsewhere_flags`: hermes
  `--in`, crush `-c`/`-D`, auggie `-w`/`--session-dir`/..., cursor-agent `--workspace`/`-w`,
  droid `--cwd`/`-w`) counts in every folder, and its own adapter refuses.
- **Sessions written on the first prompt.** `PodView::typed` is the first key sent to this
  agent run (`Loop::first_key`, reset on every start; `None` for an adopted pane). crush,
  auggie and openhands take a new session only if it was born after that (or after the start
  when the args carry a first prompt: auggie's words, openhands `-t`/`-f`), so a one-shot run
  of the same agent in the folder (`crush run`, `auggie -p`, `openhands --headless`) while the
  pod has no session is not taken (review finding 1; tests `*_needs_a_key_typed_before_*`).
- **Switching chats in one run.** crush, cursor-agent, droid, auggie and openhands can move to
  another chat (`/new`, `/resume`, `/fork`). Besides `pick` (two new sessions refuse), each
  refuses when an older session was written since the pod started, and droid and auggie when a
  new forked child appeared (unless the pod itself started with `--fork`). Goose can only make
  a new session (`/new`, its one session switch: `session/input.rs:233-262`,
  `session/mod.rs:1183`), which `pick` refuses as a second new session (corrected in review
  round 2).
- **crush.** `.crush/crush.db` found by walking up; top-level rows only; `-s` names a session
  only by full UUID (other values are hash prefixes); empty = `message_count = 0`. The
  data-dir lock is opt-in and taken only by crush's server (`db/connect.go:77-84`,
  `backend/backend.go:549`), so it is not used. Its help (fang) prints no value names: flags
  are a built-in table.
- **copilot.** The first start adds `--session-id <uuid>` when no session flag is given and
  the run is interactive; the pod file records it. Thaw: `--session-id <id>` (copilot resumes
  it, or recreates it under that id if nothing was written), as its own `/restart` does
  (`cli-main.js`, `"--session-id",m.sessionId`). The pod's process must hold
  `inuse.<pid>.lock` in the recorded session's folder (lock name from the package's strings);
  one in another session's folder refuses. No preset and no freeze with `--cloud`,
  `--connect` or `--ahp`, whose code paths return before reading `--session-id`, nor with a
  `--config-dir` starting with `~` (review finding 2). The fake e2e agent, run as `copilot`,
  writes that lock. Copilot takes no bare words, so an unknown value flag
  makes the run pass through rather than freeze.
- **cursor-agent.** Bucket `chats/md5(path.resolve(cwd))` (`src/state/index.ts`); `meta.json`
  gives born time, `hasConversation`, `isSubagent`; empty only when the sidecar says no
  conversation and `store.db` has no blobs. `--workspace` and `-w` refuse.
- **goose.** `$XDG_DATA_HOME/goose` or `~/.local/share/goose` on macOS too (etcetera 0.11
  `choose_app_strategy` is Xdg off Windows), `GOOSE_PATH_ROOT/data` when absolute; only
  `session_type = 'user'` rows without parent or recipe; empty = no `messages` rows.
- **droid.** Born time is the file's birth time (`metadata().created()`): droid writes the
  session's first line when the TUI opens and stores no creation time. Without one from the OS
  it refuses. Folder `-<realpath with / as ->`; the start line's `cwd` must match.
- **auggie.** Project = git root (walk up to `.git`) or the folder; sessions are written only
  after the first reply, so a pod with none yet cannot freeze; `--session` with the full id.
- **openhands.** Born time = the first event file's mtime (written once; the SDK's event
  timestamps are naive local times). `waiting_for_confirmation` pins the pod: a thaw might run
  the pending action unapproved. `-t`/`-f` without `--headless` open the TUI. A long flag that
  argparse would expand (`--tas`) makes the run pass through (review finding 3).
- **cline: not added.** Interactive mode runs `backendMode: "auto"`
  (`apps/cli/src/runtime/interactive/session-runtime.ts:159-169`): with a hub up, the agent
  runs in a detached, shared hub daemon (`sdk/packages/core/src/hub/daemon/index.ts:531-540`,
  `detached: true` and `unref()`). The client's stop only sends `session.detach`
  (`hub/runtime-host/hub-runtime-host.ts:1373-1377`), and the hub's detach handler only drops
  the client from its participant list (`hub/server/handlers/session-handlers.ts:1003-1011`);
  the session and its memory stay in the hub, which has no idle exit. A freeze would free
  little and a running turn would go on unseen.
- Review (independent read-only pass): the three findings above fixed, each with a test that
  failed first. Not fixed: `Base::interactive` matches one-shot flags only whole, so a cluster
  like `cursor-agent -fp "x"` is podded (its thaw drops the cluster, so no prompt is sent
  twice); this predates wave 2.
- Changed expectations: `interactive_and_recorded` counts 16 adapters (was 9); the
  `setup_unknown` golden gains the seven alias lines; `PodView` gains `typed`.

### v0.5.0 review round 1 (outside review, Gemini, 2026-12-02)

Eight findings. Each fixed one has a test that failed before its fix.

1. **Terminal replies set the first key** (fixed). `Unsent::take_typed` is true only for a key
   (any byte outside an escape sequence) or a submitted line; capability replies, focus and
   mouse reports are not. `Loop::send` sets `first_key` from it. Tests:
   `pod::unsent::tests::typing_is_keys_not_replies_focus_or_mouse`, pod test
   `crush_pod_terminal_replies_are_not_a_first_key` (Ghostty replies plus focus in/out, then a
   script's session: no freeze).
2. **Rival slack** (fixed). `pick` lets a rival own a session born at
   `born_after(rival.started)` or later, the slack the rival itself accepts (whole-second
   `created_at`). Test `r1_02_a_rival_owns_a_session_from_its_start_second`; all wave-1 tests
   still pass.
3. **Typed filter gaps** (fixed). New `after_first_key` (crush, auggie, openhands): with no
   first key known (an adopted pane, or nothing typed yet) any session born since the start
   other than the recorded one refuses, never falling back to the recorded id; a session born
   between the start and the first key and written after the key (a switch) refuses. Tests
   `r1_03_{crush,auggie,openhands}_unknown_typing_or_a_switch_refuses`.
4. **cursor-agent `--data-dir`**: NOT A BUG. The root option is "Set the Cursor data directory
   used for project metadata" and sets `CURSOR_DATA_DIR`, which only `<dir>/projects` reads
   (`index.js`, `function c(){...CURSOR_DATA_DIR...}` and `function u(){return join(c(),"projects")}`);
   chats stay under the config dir (`function a()`: `CURSOR_CONFIG_DIR`, `XDG_CONFIG_HOME/cursor`,
   `~/.cursor`, joined with `chats` in `src/state/index.ts`). A thaw with `--data-dir` finds the
   chat where cryopod read it. Nothing changed.
5. **Subcommand words after `--`** (fixed). droid's `resume` and cursor-agent's `ls`/`resume`
   count only before `--`. Tests `r1_05_06_droid_prompt_words`, `r1_05_06_cursor_prompt_words`.
6. **`- ` prompts read as flag clusters** (fixed). `in_cluster` needs a letter right after the
   dash and no white space. It does not use help.rs's stricter `^-[A-Za-z][A-Za-z0-9]*$`: that
   would stop `-rmy-chat` (an attached value with a dash) from counting as `-r`, a resume
   cryopod would then miss. Tests `r1_06_copilot_dash_prompt_gets_the_preset` (`-i "- run the
   tests"`), `r1_06_goose_dash_text_is_a_value` (`--system "- note"`), and the auggie, droid and
   cursor-agent prompt cases.
7. **Three tests passing without their guard** (fixed). The droid and auggie child-session
   cases now have an old parent, so the child is the only new session; the droid
   older-session case keeps the birth time old (a thread-local birth-time seam replaces
   "mtime is birth" in the tests). Each was checked by removing its guard: the test then failed
   at that assertion (wave2.rs lines 1566, 1581, 1909); the guards were restored.
8. **auggie `--fork` with `--session`** (fixed). Auggie exits when `--fork` meets `--session`,
   `-c`, `-r` or `--no-session` (`bYa`, `auggie-v2.mjs:13792`); `--fork` alone makes a new
   session. So `--fork` gives no recorded id and is not an unnamed resume. Test
   `r1_06_08_auggie_dash_prompt_and_fork`.

Changed expectations: `crush_needs_a_key_typed_before_the_session`,
`auggie_needs_a_key_typed_before_the_session` and
`openhands_needs_a_key_typed_before_the_conversation` now expect a refusal (`Ambiguous`)
instead of "nothing found" when nothing was typed; both refuse to freeze.

### v0.5.0 review round 2 (outside review, Gemini, 2026-12-02)

Seven findings, checked against the code and the agents' sources. Each fixed one has a test
that failed before its fix.

1. **Attached values with a space** (fixed). Round 1's white-space guard in `in_cluster` let
   `-rmy chat`, `-Smy session` or `-D/Users/me/My Drive` miss their flag (an unnamed resume, a
   moved store), also for wave 1. The guard is gone; a letter right after the dash still makes
   "- run the tests" a value. Test `r2_01_attached_values_with_spaces_still_count` (kimi,
   hermes, grok, droid, copilot, crush `-D`/`-c`). The reverse half is a known limit, not
   fixed: `has_flag` and `named` do not know which flags take values, so a dash-word value of
   another flag (`copilot -i "-refactor"`, `crush -Hunix:///s`) can read as a session flag and
   refuse a freeze, or skip copilot's preset. That errs to the safe side; reading each
   adapter's flag table there would change the shared helpers every adapter uses.
2. **Any key set the first key** (fixed). The bound is now the first prompt sent:
   `Unsent::take_prompted` counts a submitted line whose text is known, not blank and not a
   slash command. Ctrl+L, Ctrl+C, Backspace, an erased draft, an empty Enter, a `\`-continued
   line or a recalled history line (text unknown) do not count; an unknown first prompt
   refuses. `PodView::typed` became `PodView::prompted` and `Loop::first_key` became
   `Loop::first_prompt`. Checked that no session exists before a sent line: crush creates its
   row in `sendMessageInternal`, a `!` shell line or a channel message (`ui/model/ui.go:5663-5675,
   5757-5766, 5801-5806`; the channel case has no prompt, so it refuses); auggie writes after
   the first reply; openhands on the first message. Tests
   `pod::unsent::tests::prompts_are_submitted_lines_not_keys_or_replies` (replaces round 1's
   `typing_is_keys_not_replies_focus_or_mouse`) and pod test
   `crush_pod_keys_without_a_prompt_are_not_a_first_prompt`.
3. **goose `--no-session`**: NOT A BUG. The flag belongs to `goose run` only (`RunBehavior`,
   `crates/goose-cli/src/cli.rs:357-375`); `goose session` has no such flag, so clap stops it,
   and `goose run` is never podded (`goose_args`). Nothing changed.
4. **A rival that moved to a new chat kept its old sid** (fixed). When a running pod's check
   finds no session (`None` or an error) for the current agent run, `evaluate` clears `p.sid`
   in the pod file, so other pods count it as a possible owner of new sessions. A frozen pod
   never reaches it (control requests answer "already frozen"; stale facts of another
   generation are skipped), so a frozen pod's sid stays for its thaw and for `list`. Pod test
   `pod_file_stops_claiming_a_session_it_no_longer_finds`.
5. **crush's two bounds differed** (fixed). The "older session used since the start" check
   used whole seconds while the "born since the start" check used `born_after`; both now use
   `born_after(pod.started)`, and a whole-second `updated_at` counts if its second reaches
   the bound. Test `r2_05_crush_one_bound_for_old_and_new`.
6. **goose "older session written" guard**: the code is right, the doc was wrong. Goose's only
   in-session switch is `/new` (`session/input.rs:233-262`; `session/mod.rs:1183` is the one
   place the id changes), which makes a new row that `pick` refuses. The wave-2 PORTING bullet
   and the README line now say so. No code changed.
7. **auggie `--fork` without a prompt** (fixed). `forkFrom` writes the fork's file when auggie
   starts (`auggie-v2.mjs:454`), so with `--fork` the first-prompt bound is the start, as with
   a first prompt in the args. Test `r2_07_auggie_fork_file_is_written_at_start`.

Changed expectations: round 1's `typing_is_keys_not_replies_focus_or_mouse` is replaced by the
round 2 test: a lone key (`h`, Alt+x) no longer counts, an Enter counts only with known text.

### v0.5.0 review round 3 (outside review, Gemini, 2026-12-02; last round)

Five findings; the coordinator set the rule for each. Each fix has a test that failed before it.

1. and 3. **When the first prompt counts** (fixed; rule set by harm). The first prompt is the
   first Enter on a line not known to be blank: a line with unknown text (a paste, an arrow
   edit, a recalled history line, Kitty or Alt sequences), a slash command or an Alt+key
   leftover counts; a blank Enter, keys with no Enter, a `\`-continued line, terminal
   replies, focus and mouse reports do not. So the bound may be early (more candidates, more
   refusals) but never later than the pod's real first prompt, which would skip its own
   session (finding 1: a pasted first prompt did not count, a later plain line set the bound,
   and a script's session was picked). Known limit: an Enter that started no session, then a
   one-shot run of the agent in the folder while the pod still has none: the run's session
   can be taken (README limits). Tests `pod::unsent::tests::first_prompt_is_the_first_enter_on_a_line_not_known_blank`
   (replaces round 2's `prompts_are_submitted_lines_not_keys_or_replies`) and pod test
   `crush_pod_unknown_first_prompt_keeps_its_own_session_a_candidate` (paste, then a plain line
   3 s later past the slack, then a script's session: never the script's).
2. **A running rival's sid is not trusted** (fixed). `Rival` gains `frozen` (its pod file says
   `frozen`). In `pick`, a rival that started at or before the session's birth (same
   `born_after` rule) owns it unless it is frozen with another session. Two running pods of
   one `pick`-based agent in one folder now both refuse until one is frozen (README limits);
   claude (no rivals) and the pid-exact agents (grok, qwen, copilot; hermes and kimi when
   their lease or lock names the session) are not affected. The round-2 sid clearing in
   `evaluate` became dead (a running pod's sid no longer matters to others) and was removed
   with its claude-only pod test. Tests: `r3_02_only_a_frozen_rivals_session_is_trusted`
   (crush, through `rivals()` with awake and frozen pod files) and the changed wave-1 test below.
4. **Out-of-order gathers** (fixed). Each background gather gets a number (`Loop::gathers`); the
   loop keeps the newest it acted on (`Loop::applied`). Older tick facts are dropped; an older
   check or freeze answers "newer facts came in meanwhile; try again" and does not freeze. New
   test hook `CRYOPOD_TEST_CONTROL_GATHER_DELAY` (delays only check and freeze gathers, like
   `CRYOPOD_TEST_GATHER_DELAY`). Pod test `stale_freeze_facts_do_not_freeze`. Later fix: that
   refusal hit real freezes whenever a tick's gather finished first. Ticks now start no gather
   while any gather (tick, check or freeze) is out, and the socket serves one request at a
   time, so a check or freeze always acts on the newest facts. The seq check stays as a guard.
   Pod test `a_tick_during_a_freeze_does_not_refuse_it` replaces the old one.
5. **Child guard skipped the recorded id** (fixed). auggie and droid's "new forked child"
   refusal now leaves out the pod's own recorded session, as the older-session check does.
   Tests `r3_05_auggie_thawed_fork_finds_its_recorded_child`, `r3_05_droid_thawed_fork_finds_its_recorded_child`.

Changed expectations:
- `agents::tests::pick_refuses_a_session_another_pod_may_own` (wave 1): a running rival that
  last showed another session ("R") now refuses (was: taken); a frozen rival with "R" and a
  rival started after the session still do not refuse.
- Round 2's prompt test became round 3's: `/help` + Enter and a recalled history line + Enter
  now count as the first prompt (were: not).
- Round 2's pod test `pod_file_stops_claiming_a_session_it_no_longer_finds` is removed with the
  code it tested.

### v0.5.0 review round 4 (outside review, Gemini, 2026-12-02)

Four findings. Each fixed one has a test that failed before its fix.

1. and 2. (and the Kitty/keypad Enter note) **The first prompt, by construction** (fixed). The
   line tracker answers "is there unsent text", not "was a prompt sent", and three rounds each
   found an Enter it judged wrongly (an Alt+key leftover, a `\` continuation before the dirty
   check, a line cut at 256 bytes, Enter variants that hit `unknown()`). It no longer judges
   line text for this. Two values instead:
   - the time bound is the first key (`Unsent::take_keyed`: any byte outside a terminal reply,
     focus or mouse report). No prompt can be sent before it, so it is never later than the
     real first prompt;
   - the gate "a prompt may have been sent" (`Unsent::take_may_send`) opens on any Enter (`\r`
     or `\n`, in any parser state, after a `\`, past 256 bytes) on a line that is not pristine
     (a key fed since the last reset or submit), or on any sequence the tracker does not know
     (`unknown()`, which covers Kitty and keypad Enters, but also Tab, arrows and paste
     brackets: more "maybe", the safe side).
   `Loop::first_key` and `Loop::prompt_since` (the first key once the gate opened) replace
   `Loop::first_prompt`; both reset in `start`, which the thaw also goes through.
   `PodView::prompted` became `PodView::prompt_since` and `prompted_since()` became
   `prompt_floor()`. Crush, auggie and openhands: gate closed, no new non-recorded session is
   the pod's (refusal, as before); gate open, the candidates are born at or after
   `born_after(first key)`. Known limit (README): an Enter that opened the gate but made no
   session, then a one-shot run of the agent in the folder while the pod has none. Test
   `pod::unsent::tests::first_key_and_the_prompt_gate` (replaces round 3's
   `first_prompt_is_the_first_enter_on_a_line_not_known_blank`): `\x1bp\x7f\r`, `\x1b \r`,
   `\\\x1b[A\r`, `\\\t\r`, a 300-byte line with `\` at byte 256, `fix C:\\\r`,
   `\x1b[13;129u` and `\x1bOM` open the gate; Ctrl+L, `a` + Backspace, a draft cleared with
   Ctrl+U then Enter, a pristine Enter, terminal replies, focus and mouse reports do not.
3. **A dead pod's file with a reused pid** (fixed in `rivals`). A pod process always starts
   before its agent run (and a thaw only moves the file's `started` later), so a live pid
   whose process started more than 60 s (`REUSE_SLACK`: `ps` whole seconds, clock steps) after
   the file's `started` belongs to someone else, and `rivals` leaves it out. It reads the
   process table `gather` and adopt already hold (`procs::start_time`), so no new `ps` call.
   A pid `ps` did not list (another user's process, a hidden `/proc`) cannot be inspected and
   stays a rival: the side that refuses. EPERM from `kill(pid, 0)` still counts as alive in
   `state::list`, as before. Not changed: `state::list` itself, so `cryopod list` still shows
   such a ghost until its pid exits (the same check there would drop the Go-golden list
   fixtures, whose `sleep` stand-ins start long after the fixtures' `started`, so it is not
   free). Test `r4_03_a_reused_pid_is_no_rival` (a live `sleep` as the pid).
4. **A weak pod test assertion** (fixed). `crush_pod_unknown_first_prompt_keeps_its_own_session_a_candidate`
   now asserts the refusal (`session id: ambiguous`, not frozen). The same tightening applies to
   `crush_pod_terminal_replies_are_not_a_first_key` and
   `crush_pod_keys_without_a_prompt_are_not_a_first_prompt` (both asserted only "session id").
   The other round 1 to 3 pod tests already assert their exact outcome.

Changed expectations:
- `crush_pod_keys_without_a_prompt_are_not_a_first_prompt` types `\x0cdraft\x15\r` (a draft
  cleared with Ctrl+U, then Enter on the pristine line), not `\x0cdraft` + five Backspaces +
  `\r`: under the new rule an Enter after keys opens the gate (that case is the known limit).
- `rivals()` takes the process table; the wave-1 and wave-2 test calls pass an empty one
  (nothing inspectable: every pod stays, as before).

### v0.5.0 review round 5 (outside review, Gemini, 2026-12-02)

Four findings, all in round 4's code. Each fixed one has a test that failed before its fix.

1. and 2. **Ghost detection by time** (removed). `reused()` judged a pid reused when its
   process started more than 60 s after the pod file's `started`. That arithmetic mixes clocks:
   Linux `etime` is boot-time based, so a wall clock stepped forward by more than 60 s (an NTP
   step, a VM resuming after the host slept) made every live rival look reused; and
   `procs::start_time` subtracts a snapshot's `elapsed` from the current time, so a table older
   than 60 s (adopt keeps one snapshot across slow panes) did the same. Dropping a live rival
   can pick its session, so no wall-clock rule stays. No identity rule is sound either: a pod
   shows its agent's name in `ps` (it sets argv[0]), and the file it was started from
   (`procs::exec_path`: the exec path recorded at start on macOS, `/proc/<pid>/exe` on Linux)
   may be a renamed copy, so "not named cryopod" proves nothing. Ghost detection is gone:
   `REUSE_SLACK`, `reused()` and the `rivals()` process-table parameter are removed
   (`procs::start_time` stays: adopt uses it for a pane's start). Limit in README, with how to
   clear it: a killed pod's file whose pid was reused counts as a pod in its folder until the
   file is removed. (An idea not taken: a connect to the pod file's socket that is refused
   would show no pod listens, but macOS also refuses when a listener's queue is full, so even
   that can drop a live pod.) Test `r5_01_a_stale_pod_file_still_counts_as_a_rival` (replaces
   `r4_03_a_reused_pid_is_no_rival`).
3. **Known Enter sequences skipped the gate** (fixed). `\x1b[13u`, `\x1b[13;1u` and
   `\x1b[27;1;13~` called `enter()` directly, so a crush, auggie or openhands pod in a terminal
   using the Kitty keyboard protocol or modifyOtherKeys never opened the gate. Every Enter key
   now goes through `Unsent::enter_key`, and the one rule (`gate_unless_pristine`: a key fed
   since the last reset or submit) lives in one place; `enter()` has no other caller. Ctrl+J
   uses the same rule; an Enter byte while a sequence is open (Alt+Enter, inside a string)
   still always opens it. Cases added to `pod::unsent::tests::first_key_and_the_prompt_gate`:
   `hi\x1b[13u`, `hi\x1b[13;1u`, `hi\x1b[27;1;13~`, `fix C:\\\x1b[13u` open the gate; the
   same three sequences on a pristine line do not.
4. **Tests that did not prove their claim** (fixed). New pod test
   `crush_pod_freezes_into_the_session_of_its_prompt`: a prompt sent in the pod, then the
   pod's session in the store; `freeze --force` freezes into it, names it ("(mine)") and the pod
   file records its id. `crush_pod_unknown_first_prompt_keeps_its_own_session_a_candidate` now
   asserts the exact refusal "2 crush sessions started". Both were checked by making
   `take_may_send` always false: both then failed; the code was restored.

Changed expectations: `r4_03_a_reused_pid_is_no_rival` is replaced by
`r5_01_a_stale_pod_file_still_counts_as_a_rival` (the opposite outcome, by decision); the wave-1
and wave-2 `rivals()` calls lose the table argument again.

## After v0.5.0: fixes from a five-part review (2026-12-03)

Five reviewers read v0.5.0 against the agents' own source and the pod runtime. Each fix below
has a test that failed first, except where it says otherwise.

1. **Held keys after a forced freeze that timed out.** Keys typed while a freeze waited for the
   agent were released only by the next key or tick (up to 5 min). The loop now wakes at the
   lapse. An exit that arrives while the freeze still waits finishes the freeze instead of
   sending the keys to the dead agent, and a lapse that finds the agent already exited waits for
   its exit event. Test: `held_keys_flush_when_the_freeze_lapses`. The exit at the moment of
   the lapse is a timing race with no test.
2. **Kitty key releases** (`CSI code ; mods:3 u`) counted as typed text and blocked freezes.
   They now type nothing. Test: `kitty_release_events_type_nothing`.
3. **`freeze --idle 3h --force`** froze every pod, since `--force` skips the idle check. `--force`
   now needs pod ids. Test: `freeze_rejects_force_without_ids` (not run against the old code:
   it would have force-frozen the developer's real pods).
4. **copilot `-n/--name`** stayed in the thaw command; copilot exits when `--name` meets
   `--session-id` of a session that exists. Both are dropped now.
5. **goose `/new` after resuming a session made in another folder** stores the new session
   under that folder. That folder is searched too, so the pod refuses instead of thawing the
   session it left. Test: `goose_new_after_a_resume_from_another_folder`.
6. **auggie** stamps the header when it starts and creates the file after the first reply, so a
   plain `auggie` pod refused almost every freeze ("started before your first key"). The
   first-key rule now uses the later of the header time and the file's birth time. Test:
   `auggie_header_from_startup_file_from_the_first_reply`.
7. A config file that cannot be read as TOML is still ignored, but cryopod now prints why (no
   test checks the message). `install.sh` takes `CRYOPOD_VERSION=0.5.0` without the `v`
   (checked by hand: the old script says `no release found (got '0.5.0')`, the new one
   installs it; no automated test).

8. **Terminal replies after a thaw** waited with the queued keys until the agent's output went
   quiet (300 ms or more). qwen-code gives its Kitty probe 200 ms
   (`packages/cli/src/ui/utils/kittyProtocolDetector.ts:120-123`), so after a thaw it started
   without Kitty keys and the late reply landed in its prompt. A stdin chunk made only of
   replies (DA, CPR, DECRPM, window reports, `CSI ? u`, OSC/DCS/APC strings) now goes straight
   to the agent; keys and mouse reports still wait, in order. Focus reports count as replies:
   Ghostty sends one in the same chunk as its probe answers. A reply split across chunks still
   waits. Tests: `terminal_replies_reach_a_thawing_agent_at_once` (313 ms before),
   `split_replies_table`.
9. **bash on macOS**: setup wrote `~/.bash_profile` only if it existed. A login bash reads the
   first of `.bash_profile`, `.bash_login` and `.profile`; that one now gets the block when it
   does not load `.bashrc`, and uninstall cleans all three. Test:
   `setup_bash_writes_the_login_file_bash_reads`.
10. **The user's own alias for an agent** (`alias claude='claude --model opus'`): the last line
    wins, silently. `setup` now names it and shows `alias claude='cryopod run claude <your
    flags>'`. `cryopod alias` output is unchanged (the Go goldens pin it). Test:
    `setup_warns_about_an_own_agent_alias`.

### Outside review of the fixes (Gemini 4 Neon, 2026-12-03)

Eleven items. Fixed, each with a test that failed first: Ghostty's probe answers start with a
focus report, so whole-chunk matching never fired there (now split per sequence); the reply
parser took control bytes inside a sequence as part of a reply; Kitty releases of arrows,
Delete and F-keys (`CSI 1;1:3A`, `CSI 3;1:3~`) still blocked freezes; an old auggie file copied
in with its times kept had a new birth time and could be taken (the birth time now counts only
for a header from this run); a goose session without a folder matched every folderless row;
`alias\tname=` and `alias -g name=` were not noticed. Fixed without a test: the lapse and the
agent's exit at the same moment.
Not changed: an unreadable `~/.bash_profile` is skipped like bash itself skips it ("the first
one that exists and is readable"); `CSI 1;2R` is a cursor report or Shift+F3 and passes early
either way; auggie on a file system without birth times keeps the old refusal (safe).

Round 2 (same day) found three. My round-1 goose guard turned a safe refusal into a possible
wrong chat when the recorded session has no folder (`/new` copies the empty folder); it is
reverted, and NULL from an old database is matched too (the NULL path has no test: the test
schema, like goose's, declares the column `NOT NULL`). The round-1 test that expected the
recorded id now expects a refusal. DECXCPR answers (`CSI ? row ; col R`) count as replies. The
alias note no longer fires on zsh `alias -s` or a bare `alias name`, and sees every
`name=value` on a line.

Round 3 (whole change since v0.5.0): "No release blockers found." Its one note, a ` -s ` inside
an alias value hiding the alias note, is fixed.

Left open, written in the README: cursor-agent's in-agent `/resume` into another folder's chat
(a guard across all folders would block every pod while any older chat elsewhere is in use),
and a zsh or bash function named like an agent defined after the cryopod block (zsh expands
the alias inside `goose() {`; setup cannot see lines added later).

## v0.6.0 review (2026-12-03)

v0.6.0 (`a930eef`, written with Gemini) added `status`, `pause`/`resume`, `pin`/`unpin`,
`close`/`prune` and `config`. It was tagged and pushed with CI red (`cargo fmt --check`), so
CI never ran clippy or the tests; no release was published from that tag. Its tests checked
only argument parsing. Fixed on top:

1. Formatting, and an `#[expect(clippy::trivially_copy_pass_by_ref)]` replaced by
   `skip_serializing_if = "<&bool as std::ops::Not>::not"` (the project allows no new lint
   suppressions).
2. `cryopod config set` rewrote `config.toml` from what cryopod parses, dropping comments and
   unknown lines, with a plain `fs::write`. It now copies the old file to `config.toml.bak`
   first when the rewrite would drop anything, and writes through a temp file and rename.
   Test: `set_in_keeps_a_backup_when_the_rewrite_drops_text`.
3. `cryopod close` could report "no answer from the pod: unexpected end of file" for a pod it
   did close: the pod answered and exited before the control thread wrote the answer (seen
   about 1 run in 3 under parallel tests). `Server::stop` now waits up to 2 s for that thread.
   Test: `stop_waits_for_the_answer_in_flight`.
4. Behaviour tests the commands lacked: `pause_stops_auto_freeze_until_resume`,
   `pin_keeps_a_pod_awake_until_unpin`, `close_ends_a_frozen_pod`. Each was checked by breaking
   the code it guards (the pin check, the pause check): the test then fails.

Not changed: `close --force` on an awake pod stops the agent without the freeze checks and
prints no resume command (the flag is explicit); a pinned pod also refuses a plain `freeze`.

## v0.6.1: `cryopod forget`

A pod killed without cleanup leaves its file; when its pid is reused, `list` keeps it and
freezes in its folder refuse (the process table cannot tell a pod from another program). The
README told users to `rm` the file. `cryopod forget <id>` asks the pod's socket for `status`
first and removes the file and socket only when the connection fails with "not found" or
"refused", meaning nothing listens. An answer refuses (use `close`); a timeout or an early
hang-up keeps the file, since something is there. Test: `forget_removes_a_stale_pod_file_only`
(a pod file under a live `sleep` pid is removed and leaves `list`; a live pod's file stays).

## After v0.6.1: live tests of the top agents

Live tmux runs on 2026-12-04 (docs/live-tests.md) of Claude Code, Codex, Gemini CLI and
opencode found three thaw bugs; Gemini 4 Neon then reviewed the fixes twice.

1. Codex 0.162 opened on an update menu with "Update now" selected, so an Enter that thaws
   would run its installer. The thaw adds `-c check_for_update_on_startup=false`, only when
   `codex resume --help` lists `-c` or `--config` as a flag that takes a value, and once (a
   thawed pod's args already hold it). Tests: `codex_thaw_turns_off_the_update_menu_when_resume_takes_c`,
   `codex_update_switch_once_per_resume_and_only_as_a_config_flag`.
2. opencode's update dialog ate the thaw key. New `Agent::thaw_env`, set on a thaw only:
   `OPENCODE_DISABLE_AUTOUPDATE=1`. Test: `opencode_thaw_turns_off_its_update_dialog`.
3. Gemini 0.72 deleted a cancelled, unanswered chat as the freeze stopped it; the thaw's
   `--resume` failed and the pod ended. New `Agent::session_gone`, asked after the agent exits
   on a freeze: when Gemini's chats folder reads in full and no chat names the session, the
   frozen screen says the chat was deleted and a key starts a new one. Anything unreadable means
   "cannot tell" and keeps the resume. Keys typed during a slow freeze no longer thaw into the
   new chat. Tests: `gemini_thaw_starts_a_new_chat_when_gemini_deleted_it`,
   `keys_held_at_a_slow_freeze_do_not_open_a_new_chat_when_the_chat_was_deleted`, and unit tests.
4. A safety net for any agent: one that exits with an error within 10 s of a thaw no longer ends
   the pod. The pod freezes back to the same resume command with the agent's message on screen;
   a key tries again. Test: `a_resume_that_fails_at_once_keeps_the_pod`.
5. On a loaded Mac `opencode session list` took 31 to 40 s, past the 30 s deadline, and a freeze
   said "session id: not found". It now says the list did not answer. Test:
   `opencode_slow_session_list_says_it_timed_out`.

New command: `cryopod audit` (read-only): the agents running now, their memory, and which run
outside cryopod. Frozen pods count on their own; agent-named helpers (`claude
--chrome-native-host`, codex's `app-server`) get no row. Agents that run as `node` or `bun`
scripts (gemini, qwen) are named by their script; Python agents (hermes) are not listed yet.

A second review (a Claude reviewer, Gemini's quota being used up) of the safety net found: a
failed resume left the pod file with an empty sid (a frozen pod with no sid blocks its rivals'
freezes), and a terminal reply on the frozen screen counted as a key, so a fast-failing resume
could loop. The pod now goes back to the frozen record as it was, and terminal replies never
thaw. Keys typed while a fast freeze waits are dropped when the agent deleted its chat.
Tests: `a_resume_that_fails_at_once_keeps_the_pod` (extended),
`keys_typed_during_a_fast_freeze_do_not_open_a_new_chat_when_the_chat_was_deleted`. Left as
is: an agent quit with an error code within 10 s of a thaw also shows the failed-resume screen
(q closes); `cryopod thaw` reports success before the agent can fail.

README: shortened; the per-agent session details moved to docs/sessions.md.
