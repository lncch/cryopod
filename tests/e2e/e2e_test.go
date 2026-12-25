// Package e2e runs the real cryopod binary in a PTY against a fake claude.
package e2e

import (
	"bufio"
	"bytes"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"reflect"
	"strconv"
	"strings"
	"sync"
	"syscall"
	"testing"
	"time"

	"github.com/creack/pty"
)

var root string // short temp dir: socket paths must fit in 104 bytes

func TestMain(m *testing.M) {
	var err error
	if root, err = os.MkdirTemp("", "cpe2e"); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
	code := build()
	if code == 0 {
		code = m.Run()
	}
	os.RemoveAll(root)
	os.Exit(code)
}

// build compiles the fake agent and copies the binary under test (CRYOPOD_BIN) next to it.
func build() int {
	src := os.Getenv("CRYOPOD_BIN")
	if !filepath.IsAbs(src) {
		fmt.Fprintln(os.Stderr, "CRYOPOD_BIN must be set to the absolute path of the cryopod binary to test")
		return 1
	}
	data, err := os.ReadFile(src)
	if err != nil {
		fmt.Fprintln(os.Stderr, "CRYOPOD_BIN:", err)
		return 1
	}
	if err := os.MkdirAll(filepath.Join(root, "bin"), 0o755); err != nil {
		fmt.Fprintln(os.Stderr, err)
		return 1
	}
	if err := os.WriteFile(filepath.Join(root, "bin", "cryopod"), data, 0o755); err != nil {
		fmt.Fprintln(os.Stderr, err)
		return 1
	}
	out, err := exec.Command("go", "build", "-o", filepath.Join(root, "bin", "claude"), "./testdata/fakeagent").CombinedOutput()
	if err != nil {
		fmt.Fprintf(os.Stderr, "go build fakeagent: %v\n%s", err, out)
		return 1
	}
	return 0
}

type syncBuf struct {
	mu sync.Mutex
	b  bytes.Buffer
}

func (s *syncBuf) Write(p []byte) (int, error) { s.mu.Lock(); defer s.mu.Unlock(); return s.b.Write(p) }
func (s *syncBuf) String() string              { s.mu.Lock(); defer s.mu.Unlock(); return s.b.String() }

type pod struct {
	t      *testing.T
	dir    string
	env    []string
	cmd    *exec.Cmd
	ptmx   *os.File
	out    syncBuf
	exited chan struct{}
}

// testEnv keeps the real ~/.claude, state dir and config out of reach.
func testEnv(t *testing.T, extra ...string) (string, []string) {
	t.Helper()
	dir, err := os.MkdirTemp(root, "")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { os.RemoveAll(dir) })
	var env []string
	for _, kv := range os.Environ() {
		k, _, _ := strings.Cut(kv, "=")
		if strings.HasPrefix(k, "CRYOPOD_") || strings.HasPrefix(k, "XDG_") || strings.HasPrefix(k, "FAKE_") ||
			k == "HOME" || k == "CLAUDE_CONFIG_DIR" || k == "PATH" {
			continue
		}
		env = append(env, kv)
	}
	env = append(env,
		"PATH="+filepath.Join(root, "bin")+":"+os.Getenv("PATH"),
		"HOME="+filepath.Join(dir, "home"),
		"CLAUDE_CONFIG_DIR="+filepath.Join(dir, "claude"),
		"CRYOPOD_STATE="+filepath.Join(dir, "s"),
		"XDG_CONFIG_HOME="+filepath.Join(dir, "cfg"),
		"XDG_STATE_HOME="+filepath.Join(dir, "st"),
		"XDG_CACHE_HOME="+filepath.Join(dir, "cache"),
		"FAKE_LOG="+filepath.Join(dir, "log"),
		"TERM=xterm-256color",
	)
	return dir, append(env, extra...)
}

// Each test has its own home, state and config folders, so tests may run side by side. The ones that check keys inside a
// window of a few hundred milliseconds stay serial (no t.Parallel), so a busy machine cannot make them fail.
func startPod(t *testing.T, extra ...string) *pod {
	t.Helper()
	dir, env := testEnv(t, extra...)
	p := &pod{t: t, dir: dir, env: env, exited: make(chan struct{})}
	p.cmd = exec.Command(filepath.Join(root, "bin", "cryopod"), "run", "claude", "--model", "opus", "first prompt")
	p.cmd.Env, p.cmd.Dir = env, dir
	var err error
	p.ptmx, err = pty.StartWithSize(p.cmd, &pty.Winsize{Rows: 24, Cols: 80})
	if err != nil {
		t.Fatal(err)
	}
	go func() { p.cmd.Wait(); close(p.exited) }()
	go func() {
		b := make([]byte, 4096)
		for {
			n, err := p.ptmx.Read(b)
			p.out.Write(b[:n])
			if err != nil {
				return
			}
		}
	}()
	t.Cleanup(p.stop)
	p.waitOut("READY", 10*time.Second)
	return p
}

