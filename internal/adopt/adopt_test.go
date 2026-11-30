package adopt

import (
	"bytes"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"syscall"
	"testing"
	"time"

	"github.com/lncch/cryopod/internal/agents"
	"github.com/lncch/cryopod/internal/procs"
)

const claudeHelp = `Usage: claude [options] [command] [prompt]

Options:
  -r, --resume [value]                  Resume a conversation by session ID
  --append-system-prompt <prompt>       Append a system prompt
  --model <model>                       Model for the current session
`

// orphanClaudes returns the pids of processes named claude whose parent is init.
func orphanClaudes() map[int]bool {
	m := map[int]bool{}
	out, _ := exec.Command("ps", "-axo", "pid=,ppid=,command=").Output()
	for _, l := range strings.Split(string(out), "\n") {
		var pid int
		if f := strings.Fields(l); len(f) == 3 && f[1] == "1" && f[2] == "claude" {
			fmt.Sscan(f[0], &pid)
			m[pid] = true
		}
	}
	return m
}

// TestMain lets the test binary stand in for an agent (sleeps) or for a pod (runs an agent child).
func TestMain(m *testing.M) {
	switch {
	case os.Getenv("STUB_SLEEP") != "":
		time.Sleep(5 * time.Minute)
		return
	case os.Getenv("STUB_POD") != "":
		c := exec.Command(os.Getenv("STUB_POD"))
		c.Args = []string{"claude"}
		c.Env = []string{"STUB_SLEEP=1"}
		c.Run()
		return
	}
	before := orphanClaudes()
	code := m.Run()
	// Guard: no stand-in claude (a copy of this test binary) may outlive its test.
	// Only orphans that are new since start and run adopt.test count; a user's own orphans do not.
	time.Sleep(200 * time.Millisecond)
	for pid := range orphanClaudes() {
		if before[pid] {
			continue
		}
		if o, _ := exec.Command("lsof", "-p", fmt.Sprint(pid), "-Fn").Output(); strings.Contains(string(o), "/adopt.test") {
			fmt.Fprintf(os.Stderr, "LEAK: orphan stand-in claude process %d left behind\n", pid)
			code = 1
		}
	}
	os.Exit(code)
}

type env struct{ dir string }

// setup puts fake herdr, tmux and claude on PATH. Fixtures are files in dir; commands received go to dir/log.
func setup(t *testing.T) env {
	dir := t.TempDir()
	t.Setenv("PATH", dir+":/usr/bin:/bin")
	t.Setenv("FIX", dir)
	t.Setenv("CRYOPOD_STATE", t.TempDir())
	write := func(name, body string) {
		if err := os.WriteFile(filepath.Join(dir, name), []byte(body), 0o755); err != nil {
			t.Fatal(err)
		}
	}
	write("claude", "#!/bin/sh\ncat <<'X'\n"+claudeHelp+"X\n")
	write("herdr", `#!/bin/sh
case "$1 $2" in
"agent list") cat "$FIX/agents.json" ;;
"pane process-info") cat "$FIX/pi_$4.json" ;;
"pane read") [ "$4 $5 $6 $7" = "--source visible --format ansi" ] || exit 2; cat "$FIX/screen_$3" ;;
*) echo "$@" >> "$FIX/log" ;;
esac
`)
	write("tmux", `#!/bin/sh
case "$1" in
list-panes) cat "$FIX/tmux_panes" ;;
capture-pane) [ "$2 $3 $4" = "-e -p -t" ] || exit 2; cat "$FIX/screen_$5" ;;
*) echo "$@" >> "$FIX/log" ;;
esac
`)
	old := cryopodCmd
	cryopodCmd = func() string { return "/opt/cryopod" }
	t.Cleanup(func() {
		cryopodCmd = old
		findInfo = func(a agents.Agent, v agents.PodView) (*agents.Info, error) { return a.Find(v) }
	})
	return env{dir}
}

