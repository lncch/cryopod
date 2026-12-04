# Records the README demo with a real Claude Code session (see drive-live.sh for the prep).
# Record: vhs demo/live.tape   (run from the repo root; uses your Claude login)
# Then cut the blank wait while Claude starts (here 1.6 s to 7.2 s):
#   ffmpeg -i raw.gif -filter_complex "[0:v]trim=0:1.6,setpts=PTS-STARTPTS[a];[0:v]trim=start=7.2,setpts=PTS-STARTPTS[b];[a][b]concat=n=2:v=1[c];[c]split[x][y];[x]palettegen=stats_mode=diff[p];[y][p]paletteuse=dither=none" demo/live.gif
Output demo/live.gif
Set Shell "bash"
Set FontSize 15
Set Width 1200
Set Height 740
Set Padding 12
Set Theme "Catppuccin Mocha"
Set PlaybackSpeed 1.3

Hide
Type 'export CRYOPOD_STATE=$(mktemp -d) PS1="$ "'
Enter
Type "bash demo/drive-live.sh & sleep 0.5; tmux -L cryolive attach -t d"
Enter
Show
Wait+Screen@120s /(⏺|●) walrus/
Sleep 3s