// stop ends the pod and every fake agent it started, even after a failed test.
func (p *pod) stop() {
	select {
	case <-p.exited:
	default:
		p.cmd.Process.Signal(syscall.SIGTERM)
		select {
		case <-p.exited:
		case <-time.After(12 * time.Second):
			p.cmd.Process.Kill()
			<-p.exited
		}
	}
	for _, e := range p.log() {
		if pid, ok := e["pid"].(float64); ok {
			if argv, err := argv(int(pid)); err == nil && len(argv) > 0 && filepath.Base(argv[0]) == "claude" {
				syscall.Kill(int(pid), syscall.SIGTERM)
			}
		}
	}
	p.ptmx.Close()
}

func (p *pod) id() string { return strconv.Itoa(p.cmd.Process.Pid) }

func (p *pod) write(s string) {
	p.t.Helper()
	if _, err := p.ptmx.Write([]byte(s)); err != nil {
		p.t.Fatal(err)
	}
}

func waitFor(timeout time.Duration, cond func() bool) bool {
	end := time.Now().Add(timeout)
	for time.Now().Before(end) {
		if cond() {
			return true
		}
		time.Sleep(100 * time.Millisecond)
	}
	return cond()
}

func (p *pod) waitOut(s string, timeout time.Duration) {
	p.t.Helper()
	if !waitFor(timeout, func() bool { return strings.Contains(p.out.String(), s) }) {
		p.t.Fatalf("no %q in pod output within %v; output:\n%q", s, timeout, p.out.String())
	}
}

func (p *pod) cli(args ...string) string {
	p.t.Helper()
	c := exec.Command(filepath.Join(root, "bin", "cryopod"), args...)
	c.Env, c.Dir = p.env, p.dir
	out, _ := c.CombinedOutput()
	return string(out)
}

func readLog(path string) []map[string]any {
	f, err := os.Open(path)
	if err != nil {
		return nil
	}
	defer f.Close()
	var out []map[string]any
	sc := bufio.NewScanner(f)
	for sc.Scan() {
		var m map[string]any
		if json.Unmarshal(sc.Bytes(), &m) == nil {
			out = append(out, m)
		}
	}
	return out
}

func (p *pod) log() []map[string]any { return readLog(filepath.Join(p.dir, "log")) }

func (p *pod) starts() []map[string]any {
	var out []map[string]any
	for _, e := range p.log() {
		if _, ok := e["argv"]; ok {
			out = append(out, e)
		}
	}
	return out
}

// waitInput waits until the agent has read s, so the pod has seen it too.
func (p *pod) waitInput(s string) {
	p.t.Helper()
	ok := waitFor(5*time.Second, func() bool {
		var got strings.Builder
		for _, e := range p.log() {
			if in, ok := e["input"].(string); ok {
				got.WriteString(in)
			}
		}
		return strings.Contains(got.String(), s)
	})
	if !ok {
		p.t.Fatalf("agent never read %q; log: %v", s, p.log())
	}
}

func alive(pid int) bool {
	err := syscall.Kill(pid, 0)
	return err == nil || errors.Is(err, syscall.EPERM)
}

func (p *pod) podsDirEmpty() bool {
	fs, _ := os.ReadDir(filepath.Join(p.dir, "s", "pods"))
	return len(fs) == 0
}

func (p *pod) freezeForce() {
	p.t.Helper()
	if out := p.cli("freeze", p.id(), "--force"); !strings.Contains(out, "frozen") {
		p.t.Fatalf("freeze --force: %s", out)
	}
	p.waitOut("Press any key to thaw", 5*time.Second)
}

func (p *pod) waitExit(timeout time.Duration) int {
	p.t.Helper()
	select {
	case <-p.exited:
		return p.cmd.ProcessState.ExitCode()
	case <-time.After(timeout):
		p.t.Fatalf("pod did not exit within %v; output:\n%q", timeout, p.out.String())
	}
	return -1
}