func (e env) file(t *testing.T, name, body string) {
	t.Helper()
	if err := os.WriteFile(filepath.Join(e.dir, name), []byte(body), 0o644); err != nil {
		t.Fatal(err)
	}
}

func (e env) log() string { b, _ := os.ReadFile(filepath.Join(e.dir, "log")); return string(b) }

// agent starts a stand-in named claude and reaps it when it dies.
func agent(t *testing.T, args ...string) int {
	c := exec.Command(os.Args[0])
	c.Args = append([]string{"claude"}, args...)
	c.Env = []string{"STUB_SLEEP=1"}
	c.SysProcAttr = &syscall.SysProcAttr{Setpgid: true}
	if err := c.Start(); err != nil {
		t.Fatal(err)
	}
	go c.Wait()
	t.Cleanup(func() { syscall.Kill(-c.Process.Pid, syscall.SIGKILL) }) // whole group: a pod's agent child too
	return c.Process.Pid
}

func infoFor(m map[int]*agents.Info) {
	findInfo = func(_ agents.Agent, v agents.PodView) (*agents.Info, error) { return m[v.Child], nil }
}

func idle(sid string) *agents.Info {
	return &agents.Info{SID: sid, BusyKnown: true, Active: time.Now().Add(-10 * time.Minute)}
}

func herdrFixtures(t *testing.T, e env, panes map[string]int) {
	var rows []string
	for id, pid := range panes {
		rows = append(rows, fmt.Sprintf(`{"agent":"claude","pane_id":"%s","agent_status":"idle"}`, id))
		e.file(t, "pi_"+id+".json", fmt.Sprintf(`{"id":"x","result":{"process_info":{"foreground_processes":[{"pid":%d,"argv0":"claude","argv":["claude"],"cwd":"/w"}]}}}`, pid))
	}
	e.file(t, "agents.json", `{"id":"x","result":{"agents":[`+strings.Join(rows, ",")+`]}}`)
}

func byPane(cs []Candidate) map[string]Candidate {
	m := map[string]Candidate{}
	for _, c := range cs {
		m[c.Pane] = c
	}
	return m
}

func TestHerdrCandidates(t *testing.T) {
	e := setup(t)
	p1, p2, p3 := agent(t), agent(t), agent(t)
	herdrFixtures(t, e, map[string]int{"w1:p1": p1, "w1:p2": p2, "w1:p3": p3})
	infoFor(map[int]*agents.Info{p1: idle("S1"), p2: {SID: "S2", BusyKnown: true, Busy: true, Active: time.Now().Add(-time.Hour)}, p3: idle("S3")})
	e.file(t, "screen_w1:p1", "some output\n│ ❯ │\n")
	e.file(t, "screen_w1:p2", "❯\n")
	e.file(t, "screen_w1:p3", history+rule+"\n❯ hello\n"+rule+"\n")
	cs, err := Find()
	if err != nil {
		t.Fatal(err)
	}
	m := byPane(cs)
	if c := m["w1:p1"]; c.Skip != "" || c.Command != "/opt/cryopod run claude --resume S1" || c.PID != p1 || c.Mux != "herdr" {
		t.Errorf("p1: %+v", c)
	}
	if c := m["w1:p2"]; c.Skip != "the agent is busy" {
		t.Errorf("p2: %+v", c)
	}
	if c := m["w1:p3"]; c.Skip != "may have unsent text" {
		t.Errorf("p3: %+v", c)
	}
}

