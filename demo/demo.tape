# Records the demo with the fake agent from tests/e2e/testdata/fakeagent, so no real Claude runs.
# Build:  cargo build --release && cp target/release/cryopod $DEMO_BIN/ && (cd tests/e2e && go build -o $DEMO_BIN/claude ./testdata/fakeagent)
# Record: DEMO_BIN=<dir> vhs demo/demo.tape   (run from the repo root)
Output demo/demo.gif
Set Shell "bash"
Set FontSize 14
Set Width 1000
Set Height 560
Set Padding 12
Set Theme "Catppuccin Mocha"

Hide
Type 'export PATH=$DEMO_BIN:$PATH CLAUDE_CONFIG_DIR=$(mktemp -d) CRYOPOD_STATE=$(mktemp -d) FAKE_LOG=$(mktemp) XDG_CONFIG_HOME=$(mktemp -d) PS1="$ "'
Enter
Type "bash demo/drive.sh & sleep 0.5; tmux -L cryodemo attach -t d"
Enter
Show
Sleep 26s