func TestManualFreezeThaw(t *testing.T) {
	t.Parallel()
	p := startPod(t)
	if out := p.cli("freeze", p.id()); !strings.Contains(out, "used") {
		t.Fatalf("freeze without --force should refuse with 'used': %s", out)
	}
	p.freezeForce()
	first := p.starts()[0]
	if pid := int(first["pid"].(float64)); !waitFor(5*time.Second, func() bool { return !alive(pid) }) {
		t.Fatal("agent still running after freeze")
	}
	if out := p.cli("list"); !strings.Contains(out, "frozen") {
		t.Fatalf("list: %s", out)
	}
	if out := p.cli("thaw", p.id()); !strings.Contains(out, "thawed") {
		t.Fatalf("thaw: %s", out)
	}
	if !waitFor(10*time.Second, func() bool { return len(p.starts()) >= 2 }) {
		t.Fatal("agent not restarted")
	}
	second := p.starts()[1]
	want := []any{"--model", "opus", "--resume", first["sid"]}
	if !reflect.DeepEqual(second["argv"], want) || second["sid"] != first["sid"] {
		t.Fatalf("resume argv = %v sid %v, want %v sid %v", second["argv"], second["sid"], want, first["sid"])
	}
}

func TestKeyThawDeliversKey(t *testing.T) {
	t.Parallel()
	p := startPod(t)
	p.freezeForce()
	p.write("x")
	ok := waitFor(10*time.Second, func() bool {
		seen := 0
		for _, e := range p.log() {
			if _, ok := e["argv"]; ok {
				seen++
			}
			if e["input"] == "x" && seen == 2 {
				return true
			}
		}
		return false
	})
	if !ok {
		t.Fatalf("wake key not delivered to the thawed agent; log: %v", p.log())
	}
}

func TestQuitLeavesClosed(t *testing.T) {
	p := startPod(t)
	p.freezeForce()
	sid := p.starts()[0]["sid"].(string)
	p.waitOut("   Press any key to thaw it.   (q: stay closed)\r\n", time.Second)
	p.write("q")
	if code := p.waitExit(10 * time.Second); code != 0 {
		t.Fatalf("exit code %d", code)
	}
	p.waitOut("Left closed", 2*time.Second)
	p.waitOut("--resume "+sid, 2*time.Second)
	if !p.podsDirEmpty() {
		t.Fatal("pod files left behind")
	}
	if len(p.starts()) != 1 {
		t.Fatal("q must not thaw")
	}
}

func TestAutoFreeze(t *testing.T) {
	t.Parallel()
	p := startPod(t, "CRYOPOD_IDLE_MINUTES=0.02", "CRYOPOD_TICK=1s")
	p.waitOut("Press any key to thaw", 10*time.Second)
	if out := p.cli("list"); !strings.Contains(out, "frozen") {
		t.Fatalf("list: %s", out)
	}
}

func TestNoFreezeWithUnsent(t *testing.T) {
	t.Parallel()
	p := startPod(t, "CRYOPOD_IDLE_MINUTES=0.02", "CRYOPOD_TICK=1s")
	p.write("abc")
	p.waitInput("abc")
	time.Sleep(5 * time.Second)
	if strings.Contains(p.out.String(), "Press any key") {
		t.Fatal("froze with unsent text")
	}
	if out := p.cli("list"); !strings.Contains(out, "unsent typed text") {
		t.Fatalf("list should say why: %s", out)
	}
	if out := p.cli("freeze", p.id(), "--force"); !strings.Contains(out, "unsent typed text") {
		t.Fatalf("freeze --force should refuse: %s", out)
	}
}

func TestNoFreezeWithBackgroundShell(t *testing.T) {
	t.Parallel()
	p := startPod(t, "CRYOPOD_BG_SECONDS=1")
	p.write("spawn-bg\r")
	p.waitInput("spawn-bg\r")
	time.Sleep(3 * time.Second) // ps etime has whole seconds; the shell must be older than 1 s
	if out := p.cli("freeze", p.id(), "--force"); !strings.Contains(out, "background command") {
		t.Fatalf("freeze --force should refuse: %s", out)
	}
}

func TestLoopPinRefuses(t *testing.T) {
	t.Parallel()
	p := startPod(t)
	p.write("/loop 5m x\r")
	p.waitInput("/loop 5m x\r")
	if out := p.cli("freeze", p.id(), "--force"); !strings.Contains(out, "a /loop or scheduled task may be pending") {
		t.Fatalf("freeze --force should refuse: %s", out)
	}
}

