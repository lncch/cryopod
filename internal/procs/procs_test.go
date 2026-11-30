package procs

import (
	"os"
	"os/exec"
	"path/filepath"
	"reflect"
	"slices"
	"syscall"
	"testing"
	"time"
)

// start runs a child and always kills and reaps it at test end.
func start(t *testing.T, name string, args ...string) *exec.Cmd {
	t.Helper()
	c := exec.Command(name, args...)
	c.SysProcAttr = &syscall.SysProcAttr{Setpgid: true} // so cleanup also kills sh's sleep
	if err := c.Start(); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { syscall.Kill(-c.Process.Pid, syscall.SIGKILL); c.Wait() })
	return c
}

func TestSnapshotFindsSelf(t *testing.T) {
	tb, err := Snapshot()
	if err != nil {
		t.Fatal(err)
	}
	p, ok := tb[os.Getpid()]
	if !ok || p.PPID != os.Getppid() {
		t.Fatalf("self missing or wrong ppid: %+v ok=%v", p, ok)
	}
}

// The trailing "; :" stops sh from exec-ing sleep, so sh stays the child.
func TestDescendantsAndBusyShells(t *testing.T) {
	c := start(t, "sh", "-c", "sleep 30; :")
	time.Sleep(1200 * time.Millisecond) // ps elapsed time has 1 s resolution
	tb, err := Snapshot()
	if err != nil {
		t.Fatal(err)
	}
	self := os.Getpid()
	if !slices.Contains(tb.Descendants(self), c.Process.Pid) {
		t.Fatal("child not in Descendants")
	}
	if !slices.Contains(tb.BusyShells(self, 0), c.Process.Pid) {
		t.Fatal("child not in BusyShells(0)")
	}
	if got := tb.BusyShells(self, time.Hour); len(got) != 0 {
		t.Fatalf("want none, got %v", got)
	}
	if tb.TreeMB(self) <= 0 {
		t.Fatal("TreeMB should be positive")
	}
	if !tb.Ancestors(c.Process.Pid)[self] {
		t.Fatal("self should be an ancestor of child")
	}
}

func TestArgvKeepsSpaces(t *testing.T) {
	c := start(t, "sh", "-c", "sleep 30; :", "two words", "third")
	time.Sleep(200 * time.Millisecond)
	got, err := Argv(c.Process.Pid)
	if err != nil {
		t.Fatal(err)
	}
	want := []string{"sh", "-c", "sleep 30; :", "two words", "third"}
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("got %q want %q", got, want)
	}
}

func TestParseEtime(t *testing.T) {
	for in, want := range map[string]time.Duration{
		"1-02:03:04": 26*time.Hour + 3*time.Minute + 4*time.Second,
		"05:06":      5*time.Minute + 6*time.Second,
		"00:07":      7 * time.Second,
	} {
		got, err := parseEtime(in)
		if err != nil || got != want {
			t.Errorf("%s: got %v %v want %v", in, got, err, want)
		}
	}
	if _, err := parseEtime("x"); err == nil {
		t.Error("want error")
	}
}

// TestHelperSleep is not a real test: TestAgentChildren runs a copy of this
// test binary named "claude", and this function makes that copy sleep.
func TestHelperSleep(t *testing.T) {
	if os.Getenv("CRYOPOD_HELPER_SLEEP") != "1" {
		return
	}
	time.Sleep(30 * time.Second)
	os.Exit(0)
}

func TestAgentChildren(t *testing.T) {
	// A process named "claude" that only sleeps. A symlink to /bin/sleep does not
	// work everywhere: multicall coreutils (Ubuntu 26.04) exits when called as
	// "claude". A copy of this Go test binary runs anywhere.
	self, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	data, err := os.ReadFile(self)
	if err != nil {
		t.Fatal(err)
	}
	bin := filepath.Join(t.TempDir(), "claude")
	if err := os.WriteFile(bin, data, 0o755); err != nil {
		t.Fatal(err)
	}
	t.Setenv("CRYOPOD_HELPER_SLEEP", "1")
	c := start(t, bin, "-test.run=^TestHelperSleep$")
	time.Sleep(200 * time.Millisecond)
	tb, err := Snapshot()
	if err != nil {
		t.Fatal(err)
	}
	if !slices.Contains(tb.AgentChildren(os.Getpid(), []string{"claude"}), c.Process.Pid) {
		t.Fatal("claude child not found")
	}
}

func TestTrimDeleted(t *testing.T) {
	if got := trimDeleted("/usr/bin/cryopod (deleted)"); got != "/usr/bin/cryopod" {
		t.Error(got)
	}
	if got := trimDeleted("/usr/bin/cryopod"); got != "/usr/bin/cryopod" {
		t.Error(got)
	}
}

func TestSnapshotUID(t *testing.T) {
	tb, err := Snapshot()
	if err != nil {
		t.Fatal(err)
	}
	if got := tb[os.Getpid()].UID; got != os.Getuid() {
		t.Errorf("uid %d, want %d", got, os.Getuid())
	}
}
