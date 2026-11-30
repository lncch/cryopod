package e2e

import (
	"os"
	"path/filepath"
	"regexp"
	"strings"
	"testing"
	"time"
)

// Mask rule (also in tests/golden/README.md): the time and the memory figure vary per run.
var (
	maskTime = regexp.MustCompile(`Frozen at [A-Z][a-z]{2} \d\d:\d\d`)
	maskMB   = regexp.MustCompile(`about \d+ MB`)
)

func maskFrozen(s string) string {
	s = maskTime.ReplaceAllString(s, "Frozen at <DAY HH:MM>")
	return maskMB.ReplaceAllString(s, "about <N> MB")
}

// TestGoldenFrozenScreen compares the exact bytes a pod draws on freeze with tests/golden/frozen_screen.bin.
// UPDATE_GOLDEN=1 rewrites the file (done once, from the Go v0.2.1 binary).
func TestGoldenFrozenScreen(t *testing.T) {
	p := startPod(t)
	p.freezeForce()
	const tail = "(q: stay closed)\r\n\r\n   "
	var got string
	if !waitFor(5*time.Second, func() bool {
		out := p.out.String()
		i := strings.LastIndex(out, "\x1b[?1049l\x1b[?25h")
		j := strings.LastIndex(out, tail)
		if i < 0 || j < i {
			return false
		}
		got = out[i : j+len(tail)]
		return true
	}) {
		t.Fatalf("no frozen screen in output: %q", p.out.String())
	}
	// wake_on_focus is pinned off: XDG_CONFIG_HOME is an empty temp dir (no config.toml), so the
	// default applies and no focus-reporting sequence follows the screen.
	if _, err := os.Stat(filepath.Join(p.dir, "cfg", "cryopod", "config.toml")); err == nil {
		t.Fatal("a config.toml exists: wake_on_focus is not pinned to its default (off)")
	}
	time.Sleep(300 * time.Millisecond)
	if out := p.out.String(); strings.Contains(out[strings.LastIndex(out, tail):], "\x1b[?1004h") {
		t.Fatal("focus reporting turned on after the frozen screen; wake_on_focus must be off")
	}
	got = maskFrozen(got)
	path := filepath.Join("..", "golden", "frozen_screen.bin")
	if os.Getenv("UPDATE_GOLDEN") == "1" {
		if err := os.WriteFile(path, []byte(got), 0o644); err != nil {
			t.Fatal(err)
		}
		return
	}
	want, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	if got != string(want) {
		t.Fatalf("frozen screen differs\n got: %q\nwant: %q", got, want)
	}
}