func TestResizeReachesAgent(t *testing.T) {
	t.Parallel()
	p := startPod(t)
	if err := pty.Setsize(p.ptmx, &pty.Winsize{Rows: 50, Cols: 132}); err != nil {
		t.Fatal(err)
	}
	ok := waitFor(5*time.Second, func() bool {
		for _, e := range p.log() {
			if reflect.DeepEqual(e["winsize"], []any{50.0, 132.0}) {
				return true
			}
		}
		return false
	})
	if !ok {
		t.Fatalf("no winsize [50,132] in log: %v", p.log())
	}
}

func TestHangupCleansUp(t *testing.T) {
	t.Parallel()
	p := startPod(t)
	agent := int(p.starts()[0]["pid"].(float64))
	p.cmd.Process.Signal(syscall.SIGHUP)
	p.waitExit(15 * time.Second)
	if !waitFor(15*time.Second, func() bool { return !alive(agent) && p.podsDirEmpty() }) {
		t.Fatalf("after SIGHUP: agent alive %v, pod dir empty %v", alive(agent), p.podsDirEmpty())
	}
}

func TestPodNamedLikeAgent(t *testing.T) {
	t.Parallel()
	p := startPod(t)
	argv, err := argv(p.cmd.Process.Pid)
	if err != nil || len(argv) == 0 || argv[0] != "claude" {
		t.Fatalf("pod argv = %q, %v; want argv[0] claude", argv, err)
	}
	if ppid := int(p.starts()[0]["ppid"].(float64)); ppid != p.cmd.Process.Pid {
		t.Fatalf("fake agent parent = %d, want the pod %d", ppid, p.cmd.Process.Pid)
	}
}

func TestPassThrough(t *testing.T) {
	t.Parallel()
	dir, env := testEnv(t)
	c := exec.Command(filepath.Join(root, "bin", "cryopod"), "run", "claude", "-p", "hi")
	c.Env, c.Dir = env, dir // nil Stdin is /dev/null
	if out, err := c.CombinedOutput(); err != nil {
		t.Fatalf("pass-through: %v\n%s", err, out)
	}
	log := readLog(filepath.Join(dir, "log"))
	if len(log) != 1 || int(log[0]["ppid"].(float64)) != os.Getpid() {
		t.Fatalf("want one start whose parent is the test process %d; log: %v", os.Getpid(), log)
	}
	if fs, _ := os.ReadDir(filepath.Join(dir, "s", "pods")); len(fs) != 0 {
		t.Fatalf("pass-through left pod files: %v", fs)
	}
}

func TestWakeOnFocus(t *testing.T) {
	t.Parallel()
	cfg := t.TempDir()
	os.MkdirAll(filepath.Join(cfg, "cryopod"), 0o700)
	os.WriteFile(filepath.Join(cfg, "cryopod", "config.toml"), []byte("wake_on_focus = true\n"), 0o600)
	p := startPod(t, "XDG_CONFIG_HOME="+cfg) // the later value wins in exec's env
	p.freezeForce()
	p.waitOut("\x1b[?1004h", 2*time.Second)
	p.write("\x1b[O") // focus out alone must not thaw
	time.Sleep(500 * time.Millisecond)
	if len(p.starts()) != 1 {
		t.Fatal("focus out thawed the pod")
	}
	p.write("\x1b[I")
	if !waitFor(10*time.Second, func() bool { return len(p.starts()) == 2 }) {
		t.Fatal("focus in did not thaw")
	}
	time.Sleep(time.Second) // past the 300 ms readiness wait
	for _, e := range p.log() {
		if in, ok := e["input"].(string); ok && strings.Contains(in, "\x1b[") {
			t.Fatalf("focus sequence was passed to the agent: %q", in)
		}
	}
}

// The shell after q must not get focus reports: ?1004l comes after the last ?1004h.
func TestQuitTurnsFocusOff(t *testing.T) {
	cfg := t.TempDir()
	os.MkdirAll(filepath.Join(cfg, "cryopod"), 0o700)
	os.WriteFile(filepath.Join(cfg, "cryopod", "config.toml"), []byte("wake_on_focus = true\n"), 0o600)
	p := startPod(t, "XDG_CONFIG_HOME="+cfg)
	p.freezeForce()
	p.write("q")
	p.waitExit(10 * time.Second)
	out := p.out.String()
	on := strings.LastIndex(out, "\x1b[?1004h")
	if on < 0 || !strings.Contains(out[on:], "\x1b[?1004l") {
		t.Fatalf("focus reporting left on after q; output tail: %q", out[max(0, len(out)-300):])
	}
}

