package state

import (
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"
)

func tmpState(t *testing.T) {
	t.Helper()
	t.Setenv("CRYOPOD_STATE", t.TempDir())
}

func deadPID(t *testing.T) int {
	c := exec.Command("true")
	if err := c.Run(); err != nil {
		t.Fatal(err)
	}
	return c.Process.Pid
}

func TestSaveLoadList(t *testing.T) {
	tmpState(t)
	idle := time.Now().Add(-time.Hour).Round(0)
	me := Pod{ID: os.Getpid(), Agent: "claude", Args: []string{"-x"}, Started: time.Now(), State: "running", IdleSince: idle}
	dead := Pod{ID: deadPID(t), Agent: "codex"}
	for _, p := range []Pod{me, dead} {
		if err := Save(p); err != nil {
			t.Fatal(err)
		}
	}
	got, err := Load(me.ID)
	if err != nil || got.Agent != "claude" || len(got.Args) != 1 || !got.IdleSince.Equal(idle) {
		t.Fatalf("Load = %+v, %v", got, err)
	}
	ps, err := List()
	if err != nil || len(ps) != 1 || ps[0].ID != me.ID {
		t.Fatalf("List = %+v, %v", ps, err)
	}
	if _, err := os.Stat(podFile(dead.ID)); !os.IsNotExist(err) {
		t.Error("dead pod file not removed")
	}
	Remove(me.ID)
	if _, err := Load(me.ID); err == nil {
		t.Error("Load after Remove should fail")
	}
}

func echo(r Request) Reply {
	return Reply{OK: r.MinIdleSeconds == 60, Error: r.Op, Pod: Pod{ID: r.Caller}}
}

func TestControlRoundTrip(t *testing.T) {
	tmpState(t)
	id := os.Getpid()
	Save(Pod{ID: id})
	stop, err := Serve(id, echo)
	if err != nil {
		t.Fatal(err)
	}
	r, err := Call(id, Request{Op: "freeze", Caller: 7, MinIdleSeconds: 60}, 2*time.Second)
	if err != nil || !r.OK || r.Error != "freeze" || r.Pod.ID != 7 {
		t.Fatalf("Call = %+v, %v", r, err)
	}
	stop()
	if _, err := os.Stat(socketPath(id)); !os.IsNotExist(err) {
		t.Error("socket not removed")
	}
	start := time.Now()
	if _, err := Call(id, Request{Op: "status"}, time.Second); err == nil {
		t.Error("Call on missing socket should fail")
	}
	if time.Since(start) > 2*time.Second {
		t.Error("Call too slow")
	}
}

func TestLongSocketPathFallback(t *testing.T) {
	d := t.TempDir() + "/" + strings.Repeat("a", 90)
	t.Setenv("CRYOPOD_STATE", d)
	short, _ := os.MkdirTemp("/tmp", "cp")
	t.Cleanup(func() { os.RemoveAll(short) })
	t.Setenv("TMPDIR", short)
	id := os.Getpid()
	p := socketPath(id)
	if strings.HasPrefix(p, d) || len(p) > 100 {
		t.Fatalf("no fallback: %s", p)
	}
	Save(Pod{ID: id})
	if got, _ := Load(id); got.Socket != p {
		t.Errorf("Socket = %q, want %q", got.Socket, p)
	}
	stop, err := Serve(id, echo)
	if err != nil {
		t.Fatal(err)
	}
	defer stop()
	if r, err := Call(id, Request{Op: "status"}, time.Second); err != nil || r.Error != "status" {
		t.Fatalf("Call = %+v, %v", r, err)
	}
}

func TestSlowHandlerStillReplies(t *testing.T) {
	tmpState(t)
	old := readDeadline
	readDeadline = 200 * time.Millisecond
	defer func() { readDeadline = old }()
	id := os.Getpid()
	Save(Pod{ID: id})
	stop, err := Serve(id, func(r Request) Reply { time.Sleep(500 * time.Millisecond); return Reply{OK: true} })
	if err != nil {
		t.Fatal(err)
	}
	defer stop()
	if r, err := Call(id, Request{Op: "freeze"}, 2*time.Second); err != nil || !r.OK {
		t.Fatalf("Call = %+v, %v", r, err)
	}
}

func TestConcurrentSave(t *testing.T) {
	tmpState(t)
	var wg sync.WaitGroup
	for i := 0; i < 20; i++ {
		wg.Add(1)
		go func(i int) {
			defer wg.Done()
			if err := Save(Pod{ID: os.Getpid(), MB: i}); err != nil {
				t.Error(err)
			}
		}(i)
	}
	wg.Wait()
	if _, err := Load(os.Getpid()); err != nil {
		t.Fatal(err)
	}
	if m, _ := filepath.Glob(filepath.Join(PodsDir(), "*.tmp")); len(m) != 0 {
		t.Errorf("leftover temp files: %v", m)
	}
}

func TestEnsureDir(t *testing.T) {
	d := filepath.Join(t.TempDir(), "wide")
	os.Mkdir(d, 0o777)
	os.Chmod(d, 0o777)
	if err := ensureDir(d); err != nil {
		t.Fatal(err)
	}
	if fi, _ := os.Stat(d); fi.Mode().Perm() != 0o700 {
		t.Errorf("mode = %v", fi.Mode().Perm())
	}
	link := filepath.Join(t.TempDir(), "link")
	os.Symlink(d, link)
	if err := ensureDir(link); err == nil {
		t.Error("symlink should be rejected")
	}
}

func TestListSkipsBadID(t *testing.T) {
	tmpState(t)
	os.MkdirAll(PodsDir(), 0o700)
	os.WriteFile(filepath.Join(PodsDir(), "0.json"), []byte("{}"), 0o600)
	if ps, _ := List(); len(ps) != 0 {
		t.Errorf("List = %+v", ps)
	}
}

// v0.1 pod files: unparseable or without "id". Dead ones are removed; a live one is not listed.
func TestListCleansV01Leftovers(t *testing.T) {
	tmpState(t)
	if err := os.MkdirAll(PodsDir(), 0o700); err != nil {
		t.Fatal(err)
	}
	dead, live := deadPID(t), os.Getpid()
	broken := podFile(dead)
	os.WriteFile(broken, []byte(`{"pid": 1, "started": 1764500000.5, "frozen_at": 17645`), 0o600)
	os.WriteFile(podFile(live), []byte(`{"pid": `+strconv.Itoa(live)+`, "agent": "claude"}`), 0o600)
	ps, err := List()
	if err != nil || len(ps) != 0 {
		t.Fatalf("List = %+v, %v", ps, err)
	}
	if _, err := os.Stat(broken); !os.IsNotExist(err) {
		t.Error("dead v0.1 file not removed")
	}
	if _, err := os.Stat(podFile(live)); err != nil {
		t.Error("a live process's file must be left alone")
	}
}
