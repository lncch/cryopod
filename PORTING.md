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
- Save: unique `<id>.<pid>-<n>.tmp` (mode 0600, `create_new`), `fsync`, rename; the temp file is
  removed on every failure. Go did not fsync; this is an addition.
- Socket: same path rules (`pods/<id>.sock`, else `$TMPDIR/cryopod-<uid>/<id>.sock` when over 100
  bytes; dir not a symlink, owned by the user, tightened to 0700), file 0600, path recorded in the
  pod file, one JSON line each way, one connection at a time, 64 KB request cap, 10 s read deadline,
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

- **Read deadline is per read**, not absolute as in Go (`set_read_timeout`): a client that drips
  bytes can hold the one-at-a-time loop longer than 10 s. Upgrade if pods ever face untrusted peers.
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

Go `unsent_test.go` -> `src/pod/unsent.rs` (8 tests, 47 table rows run whole and one byte at a time,
14 sent-line rows, Ghostty capture, line cap, OSC cap, Esc-then-type split). Go `safety_test.go` ->
`src/pod/safety.rs` (8 tests: order of all refusals, Force, pinned without reason, busy-known idle
reference, transcript activity, epoch fallback, frozen reason strings, `ago`). Go's `printable` and
`ShellQuote` test belongs to later tasks.

- **Types**: `Input.last_key`/`last_output` are `Option<SystemTime>` (Go: zero time); `find_err` is
  the error text; `busy_shells`/`agent_children` are counts (Go: pid slices; only `len` was read).
  `Check` returns `Option<String>` (None = may freeze). `Force` is an enum.
- **Idle in the future**: a last-use time after `now` counts as an idle of zero (Go: negative);
  the two differ only when `idle_for` is zero.
- **Line text**: a line cut inside a UTF-8 character (256-byte cap) is read lossily; Go copied the bytes.
- **Dead-code expectation** on both files until the pod loop and freeze (Tasks 7-9) call them.
