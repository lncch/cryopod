#!/bin/bash
# Used by live.tape: a real Claude Code session in ~/acme-api is frozen and thawed by cryopod.
# Needs CRYOPOD_STATE set to a fresh temp dir, so the demo can never touch your real pods.
# Prep once: mkdir ~/acme-api, run claude there and trust the folder.
set -u
case "${CRYOPOD_STATE:-}" in
"" | "$HOME"/.local/state/cryopod*) echo "set CRYOPOD_STATE to a fresh temp dir" >&2; exit 1 ;;
esac
P="$HOME/acme-api"
[ -d "$P" ] || { echo "no $P" >&2; exit 1; }
# a plain status line and no hooks, so the recording shows no personal setup
S="$CRYOPOD_STATE/settings.json"
printf '{"statusLine":{"type":"command","command":"true"},"disableAllHooks":true}\n' > "$S"
T="tmux -L cryolive"
$T kill-server 2>/dev/null
$T -f /dev/null new-session -d -s d -x 120 -y 34 -c "$P" "bash --norc --noprofile"
$T set -g default-command "bash --norc --noprofile"
$T set -g status off
$T set -g focus-events on
$T set -g pane-border-style fg=colour240
$T split-window -v -l 32% -t d:0.0 -c "$P"
for p in 0 1; do
	$T send-keys -t d:0.$p "export PS1='\$ ' CRYOPOD_TICK=2s; alias claude='cryopod run claude --settings $S --permission-mode default'; clear" Enter
done
sleep 1

# types like a person, one key at a time
say() {
	local pane=$1 s=$2 i
	for ((i = 0; i < ${#s}; i++)); do
		$T send-keys -t "d:0.$pane" -l "${s:i:1}"
		sleep 0.03
	done
	sleep 0.3
	$T send-keys -t "d:0.$pane" Enter
}

# waits until the pane shows text matching a pattern (60 s at most)
until_pane() {
	local pane=$1 pat=$2 n=0
	until $T capture-pane -p -t "d:0.$pane" | grep -qE "$pat"; do
		sleep 0.2
		n=$((n + 1))
		[ $n -lt 300 ] || return 1
	done
}

say 0 "claude"
until_pane 0 "for shortcuts"
sleep 1
say 0 "Remember the code word: walrus. Reply with only the word: ok"
until_pane 0 "(⏺|●) ok"
until_pane 0 "\\? for shortcuts" # Claude is idle again
sleep 3                            # the pod's next check sees it idle
say 1 "cryopod list"
sleep 2.5
say 1 "cryopod freeze --idle 0s"
until_pane 0 "Press any key to thaw"
sleep 1
say 1 "cryopod list"
sleep 4
$T send-keys -t d:0.0 Enter # any key thaws
until_pane 0 "for shortcuts"
sleep 1.5
say 0 "What was the code word? Reply with only the word."