func TestSkipRules(t *testing.T) {
	e := setup(t)
	recent, noSID, other := agent(t), agent(t), agent(t)
	herdrFixtures(t, e, map[string]int{"a": recent, "b": noSID, "c": other})
	infoFor(map[int]*agents.Info{recent: {SID: "R", BusyKnown: true, Active: time.Now().Add(-30 * time.Second)}, other: idle("O")})
	e.file(t, "screen_c", "❯\n")
	cs, _ := Find()
	m := byPane(cs)
	if !strings.HasPrefix(m["a"].Skip, "used 30 s ago") && !strings.HasPrefix(m["a"].Skip, "used 3") {
		t.Errorf("recent: %q", m["a"].Skip)
	}
	if m["b"].Skip != "session id unknown" {
		t.Errorf("no sid: %q", m["b"].Skip)
	}
	if m["c"].Skip != "" {
		t.Errorf("ok: %q", m["c"].Skip)
	}
	if !promptEmpty("x\n| ❯\n") || promptEmpty("no prompt here") || promptEmpty("❯\n❯ hi") {
		t.Error("promptEmpty")
	}
}

const rule = "──────────────────────────────"

const history = "❯ reply with only the word: pineapple\n\n⏺ pineapple\n\n✻ Crunched for 3s\n\n"

func TestPromptRealCaptures(t *testing.T) {
	status := "\n  ? for shortcuts\n  Opus  ctx 12%\n"
	cases := []struct {
		name, screen string
		empty        bool
	}{
		{"empty box with history", history + rule + "\n❯ \n" + rule + status, true},
		{"draft in box", history + rule + "\n❯ half typed\n" + rule + status, false},
		{"permission dialog", history + "Do you want to proceed?\n❯ 1. Yes\n  2. No\n", false},
		{"permission dialog in box", history + rule + "\nDo you want to proceed?\n❯ 1. Yes\n  2. No\n" + rule + status, false},
		{"no border, history then empty", history + "❯ \n", true},
	}
	for _, c := range cases {
		if got := promptEmpty(c.screen); got != c.empty {
			t.Errorf("%s: got %v", c.name, got)
		}
	}
}

func TestPlainTerminalTab(t *testing.T) {
	e := setup(t)
	pid := agent(t, "--model", "opus")
	e.file(t, "agents.json", `{"id":"x","result":{"agents":[]}}`)
	e.file(t, "tmux_panes", "")
	infoFor(map[int]*agents.Info{pid: idle("P1")})
	old := inMuxOrAgent
	inMuxOrAgent = func(procs.Table, int) bool { return false } // the test itself runs under herdr and claude
	defer func() { inMuxOrAgent = old }()
	cs, _ := Find()
	var got *Candidate
	for i, c := range cs {
		if c.PID == pid {
			got = &cs[i]
		}
	}
	if got == nil || got.Mux != "terminal" || got.Skip != PlainTab || got.Command != "/opt/cryopod run claude --model opus --resume P1" {
		t.Fatalf("%+v", got)
	}
	var out bytes.Buffer
	Report([]Candidate{*got}, false, false, &out)
	if !strings.Contains(out.String(), "Plain terminal tabs") || !strings.Contains(out.String(), got.Command) || e.log() != "" {
		t.Errorf("out: %s log %q", out.String(), e.log())
	}
	if Apply(*got) == nil {
		t.Error("Apply must refuse a plain tab")
	}
}

func TestControlCharsSkip(t *testing.T) {
	e := setup(t)
	pid := agent(t, "--append-system-prompt", "a\x1bb")
	herdrFixtures(t, e, map[string]int{"w": pid})
	e.file(t, "pi_w.json", fmt.Sprintf(`{"id":"x","result":{"process_info":{"foreground_processes":[{"pid":%d,"argv0":"claude","argv":["claude","--append-system-prompt","a\u001bb"],"cwd":"/w"}]}}}`, pid))
	infoFor(map[int]*agents.Info{pid: idle("S")})
	e.file(t, "screen_w", "❯\n")
	cs, _ := Find()
	if s := byPane(cs)["w"].Skip; s != "arguments contain control characters" {
		t.Errorf("skip %q", s)
	}
}

func TestDefaultCommandIsAbsolute(t *testing.T) {
	t.Setenv("PATH", "/usr/bin:/bin")
	if got := absCryopod(); !strings.HasPrefix(got, "/") && !strings.HasPrefix(got, "'/") {
		t.Errorf("not absolute: %s", got)
	}
}

