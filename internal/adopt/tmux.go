package adopt

import (
	"bytes"
	"errors"
	"os/exec"
	"slices"
	"strconv"
	"strings"

	"github.com/lncch/cryopod/internal/agents"
	"github.com/lncch/cryopod/internal/procs"
)

var tmuxMux = mux{
	name: "tmux",
	panes: func(t procs.Table) ([]pane, error) {
		out, err := exec.Command("tmux", "list-panes", "-a", "-F", "#{pane_id} #{pane_pid} #{pane_current_path}").Output()
		var ee *exec.ExitError
		if errors.As(err, &ee) && bytes.Contains(ee.Stderr, []byte("no server running")) {
			return nil, nil // no tmux server means no tmux panes
		}
		if err != nil {
			return nil, err
		}
		var res []pane
		for _, line := range strings.Split(string(out), "\n") {
			f := strings.SplitN(line, " ", 3)
			if len(f) < 3 {
				continue
			}
			root, err := strconv.Atoi(f[1])
			if err != nil {
				continue
			}
			isAgent := func(p int) bool { return slices.Contains(agents.Names(), t[p].Comm) }
			kids := t.Descendants(root)
			for _, p := range kids {
				if !isAgent(p) {
					continue
				}
				// outermost only: a nested agent (or a pod's child) is not the pane's own agent
				nested := false
				for a := range t.Ancestors(p) {
					nested = nested || (a != p && isAgent(a) && slices.Contains(kids, a))
				}
				if nested {
					continue
				}
				argv, err := procs.Argv(p)
				if err != nil || len(argv) == 0 {
					continue
				}
				argv[0] = t[p].Comm
				res = append(res, pane{f[0], p, t[p].Comm, argv, f[2]})
			}
		}
		return res, nil
	},
	read: func(id string) (string, error) {
		out, err := exec.Command("tmux", "capture-pane", "-e", "-p", "-t", id).Output()
		return string(out), err
	},
	typ: func(id, cmd string) error {
		if err := exec.Command("tmux", "send-keys", "-t", id, "-l", cmd).Run(); err != nil {
			return err
		}
		return exec.Command("tmux", "send-keys", "-t", id, "Enter").Run()
	},
}
