// Package config loads cryopod settings: defaults, then file, then env.
package config

import (
	"os"
	"path/filepath"
	"strconv"

	"github.com/BurntSushi/toml"
)

type Config struct {
	IdleMinutes float64
	WakeOnFocus bool
}

type section struct {
	IdleMinutes *float64 `toml:"idle_minutes"`
	WakeOnFocus *bool    `toml:"wake_on_focus"`
}

type file struct {
	section
	Agents map[string]section `toml:"agents"`
}

func path() string {
	if d := os.Getenv("XDG_CONFIG_HOME"); d != "" {
		return filepath.Join(d, "cryopod", "config.toml")
	}
	h, _ := os.UserHomeDir()
	return filepath.Join(h, ".config", "cryopod", "config.toml")
}

// LoadConfig returns settings for one agent. A missing or broken file means defaults.
func LoadConfig(agent string) Config {
	c := Config{}
	autoFreeze := true // top-level idle_minutes and the env var must not enable it for these three
	switch agent {
	case "claude":
		c.IdleMinutes = 30
	case "codex", "gemini", "opencode":
		autoFreeze = false
	}
	var f file
	if _, err := toml.DecodeFile(path(), &f); err == nil {
		if f.IdleMinutes != nil && autoFreeze {
			c.IdleMinutes = *f.IdleMinutes
		}
		if f.WakeOnFocus != nil {
			c.WakeOnFocus = *f.WakeOnFocus
		}
		if a, ok := f.Agents[agent]; ok {
			if a.IdleMinutes != nil {
				c.IdleMinutes = *a.IdleMinutes
			}
			if a.WakeOnFocus != nil {
				c.WakeOnFocus = *a.WakeOnFocus
			}
		}
	}
	// like top-level idle_minutes, the env var never turns auto-freeze on for codex, gemini, opencode
	if v, err := strconv.ParseFloat(os.Getenv("CRYOPOD_IDLE_MINUTES"), 64); err == nil && autoFreeze {
		c.IdleMinutes = v
	}
	return c
}
