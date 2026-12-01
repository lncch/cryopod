package e2e

import (
	"os/exec"
	"path/filepath"
	"sort"
	"strings"
	"testing"
	"time"

	"github.com/creack/pty"
)

// roundTrips sends n single bytes to cmd on a PTY and times each echo.
func roundTrips(t *testing.T, name string, args []string, n int) time.Duration {
	t.Helper()
	dir, env := testEnv(t, "FAKE_ECHO=1")
	cmd := exec.Command(name, args...)
	cmd.Env, cmd.Dir = env, dir
	ptmx, err := pty.StartWithSize(cmd, &pty.Winsize{Rows: 24, Cols: 80})
	if err != nil {
		t.Fatal(err)
	}
	defer func() { cmd.Process.Kill(); cmd.Wait(); ptmx.Close() }()
	var acc syncBuf
	ch := make(chan struct{}, 4096)
	go func() {
		b := make([]byte, 4096)
		for {
			k, err := ptmx.Read(b)
			// Store the bytes before signalling them: the READY wait below
			// checks acc on each signal, so signalling first could miss the
			// last byte and wait out the deadline (seen once in an amd64 run).
			acc.Write(b[:k])
			for i := 0; i < k; i++ {
				ch <- struct{}{}
			}
			if err != nil {
				return
			}
		}
	}()
	// wait for READY (one byte each, drained below)
	deadline := time.After(10 * time.Second)
	for !contains(acc.String(), "READY") {
		select {
		case <-ch:
		case <-deadline:
			t.Fatal("no READY")
		}
	}
	time.Sleep(300 * time.Millisecond)
	for len(ch) > 0 {
		<-ch
	}
	ds := make([]time.Duration, 0, n)
	for i := 0; i < n; i++ {
		t0 := time.Now()
		ptmx.Write([]byte{'a'})
		select {
		case <-ch:
		case <-time.After(5 * time.Second):
			t.Fatalf("%s: no echo at byte %d", name, i)
		}
		ds = append(ds, time.Since(t0))
		time.Sleep(5 * time.Millisecond)
	}
	sort.Slice(ds, func(i, j int) bool { return ds[i] < ds[j] })
	return ds[n/2]
}

func contains(s, sub string) bool { return strings.Contains(s, sub) }

func TestTypingLag(t *testing.T) {
	const n = 200
	direct := roundTrips(t, filepath.Join(root, "bin", "claude"), nil, n)
	piped := roundTrips(t, filepath.Join(root, "bin", "cryopod"), []string{"run", "claude"}, n)
	t.Logf("median direct=%v via cryopod=%v overhead=%v", direct, piped, piped-direct)
	if piped-direct > 10*time.Millisecond {
		t.Fatalf("median overhead %v exceeds 10ms", piped-direct)
	}
}
