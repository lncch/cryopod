package e2e

import (
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/creack/pty"
)

// TestCapturePodFixtures copies real pod files written by the binary under test into $CAPTURE_PODS.
// It is a one-off tool (run against Go v0.2.1) and skips unless CAPTURE_PODS is set.
func TestCapturePodFixtures(t *testing.T) {
	out := os.Getenv("CAPTURE_PODS")
	if out == "" {
		t.Skip("set CAPTURE_PODS=<dir> to capture pod files")
	}
	copyPod := func(p *pod, name string) {
		t.Helper()
		var b []byte
		var err error
		if !waitFor(5*time.Second, func() bool {
			b, err = os.ReadFile(filepath.Join(p.dir, "s", "pods", p.id()+".json"))
			return err == nil && len(b) > 0
		}) {
			t.Fatalf("no pod file for %s", name)
		}
		if err := os.WriteFile(filepath.Join(out, name+".json"), b, 0o644); err != nil {
			t.Fatal(err)
		}
	}
	// awake: started with args; frozen: the same kind of pod after freeze --force.
	a := startPod(t)
	copyPod(a, "awake")
	f := startPod(t)
	f.freezeForce()
	copyPod(f, "frozen")
	// never frozen, started without args: frozen_at is the zero time and args is [].
	dir, env := testEnv(t)
	c := exec.Command(filepath.Join(root, "bin", "cryopod"), "run", "claude")
	c.Env, c.Dir = env, dir
	ptmx, err := pty.StartWithSize(c, &pty.Winsize{Rows: 24, Cols: 80})
	if err != nil {
		t.Fatal(err)
	}
	defer func() { c.Process.Kill(); c.Wait(); ptmx.Close() }()
	np := &pod{t: t, dir: dir, cmd: c}
	var b []byte
	if !waitFor(5*time.Second, func() bool {
		b, err = os.ReadFile(filepath.Join(dir, "s", "pods", np.id()+".json"))
		return err == nil && strings.Contains(string(b), `"args":[]`)
	}) {
		t.Fatalf("no no-args pod file: %s", b)
	}
	if err := os.WriteFile(filepath.Join(out, "never-frozen-no-args.json"), b, 0o644); err != nil {
		t.Fatal(err)
	}
}
