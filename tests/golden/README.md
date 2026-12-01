# Golden outputs from cryopod Go v0.2.1

These files are the byte-for-byte reference the Rust port is compared against. They were captured
from the Go v0.2.1 binary (`go build -o cp-go .` at the root of a `v0.2.1` tag checkout; the Go
source is no longer on main).

## Regenerate or compare

    tests/golden/capture.sh <absolute path to cryopod> <output dir>
    diff -r -x README.md -x capture.sh -x tools.py -x fixtures -x frozen_screen.bin tests/golden <output dir>

`capture.sh` writes every file below except `frozen_screen.bin`. Every command runs under `env -i`
with `HOME`, `XDG_CONFIG_HOME`, `XDG_STATE_HOME`, `XDG_CACHE_HOME`, `CRYOPOD_STATE` and
`CLAUDE_CONFIG_DIR` in a fresh temp dir, so the owner's real `~/.claude` and state dir are never
touched. Stand-in processes are killed and the temp dir is removed on exit.

Frozen screen (needs Go, fake agent, a PTY):

    cd tests/e2e
    CRYOPOD_BIN=<abs path> go test -count=1 -run TestGoldenFrozenScreen .          # compare
    UPDATE_GOLDEN=1 CRYOPOD_BIN=<abs path> go test -count=1 -run TestGoldenFrozenScreen .   # rewrite

## Files and commands

| File | Command (PATH, state and HOME isolated) |
|---|---|
| `frozen_screen.bin` | fake agent (session title `fake chat`), 80x24 PTY, `cryopod freeze <id> --force`; bytes from the screen reset sequence through the last 3 spaces |
| `list_empty.txt`, `list_empty.json` | `cryopod list`, `cryopod list --json` on an empty state dir |
| `list.txt` | `cryopod list` over 5 pod files (below), times relative to now |
| `list.json` | `cryopod list --json` over the same 5 pods with fixed absolute times |
| `alias.txt`, `alias_fish.txt` | `cryopod alias`, `cryopod alias --fish` with `PATH` holding only fake `claude` and `codex` |
| `setup_zsh.txt`, `setup_bash.txt`, `setup_fish.txt` | `SHELL=/bin/<sh> cryopod setup </dev/null` (not a terminal: prints the block, writes nothing) |
| `setup_unknown.txt` | the same with `SHELL=/bin/tcsh` |
| `setup_zsh_yes.txt`, `setup_zsh_again.txt` | `cryopod setup --yes` twice with `SHELL=/bin/zsh` (first adds, second says already set up) |
| `adopt_dry_run.txt` | `cryopod adopt --dry-run` against fake `herdr`, `tmux`, `claude` (`fixtures/`) and stand-in agents |
| `adopt_apply.txt` | the real `cryopod adopt` (not dry) against the same fakes: stops the agents, then reports |
| `adopt-typed.txt` | what the fake `herdr` and `tmux` logged as received from that run: the exact command adopt types into each pane (a leading space is part of it) |
| `adopt_plain_tabs.txt` | the `Plain terminal tabs` header and the line of one stand-in agent that is in no pane (started detached, killed by pid at exit) |
| `version.txt` | `cryopod version` shape: only the prefix `cryopod ` is compared, the number is the build's own; capture.sh fails if the output is not `cryopod <digit>...` |

The five pods behind `list.*` are built by `tools.py mkstate` from the real Go-written files in
`tests/fixtures/pods/`, with these edits: titles, `mb`, times, `why_awake`, `cwd`, `id` set to a
live stand-in pid, `socket` to a dead path, `child` 0. Roles go to the pids in the order of their
text, which is the order `list` reads the files.

## Mask rules (everything not listed here is exact)

1. Frozen screen: `Frozen at <Mon 15:04>` becomes `Frozen at <DAY HH:MM>` and `about <N> MB`
   becomes `about <N> MB` (regexes `Frozen at [A-Z][a-z]{2} \d\d:\d\d` and `about \d+ MB`). The
   Go code has no test clock, so the time and the measured memory are masked in the capture and
   in the comparison. The reset sequence, title escape, line breaks and wording are exact.
2. Pod ids and pids (`list.*`, `adopt_dry_run.txt`): live pids become `1000001..1000004` in the
   order of the roles. In `list.txt` the ID column is right-aligned to 7, so leading spaces
   before the id are replaced too (the real width of a pid varies).
3. `list.txt` ages come from times set a fixed distance before the run. `list` formats an age as
   `N s` below one minute (seconds truncated), `N min` below one hour (minutes floored), else
   `H h M min` (the v0.2.1 Go `internal/cli/list.go` calling `pod.Ago`; the Rust port matches it). The rows sit inside their buckets:
   630 s gives `10 min`, 90 s gives `1 min`, 5430 s gives `1 h 30 min` (each tolerates a run of
   30 s or more), and 20.25 s gives `20 s` (the pods file is built right before the run, which
   must take under 0.75 s). A pod with zero times shows `?`.
4. `setup_*.txt`: the temp HOME becomes `<HOME>`.
5. `adopt_*.txt`: the absolute path of the binary becomes `<CRYOPOD>`, the capture temp dir becomes
   `<WORK>`, pids become `1000001..1000005` by role. In `adopt_dry_run.txt` and `adopt_apply.txt`
   everything from the line `Plain terminal tabs` on is cut, because that section lists whatever
   agents the machine happens to run outside herdr and tmux; `adopt_plain_tabs.txt` keeps only the
   header and our own stand-in's line. `lsof` (in `/usr/sbin` on macOS) must be on the adopt PATH
   for the `in <cwd>` part of that line.
6. `list.*` pods: `bin`, `cwd` and `home` are rewritten to `/fixture/...` so the goldens do not
   depend on the machine that wrote the fixture files.
7. `wake_on_focus` is pinned off: the frozen-screen test runs with `XDG_CONFIG_HOME` pointing at an
   empty temp dir (no `config.toml`), asserts that, and fails if a focus-reporting sequence follows
   the screen. The golden has none.

## Fixtures

`fixtures/` holds the fake `herdr`, `tmux` and `claude` scripts and the screens copied from the
Go v0.2.1 `internal/adopt` tests. `adopt` runs only against these, with `PATH=<fixtures>:/usr/bin:/bin`;
it never touches the real herdr or tmux. The four stand-in agents are the e2e fake agent
(`tests/e2e/testdata/fakeagent`) copied as `claude`, started detached (parent init) so they are not
"already under a pod" when the capture itself runs inside a pod. Their transcripts are dated
2020, so they count as idle. Expected rows: pane `w1:p1` and tmux `%3` would adopt, `w1:p2` is busy,
`w1:p3` has unsent text.

`tests/fixtures/pods/` holds real pod files: `awake.json`, `frozen.json` and
`never-frozen-no-args.json` were written by the Go v0.2.1 binary through the e2e harness
(`CAPTURE_PODS=<dir> go test -run TestCapturePodFixtures`). `args-null.json` is written by Go's
own `state.Save` with nil slices (`go run tests/golden/gen_args_null.go tests/fixtures/pods/args-null.json`
from the root of a `v0.2.1` tag checkout, because the Go module was removed from main in v0.3.0; the
committed file is the result and needs no regeneration), with `started` carrying nanoseconds and an offset like `time.Now()`; a running pod never writes
`"args":null` (it writes `[]`), but this is the shape the spec asks Rust to read. `"resume":null` is in every awake file.