// A slow tick (here a slow ps) must not hold keys: they reach the agent within 200 ms.
func TestKeysNotHeldBySlowTick(t *testing.T) {
	realPS, err := exec.LookPath("ps")
	if err != nil {
		t.Fatal(err)
	}
	slow := t.TempDir()
	mark := filepath.Join(slow, "busy")
	script := "#!/bin/sh\ntouch '" + mark + "'\nsleep 2\nrm -f '" + mark + "'\nexec '" + realPS + "' \"$@\"\n"
	if err := os.WriteFile(filepath.Join(slow, "ps"), []byte(script), 0o755); err != nil {
		t.Fatal(err)
	}
	p := startPod(t, "CRYOPOD_TICK=1s", "PATH="+slow+":"+filepath.Join(root, "bin")+":"+os.Getenv("PATH"))
	for _, k := range []string{"a", "b", "c"} {
		if !waitFor(10*time.Second, func() bool { _, err := os.Stat(mark); return err == nil }) {
			t.Fatal("the slow ps never ran on a tick")
		}
		start := time.Now()
		p.write(k)
		for !p.hasInput(k) {
			if time.Since(start) > 3*time.Second {
				t.Fatalf("key %q never reached the agent", k)
			}
			time.Sleep(5 * time.Millisecond)
		}
		if d := time.Since(start); d > 200*time.Millisecond {
			t.Fatalf("key %q took %v to reach the agent during a slow tick", k, d)
		}
		for waitFor(0, func() bool { _, err := os.Stat(mark); return err == nil }) {
			time.Sleep(50 * time.Millisecond) // let this ps finish; the next key waits for a new one
		}
	}
}

func (p *pod) hasInput(s string) bool {
	for _, e := range p.log() {
		if e["input"] == s {
			return true
		}
	}
	return false
}

// "q" followed by another key is typing, not quit: both keys wake the pod, in order.
func TestQThenKeyThaws(t *testing.T) {
	for _, keys := range [][]string{{"qu"}, {"q", "u"}} {
		p := startPod(t)
		p.freezeForce()
		for i, k := range keys {
			if i > 0 {
				time.Sleep(50 * time.Millisecond) // well inside the 300 ms window
			}
			p.write(k)
		}
		if !waitFor(10*time.Second, func() bool { return len(p.starts()) == 2 }) {
			t.Fatalf("%q: did not thaw; output:\n%q", keys, p.out.String())
		}
		p.waitInput("qu")
		if strings.Contains(p.out.String(), "Left closed") {
			t.Fatalf("%q: pod closed", keys)
		}
	}
}

// A q typed while the freeze still waits for the agent is a wake key, not quit.
func TestQBeforeFrozenScreenThaws(t *testing.T) {
	p := startPod(t, "FAKE_TERM_DELAY=1500ms")
	done := make(chan string, 1)
	go func() { done <- p.cli("freeze", p.id(), "--force") }()
	if !waitFor(5*time.Second, func() bool { return len(p.log()) > 0 }) {
		t.Fatal("no agent")
	}
	time.Sleep(500 * time.Millisecond) // the pod is inside its SIGTERM wait now
	p.write("q")
	if out := <-done; !strings.Contains(out, "frozen") {
		t.Fatalf("freeze: %s", out)
	}
	if !waitFor(10*time.Second, func() bool { return len(p.starts()) == 2 }) {
		t.Fatalf("q typed during the freeze did not thaw; output:\n%q", p.out.String())
	}
	p.waitInput("q")
}

// An agent that exits after the SIGTERM wait (but within 2 x the wait, with no keys from the
// user) still ends frozen, with a resume command.
func TestSlowExitStillFreezes(t *testing.T) {
	p := startPod(t, "FAKE_TERM_DELAY=1500ms", "CRYOPOD_TERM_WAIT=1s")
	sid := p.starts()[0]["sid"].(string)
	if out := p.cli("freeze", p.id(), "--force"); !strings.Contains(out, "did not exit") {
		t.Fatalf("freeze should report the slow exit: %s", out)
	}
	p.waitOut("Press any key to thaw", 10*time.Second)
	if out := p.cli("list"); !strings.Contains(out, "frozen") {
		t.Fatalf("list: %s", out)
	}
	time.Sleep(400 * time.Millisecond) // q must come after the frozen screen
	p.write("q")
	if code := p.waitExit(10 * time.Second); code != 0 {
		t.Fatalf("exit code %d", code)
	}
	p.waitOut("--resume "+sid, 2*time.Second)
}