func TestTypeFailureShowsCommand(t *testing.T) {
	e := setup(t)
	pid := agent(t)
	infoFor(map[int]*agents.Info{pid: idle("S")}) // Apply re-checks the session before it stops the agent
	e.file(t, "screen_%3", "❯\n")
	// tmux fake fails everything; capture-pane must work for the recheck, so use a script that fails only send-keys
	e.file(t, "tmux", "#!/bin/sh\ncase \"$1\" in capture-pane) cat \"$FIX/screen_$5\" ;; *) exit 1 ;; esac\n")
	os.Chmod(filepath.Join(e.dir, "tmux"), 0o755)
	var out bytes.Buffer
	c := Candidate{Mux: "tmux", Pane: "%3", PID: pid, Agent: "claude", Command: "/opt/cryopod run claude --resume S"}
	if code := Report([]Candidate{c}, false, false, &out); code != 1 || !strings.Contains(out.String(), "agent stopped; type this yourself: /opt/cryopod run claude --resume S") {
		t.Errorf("code %d out %s", code, out.String())
	}
}

func TestUnderPod(t *testing.T) {
	e := setup(t)
	// A pod: the test binary copied to a file named cryopod, run as argv[0]=claude, with an agent child.
	pod := filepath.Join(e.dir, "cryopod")
	b, _ := os.ReadFile(os.Args[0])
	if err := os.WriteFile(pod, b, 0o755); err != nil {
		t.Fatal(err)
	}
	c := exec.Command(pod)
	c.Args = []string{"claude"}
	c.Env = []string{"STUB_POD=" + os.Args[0]}
	c.SysProcAttr = &syscall.SysProcAttr{Setpgid: true}
	if err := c.Start(); err != nil {
		t.Fatal(err)
	}
	go c.Wait()
	t.Cleanup(func() { syscall.Kill(-c.Process.Pid, syscall.SIGKILL) }) // whole group: a pod's agent child too
	var child int
	for i := 0; i < 100 && child == 0; i++ {
		time.Sleep(50 * time.Millisecond)
		if k := descendants(t, c.Process.Pid); len(k) > 0 {
			child = k[0]
		}
	}
	if child == 0 {
		t.Fatal("pod child did not start")
	}
	free := agent(t)
	herdrFixtures(t, e, map[string]int{"in": child, "pod": c.Process.Pid, "free": free})
	infoFor(map[int]*agents.Info{child: idle("A"), free: idle("B")})
	e.file(t, "screen_free", "❯\n")
	cs, _ := Find()
	m := byPane(cs)
	for _, p := range []string{"in", "pod"} {
		if m[p].Skip != UnderPod {
			t.Errorf("%s: %q", p, m[p].Skip)
		}
	}
	if m["free"].Skip != "" {
		t.Errorf("free: %q", m["free"].Skip)
	}
}

func descendants(t *testing.T, pid int) []int {
	out, _ := exec.Command("pgrep", "-P", fmt.Sprint(pid)).Output()
	var r []int
	for _, f := range strings.Fields(string(out)) {
		var n int
		fmt.Sscan(f, &n)
		r = append(r, n)
	}
	return r
}

func TestTmuxApply(t *testing.T) {
	e := setup(t)
	pid := agent(t, "--append-system-prompt", "two words")
	e.file(t, "tmux_panes", fmt.Sprintf("%%3 %d /w\n", os.Getpid()))
	e.file(t, "screen_%3", "❯ \n")
	infoFor(map[int]*agents.Info{pid: idle("S2")})
	all, err := Find()
	var cs []Candidate
	for _, c := range all {
		if c.Mux == "tmux" {
			cs = append(cs, c)
		}
	}
	if err != nil || len(cs) != 1 {
		t.Fatalf("%v %+v", err, cs)
	}
	c := cs[0]
	want := "/opt/cryopod run claude --append-system-prompt 'two words' --resume S2"
	if c.Skip != "" || c.Command != want {
		t.Fatalf("%+v", c)
	}
	if err := Apply(c); err != nil {
		t.Fatal(err)
	}
	if syscall.Kill(pid, 0) == nil {
		t.Error("agent still alive")
	}
	if got := e.log(); got != "send-keys -t %3 -l  "+want+"\nsend-keys -t %3 Enter\n" {
		t.Errorf("log:\n%s", got)
	}
}

