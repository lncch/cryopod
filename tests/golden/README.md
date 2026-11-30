# Golden outputs from cryopod Go v0.2.1

These files are the byte-for-byte reference the Rust port is compared against. They were captured
from the Go v0.2.1 binary (`go build -o cp-go .` at the repo root).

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
| `list.txt` | `cryopod list` over 4 pod files (below), times relative to now |
| `list.json` | `cryopod list --json` over the same 4 pods with fixed absolute times |
| `alias.txt`, `alias_fish.txt` | `cryopod alias`, `cryopod alias --fish` with `PATH` holding only fake `claude` and `codex` |
| `setup_zsh.txt`, `setup_bash.txt`, `setup_fish.txt` | `SHELL=/bin/<sh> cryopod setup </dev/null` (not a terminal: prints the block, writes nothing) |
| `setup_unknown.txt` | the same with `SHELL=/bin/tcsh` |
| `setup_zsh_yes.txt`, `setup_zsh_again.txt` | `cryopod setup --yes` twice with `SHELL=/bin/zsh` (first adds, second says already set up) |
| `adopt_dry_run.txt` | `cryopod adopt --dry-run` against fake `herdr`, `tmux`, `claude` (`fixtures/`) and four stand-in agents |

The four pods behind `list.*` are built by `tools.py mkstate` from the real Go-written files in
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
3. `list.txt` ages (`10 min`, `1 h 30 min`, `1 min`) come from times set a fixed distance
   before the run. They are exact unless a run takes more than about 30 s.
4. `setup_*.txt`: the temp HOME becomes `<HOME>`.
5. `adopt_dry_run.txt`: the absolute path of the binary becomes `<CRYOPOD>`, and everything from
   the line `Plain terminal tabs` on is cut, because that section lists whatever agents the machine
   happens to run outside herdr and tmux.

## Fixtures

`fixtures/` holds the fake `herdr`, `tmux` and `claude` scripts and the screens copied from the
`internal/adopt` tests. `adopt` runs only against these, with `PATH=<fixtures>:/usr/bin:/bin`;
it never touches the real herdr or tmux. The four stand-in agents are the e2e fake agent
(`tests/e2e/testdata/fakeagent`) copied as `claude`, started detached (parent init) so they are not
"already under a pod" when the capture itself runs inside a pod. Their transcripts are dated
2020, so they count as idle. Expected rows: pane `w1:p1` and tmux `%3` would adopt, `w1:p2` is busy,
`w1:p3` has unsent text.

`tests/fixtures/pods/` holds real pod files: `awake.json`, `frozen.json` and
`never-frozen-no-args.json` were written by the Go v0.2.1 binary through the e2e harness
(`CAPTURE_PODS=<dir> go test -run TestCapturePodFixtures`). `args-null.json` was written by Go's
own `state.Save` with nil slices, because the running pod never writes `"args":null` (it writes
`[]`); this is the shape the spec asks Rust to read. `"resume":null` is in every awake file.