// The user types into an agent that survived the freeze's SIGTERM: the keys wait (sent to the
// exiting agent they were lost), its exit freezes the pod, and the keys thaw it into the same chat.
func TestSlowExitAfterTypingThawsWithTheKeys(t *testing.T) {
	p := startPod(t, "FAKE_TERM_DELAY=1700ms", "CRYOPOD_TERM_WAIT=1s")
	sid := p.starts()[0]["sid"].(string)
	if out := p.cli("freeze", p.id(), "--force"); !strings.Contains(out, "did not exit") {
		t.Fatalf("freeze should report the slow exit: %s", out)
	}
	p.write("x")
	inSecondRun := func() bool {
		runs := 0
		for _, e := range p.log() {
			if _, ok := e["argv"]; ok {
				runs++
			} else if in, ok := e["input"].(string); ok && runs >= 2 && strings.Contains(in, "x") {
				return true
			}
		}
		return false
	}
	if !waitFor(10*time.Second, inSecondRun) {
		t.Fatalf("the typed key never reached a resumed agent; log: %v", p.log())
	}
	if argv := fmt.Sprint(p.starts()[1]["argv"]); !strings.Contains(argv, "--resume "+sid) {
		t.Fatalf("the thaw did not resume %s: %s", sid, argv)
	}
	if !alive(p.cmd.Process.Pid) {
		t.Fatalf("the pod ended")
	}
}

// After 2 x the wait the pending freeze expires: a new freeze is checked normally.
func TestPendingFreezeExpires(t *testing.T) {
	p := startPod(t, "FAKE_TERM_DELAY=4s", "CRYOPOD_TERM_WAIT=500ms")
	if out := p.cli("freeze", p.id(), "--force"); !strings.Contains(out, "did not exit") {
		t.Fatalf("freeze should report the slow exit: %s", out)
	}
	time.Sleep(1200 * time.Millisecond) // past 2 x 500 ms
	out := p.cli("freeze", p.id(), "--force")
	if strings.Contains(out, "a freeze is waiting") || !strings.Contains(out, "did not exit") {
		t.Fatalf("second freeze was not checked normally: %s", out)
	}
}

// A socket thaw inside the q window drops the waiting q: the agent never reads it.
func TestSocketThawDropsWaitingQ(t *testing.T) {
	p := startPod(t)
	p.freezeForce()
	p.write("q")
	time.Sleep(50 * time.Millisecond) // the pod has read q; the 300 ms window is open
	if out := p.cli("thaw", p.id()); !strings.Contains(out, "thawed") {
		t.Fatalf("thaw: %s", out)
	}
	if !waitFor(10*time.Second, func() bool { return len(p.starts()) == 2 }) {
		t.Fatal("agent not restarted")
	}
	time.Sleep(time.Second) // past the readiness wait, when queued keys would be sent
	for _, e := range p.log() {
		if in, ok := e["input"].(string); ok && strings.Contains(in, "q") {
			t.Fatalf("the waiting q reached the agent: %q", in)
		}
	}
	if strings.Contains(p.out.String(), "Left closed") {
		t.Fatal("pod closed")
	}
}

// TestHarnessEnvIsolated: variables inherited from the caller (the owner's shell may sit inside a
// pod) must not reach the pod or the agent, and the pod must not pass CRYOPOD_POD to its agent.
func TestHarnessEnvIsolated(t *testing.T) {
	t.Setenv("CRYOPOD_POD", "1")
	t.Setenv("CRYOPOD_AGENT", "claude")
	t.Setenv("CRYOPOD_IDLE_MINUTES", "1")
	t.Setenv("FAKE_STATUS", "busy")
	p := startPod(t)
	first := p.starts()[0]
	keys, _ := first["env"].([]any)
	for _, k := range keys {
		switch k {
		case "CRYOPOD_POD", "CRYOPOD_AGENT", "CRYOPOD_IDLE_MINUTES", "FAKE_STATUS":
			t.Errorf("agent environment holds %v", k)
		}
	}
	if len(keys) == 0 {
		t.Fatal("fake agent logged no env keys")
	}
}
