package state

import (
	"os"
	"os/exec"
	"strings"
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
	me := Pod{ID: os.Getpid(), Agent: "claude", Args: []string{"-x"}, Started: time.Now(), State: "running"}
	dead := Pod{ID: deadPID(t), Agent: "codex"}
	for _, p := range []Pod{me, dead} {
		if err := Save(p); err != nil {
			t.Fatal(err)
		}
	}
	got, err := Load(me.ID)
	if err != nil || got.Agent != "claude" || len(got.Args) != 1 {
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

func echo(r Request) Reply { return Reply{OK: true, Error: r.Op, Pod: Pod{ID: r.Caller}} }

func TestControlRoundTrip(t *testing.T) {
	tmpState(t)
	id := os.Getpid()
	Save(Pod{ID: id})
	stop, err := Serve(id, echo)
	if err != nil {
		t.Fatal(err)
	}
	r, err := Call(id, Request{Op: "freeze", Caller: 7}, 2*time.Second)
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