func TestApplyFailsTypesNothing(t *testing.T) {
	e := setup(t)
	// A pid that cannot be signalled makes Apply fail before it types (the 20 s no-exit path is not tested).
	err := Apply(Candidate{Mux: "tmux", Pane: "%9", PID: 1 << 22, Agent: "other", Command: "x"})
	if err == nil || e.log() != "" {
		t.Errorf("err=%v log=%q", err, e.log())
	}
}

func TestDryRunChangesNothing(t *testing.T) {
	e := setup(t)
	pid := agent(t)
	herdrFixtures(t, e, map[string]int{"w1:p1": pid})
	infoFor(map[int]*agents.Info{pid: idle("S1")})
	e.file(t, "screen_w1:p1", "❯\n")
	cs, _ := Find()
	var out bytes.Buffer
	if code := Report(cs, true, false, &out); code != 0 {
		t.Fatal(code)
	}
	if !strings.Contains(out.String(), "would adopt: /opt/cryopod run claude --resume S1") {
		t.Errorf("out: %s", out.String())
	}
	if syscall.Kill(pid, 0) != nil || e.log() != "" {
		t.Errorf("dry run changed something: log=%q", e.log())
	}
}

func TestUnverifiedNeedsFlag(t *testing.T) {
	var out bytes.Buffer
	c := Candidate{Mux: "tmux", Pane: "%1", PID: 1, Agent: "codex", Skip: Unverified, Command: "cryopod run codex"}
	Report([]Candidate{c}, true, false, &out)
	Report([]Candidate{c}, true, true, &out)
	if s := out.String(); !strings.Contains(s, "skipped, "+Unverified) || !strings.Contains(s, "would adopt") {
		t.Errorf("out: %s", s)
	}
}

func TestUnknownExecFailsClosed(t *testing.T) {
	me := os.Getuid()
	same := procs.Table{1 << 22: {PID: 1 << 22, PPID: 1, UID: me}}
	if pod, err := underPod(same, 1<<22); pod || err == nil {
		t.Errorf("same user: pod=%v err=%v", pod, err)
	}
	c := evaluate(mux{name: "x"}, pane{id: "p", pid: 1 << 22, name: "claude"}, same, nil)
	if c.Skip != "cannot tell if it is under a pod" {
		t.Errorf("skip %q", c.Skip)
	}
	// A root-owned ancestor (login) whose exec path cannot be read is not a pod.
	other := procs.Table{1 << 22: {PID: 1 << 22, PPID: 1, UID: me + 1}}
	if pod, err := underPod(other, 1<<22); pod || err != nil {
		t.Errorf("other user: pod=%v err=%v", pod, err)
	}
}

func TestNoExecutableSkips(t *testing.T) {
	e := setup(t)
	cryopodCmd = func() string { return "" }
	pid := agent(t)
	herdrFixtures(t, e, map[string]int{"w": pid})
	infoFor(map[int]*agents.Info{pid: idle("S")})
	e.file(t, "screen_w", "❯\n")
	cs, _ := Find()
	if s := byPane(cs)["w"].Skip; s != "cannot find the cryopod executable" {
		t.Errorf("skip %q", s)
	}
}

