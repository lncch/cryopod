package config

import (
	"os"
	"path/filepath"
	"testing"
)

func setup(t *testing.T, body string) {
	t.Helper()
	d := t.TempDir()
	t.Setenv("XDG_CONFIG_HOME", d)
	t.Setenv("CRYOPOD_IDLE_MINUTES", "")
	if body != "" {
		os.MkdirAll(filepath.Join(d, "cryopod"), 0o755)
		os.WriteFile(filepath.Join(d, "cryopod", "config.toml"), []byte(body), 0o644)
	}
}

func TestConfigLayers(t *testing.T) {
	setup(t, "idle_minutes = 10\nwake_on_focus = true\n[agents.codex]\nidle_minutes = 5\n")
	for agent, want := range map[string]float64{"claude": 10, "codex": 5, "gemini": 0, "opencode": 0, "other": 10} {
		if got := LoadConfig(agent).IdleMinutes; got != want {
			t.Errorf("%s = %v, want %v", agent, got, want)
		}
	}
	if !LoadConfig("gemini").WakeOnFocus {
		t.Error("top-level wake_on_focus should apply")
	}
	t.Setenv("CRYOPOD_IDLE_MINUTES", "2")
	if got := LoadConfig("claude").IdleMinutes; got != 2 {
		t.Errorf("env claude = %v", got)
	}
	// the env var applies only where auto-freeze is on by default; [agents.codex] still decides codex
	if got := LoadConfig("codex").IdleMinutes; got != 5 {
		t.Errorf("env codex = %v, want 5 from [agents.codex]", got)
	}
	if got := LoadConfig("gemini").IdleMinutes; got != 0 {
		t.Errorf("env gemini = %v, want 0", got)
	}
}

func TestConfigDefaults(t *testing.T) {
	setup(t, "")
	if got := LoadConfig("claude"); got.IdleMinutes != 30 || got.WakeOnFocus {
		t.Errorf("claude = %+v", got)
	}
	for _, a := range []string{"codex", "gemini", "opencode"} {
		if got := LoadConfig(a); got.IdleMinutes != 0 || got.WakeOnFocus {
			t.Errorf("%s = %+v", a, got)
		}
	}
}

func TestConfigBadFileFallsBack(t *testing.T) {
	setup(t, "idle_minutes = [")
	if got := LoadConfig("claude").IdleMinutes; got != 30 {
		t.Errorf("got %v", got)
	}
}
