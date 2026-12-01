#!/bin/bash
# footprint.sh <cryopod binary>: memory of one idle pod (macOS only).
#
# Method: start `cryopod run claude` around the e2e fake agent in a private tmux server
# (120x30, no user config) with CRYOPOD_TICK=5s, read `phys_footprint` of the pod process with
# footprint(1) at 20 s and again at 60 s (steady state: 11 or more ticks, each a ps snapshot
# and a session lookup), then kill that server. Three runs; prints each run, median_20s_kb=<n>,
# the machine's process count, and, as the last line, median_kb=<n> (the 60 s steady state,
# the gated number). The pod is the process whose executable (lsof txt) is the binary under test.
# Never touches the default tmux server, ~/.claude or the real cryopod state dir.
set -euo pipefail

[ $# -eq 1 ] || { echo "usage: $0 <cryopod binary>" >&2; exit 2; }
[ -x "$1" ] || { echo "$0: $1: not an executable" >&2; exit 2; }
command -v footprint >/dev/null || { echo "$0: needs macOS footprint(1)" >&2; exit 2; }

repo=$(cd "$(dirname "$0")/.." && pwd)
# Short base: socket paths must fit macOS's 104-byte limit.
base=/private/tmp/claude-$(id -u)
mkdir -p "$base"
work=$(mktemp -d "$base/fp.XXXX")
servers=()
cleanup() {
	for s in "${servers[@]}"; do
		tmux -L "$s" kill-server 2>/dev/null || true
		rm -f "${TMUX_TMPDIR:-/tmp}/tmux-$(id -u)/$s" # kill-server leaves the socket file
	done
	rm -rf "$work"
}
trap cleanup EXIT

mkdir -p "$work/bin" "$work/home"
cp "$1" "$work/bin/cryopod"
(cd "$repo/tests/e2e" && go build -o "$work/bin/claude" ./testdata/fakeagent)
pod_exe=$(cd "$work/bin" && pwd -P)/cryopod

# exe_of <pid>: the process's executable (its first txt mapping); empty once it is gone.
exe_of() {
	lsof -a -p "$1" -d txt -Fn 2>/dev/null | awk '/^n/{print substr($0, 2); exit}' || true
}

# kids <pid>: the pid and all its descendants.
kids() {
	echo "$1"
	for c in $(pgrep -P "$1" || true); do kids "$c"; done
}

# fp_kb <pid>: phys_footprint in KB.
fp_kb() {
	local bytes
	bytes=$(footprint -f bytes --noCategories "$1" | awk '/phys_footprint:/{print $2; exit}')
	echo $((bytes / 1024))
}

runs=()
runs20=()
for i in 1 2 3; do
	srv="fp$$-$i"
	servers+=("$srv")
	tmux -L "$srv" -f /dev/null new-session -d -s m -x 120 -y 30 \
		"exec env -i HOME=$work/home PATH=$work/bin:/usr/bin:/bin TERM=xterm-256color \
		CLAUDE_CONFIG_DIR=$work/claude-$i CRYOPOD_STATE=$work/state FAKE_LOG=$work/fake-$i.log \
		CRYOPOD_TICK=5s $work/bin/cryopod run claude"
	sleep 20
	pane=$(tmux -L "$srv" list-panes -F '#{pane_pid}')
	tree=$(kids "$pane")
	pod=""
	for p in $tree; do
		exe=$(exe_of "$p")
		if [ "$exe" = "$pod_exe" ]; then pod=$p; break; fi
	done
	[ -n "$pod" ] || { echo "$0: run $i: no pod process found under pane $pane (tree: $tree)" >&2; exit 1; }
	kb20=$(fp_kb "$pod")
	sleep 40
	kb=$(fp_kb "$pod")
	echo "run $i: pid $pod phys_footprint ${kb20} KB at 20 s, ${kb} KB at 60 s"
	runs20+=("$kb20")
	runs+=("$kb")
	tmux -L "$srv" kill-server
	# The pod forwards the hangup to the agent. After 3 s, kill by pid only what is still ours:
	# a process whose executable lives in $work (a reused pid would not).
	sleep 3
	for p in $tree; do
		exe=$(exe_of "$p")
		case "$exe" in "$(dirname "$pod_exe")"/*) kill -9 "$p" 2>/dev/null || true ;; esac
	done
done

echo "median_20s_kb=$(printf '%s\n' "${runs20[@]}" | sort -n | sed -n 2p)"
echo "processes=$(ps -ax | wc -l | tr -d ' ')"
median=$(printf '%s\n' "${runs[@]}" | sort -n | sed -n 2p)
echo "median_kb=$median"