// Apply looks again right before the SIGTERM: an agent that turned busy since Find is left alone.
func TestApplyRechecksBeforeStop(t *testing.T) {
	e := setup(t)
	pid := agent(t)
	e.file(t, "tmux_panes", fmt.Sprintf("%%3 %d /w\n", os.Getpid()))
	e.file(t, "screen_%3", "❯ \n")
	infoFor(map[int]*agents.Info{pid: idle("S")})
	all, _ := Find()
	var c *Candidate
	for i := range all {
		if all[i].PID == pid {
			c = &all[i]
		}
	}
	if c == nil || c.Skip != "" {
		t.Fatalf("%+v", c)
	}
	infoFor(map[int]*agents.Info{pid: {SID: "S", BusyKnown: true, Busy: true, Active: time.Now().Add(-time.Hour)}})
	if err := Apply(*c); err == nil || !strings.Contains(err.Error(), "busy") {
		t.Fatalf("err = %v", err)
	}
	if syscall.Kill(pid, 0) != nil || e.log() != "" {
		t.Errorf("agent stopped or keys typed: log=%q", e.log())
	}
	// a new session id since Find: the typed command would resume the wrong chat
	infoFor(map[int]*agents.Info{pid: idle("S-new")})
	if err := Apply(*c); err == nil || syscall.Kill(pid, 0) != nil {
		t.Fatalf("session change not caught: %v", err)
	}
}

// An ancestor missing from the process table has no known owner, so underPod fails closed.
func TestUnderPodMissingEntryFailsClosed(t *testing.T) {
	if pod, err := underPod(procs.Table{}, 1<<22); pod || err == nil {
		t.Errorf("pod=%v err=%v", pod, err)
	}
}

// A pod in a plain terminal tab is named like its agent; it must not be listed as a plain tab.
func TestPlainTabsSkipPods(t *testing.T) {
	e := setup(t)
	pod := filepath.Join(e.dir, "cryopod")
	b, _ := os.ReadFile(os.Args[0])
	if err := os.WriteFile(pod, b, 0o755); err != nil {
		t.Fatal(err)
	}
	c := exec.Command(pod)
	c.Args = []string{"claude"}
	c.Env = []string{"STUB_SLEEP=1"}
	c.SysProcAttr = &syscall.SysProcAttr{Setpgid: true}
	if err := c.Start(); err != nil {
		t.Fatal(err)
	}
	go c.Wait()
	t.Cleanup(func() { syscall.Kill(-c.Process.Pid, syscall.SIGKILL) }) // whole group: a pod's agent child too
	time.Sleep(200 * time.Millisecond)
	t0, err := procs.Snapshot()
	if err != nil {
		t.Fatal(err)
	}
	r := t0[c.Process.Pid]
	r.Comm = "claude" // macOS ps shows argv[0]; Linux shows the file name, so set it on both
	t0[c.Process.Pid] = r
	old := inMuxOrAgent
	inMuxOrAgent = func(procs.Table, int) bool { return false }
	defer func() { inMuxOrAgent = old }()
	for _, x := range plainTabs(t0, nil, map[int]bool{}) {
		if x.PID == c.Process.Pid {
			t.Fatalf("pod listed as a plain tab: %+v", x)
		}
	}
}

func TestPromptFaintSuggestion(t *testing.T) {
	cases := []struct {
		name, line string
		empty      bool
	}{
		{"real capture", "❯\u00a0\x1b[0m\x1b[2mrelease 0.3.8\x1b[0m", true},
		{"normal text after nbsp", "❯\u00a0half typed", false},
		{"faint then normal char", "❯\u00a0\x1b[2msugg\x1b[0mx", false},
		{"nbsp alone", "❯\u00a0", true},
		{"normal space", "❯ ", true},
		{"combined 0;2", "❯\u00a0\x1b[0;2mhint\x1b[0m", true},
		{"2 with color", "❯ \x1b[2;38;5;244mhint\x1b[m", true},
		{"38;2 rgb is not faint", "❯ \x1b[38;2;1;2;3mtext", false},
		{"reset by 22 then text", "❯ \x1b[2mhint\x1b[22mtext", false},
		{"bare reset then text", "❯ \x1b[2m\x1b[mtext", false},
		{"permission dialog", "❯ 1. Yes", false},
		{"unknown escape after prompt", "❯ \x1b[2m\x1bXhint", false},
		{"other CSI ignored", "❯ \x1b[2m\x1b[?25lhint\x1b[0m", true},
		{"OSC ignored", "❯ \x1b[2m\x1b]0;title\x07hint", true},
	}
	for _, c := range cases {
		screen := history + rule + "\n" + c.line + "\n" + rule + "\n  ? for shortcuts\n"
		if got := promptEmpty(screen); got != c.empty {
			t.Errorf("%s: got %v", c.name, got)
		}
		// tmux -e colours the border lines too; the box must still be found
		colored := history + "\x1b[2m" + rule + "\x1b[0m\n" + c.line + "\n\x1b[2m" + rule + "\x1b[0m\n"
		if got := promptEmpty(colored); got != c.empty {
			t.Errorf("%s (coloured borders): got %v", c.name, got)
		}
	}
}

