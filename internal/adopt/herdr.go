package adopt

import (
	"encoding/json"
	"fmt"
	"os/exec"
	"slices"
	"strings"

	"github.com/lncch/cryopod/internal/agents"
	"github.com/lncch/cryopod/internal/procs"
)

// herdrJSON runs herdr and returns the "result" object of its {"id":..,"result":{..}} reply.
func herdrJSON(args ...string) (json.RawMessage, error) {
	out, err := exec.Command("herdr", args...).Output()
	if err != nil {
		return nil, fmt.Errorf("herdr %s: %w", strings.Join(args, " "), err)
	}
	var r struct{ Result json.RawMessage }
	if err := json.Unmarshal(out, &r); err != nil {
		return nil, fmt.Errorf("herdr %s: bad JSON: %w", strings.Join(args, " "), err)
	}
	return r.Result, nil
}

var herdrMux = mux{
	name: "herdr",
	panes: func(procs.Table) ([]pane, error) {
		raw, err := herdrJSON("agent", "list")
		if err != nil {
			return nil, err
		}
		var l struct {
			Agents []struct {
				PaneID string `json:"pane_id"`
				Agent  string `json:"agent"`
			} `json:"agents"`
		}
		if err := json.Unmarshal(raw, &l); err != nil {
			return nil, err
		}
		var out []pane
		for _, a := range l.Agents {
			if !slices.Contains(agents.Names(), a.Agent) {
				continue
			}
			raw, err := herdrJSON("pane", "process-info", "--pane", a.PaneID)
			if err != nil {
				return nil, err
			}
			var pi struct {
				Info struct {
					FG []struct {
						PID   int      `json:"pid"`
						Argv0 string   `json:"argv0"`
						Argv  []string `json:"argv"`
						Cwd   string   `json:"cwd"`
					} `json:"foreground_processes"`
				} `json:"process_info"`
			}
			if err := json.Unmarshal(raw, &pi); err != nil {
				return nil, err
			}
			for _, f := range pi.Info.FG {
				if f.Argv0 == a.Agent {
					out = append(out, pane{a.PaneID, f.PID, a.Agent, f.Argv, f.Cwd})
					break
				}
			}
		}
		return out, nil
	},
	read: func(id string) (string, error) {
		out, err := exec.Command("herdr", "pane", "read", id, "--source", "visible", "--format", "ansi").Output()
		return string(out), err
	},
	typ: func(id, cmd string) error {
		return exec.Command("herdr", "pane", "run", id, cmd).Run()
	},
}