func TestNoTmuxServerIsSilent(t *testing.T) {
	e := setup(t)
	e.file(t, "tmux", "#!/bin/sh\necho 'no server running on /tmp/tmux-501/default' >&2\nexit 1\n")
	os.Chmod(filepath.Join(e.dir, "tmux"), 0o755)
	e.file(t, "agents.json", `{"id":"x","result":{"agents":[]}}`)
	r, w, _ := os.Pipe()
	old := os.Stderr
	os.Stderr = w
	_, err := Find()
	os.Stderr = old
	w.Close()
	var buf bytes.Buffer
	buf.ReadFrom(r)
	if err != nil || buf.Len() != 0 {
		t.Errorf("err=%v stderr=%q", err, buf.String())
	}
	// other tmux failures still report
	e.file(t, "tmux", "#!/bin/sh\necho 'boom' >&2\nexit 1\n")
	os.Chmod(filepath.Join(e.dir, "tmux"), 0o755)
	if _, err := tmuxMux.panes(nil); err == nil {
		t.Error("other tmux failure must still be an error")
	}
}

func TestCryopodCmdPrefersStablePath(t *testing.T) {
	exe, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	real, _ := filepath.EvalSymlinks(exe)
	dir := t.TempDir()
	link := filepath.Join(dir, "cryopod")
	if err := os.Symlink(real, link); err != nil {
		t.Fatal(err)
	}
	t.Setenv("PATH", dir+":/usr/bin:/bin")
	if got := absCryopod(); got != shellQuote(link) {
		t.Errorf("got %s want %s", got, shellQuote(link))
	}
	// a different cryopod on PATH is not this executable: keep the resolved path
	other := t.TempDir()
	if err := os.WriteFile(filepath.Join(other, "cryopod"), []byte("#!/bin/sh\n"), 0o755); err != nil {
		t.Fatal(err)
	}
	t.Setenv("PATH", other+":/usr/bin:/bin")
	if got := absCryopod(); got != shellQuote(real) {
		t.Errorf("got %s want %s", got, shellQuote(real))
	}
}

func TestPromptContinuationLines(t *testing.T) {
	cases := []struct {
		name, body string
		empty      bool
	}{
		{"typed continuation", "❯\u00a0\nmore text\n", false},
		{"faint continuation", "❯\u00a0\n\x1b[2mmore hint\x1b[0m\n", true},
		{"blank continuation", "❯ \n   \n", true},
		{"continuation with box edges", "❯ \n│ │\n", true},
		{"typed on second of three", "❯ \n\nlast\n", false},
		{"pipe typed after prompt", "❯ a|\n", false},
		{"pipe typed mid line", "❯ | a\n", false},
		{"box edge at end", "❯ │\n", true},
		{"faint then edge", "❯ \x1b[2mhint\x1b[0m │\n", true},
		{"edge then text", "❯ │ x\n", false},
	}
	for _, c := range cases {
		if got := promptEmpty(history + rule + "\n" + c.body + rule + "\n  ? for shortcuts\n"); got != c.empty {
			t.Errorf("%s: got %v", c.name, got)
		}
	}
}
