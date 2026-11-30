package cli

import (
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"time"

	"github.com/lncch/cryopod/internal/pod"
	"github.com/lncch/cryopod/internal/state"
)

// list reads pod files only (pods refresh them each tick), so it never waits behind a freeze.
func list(args []string) int {
	asJSON := len(args) > 0 && args[0] == "--json"
	pods, err := state.List()
	if err != nil {
		fmt.Fprintln(os.Stderr, "cryopod:", err)
		return 1
	}
	if asJSON {
		if pods == nil {
			pods = []state.Pod{}
		}
		b, _ := json.MarshalIndent(pods, "", "  ")
		fmt.Println(string(b))
		return 0
	}
	if len(pods) == 0 {
		fmt.Println("No pods. Start agents with `cryopod run <agent>`.")
		return 0
	}
	fmt.Printf("%7s  %-8s %-10s %7s  %11s  %s\n", "ID", "AGENT", "STATE", "MEMORY", "IDLE", "TITLE / FOLDER")
	total := 0
	for _, p := range pods {
		st, idle, note, mb := "awake", "?", "", p.MB
		title := p.Title
		if title == "" {
			title = filepath.Base(p.Cwd)
		}
		switch {
		case p.State == "frozen":
			st, mb, idle = "frozen", 0, pod.Ago(time.Since(p.FrozenAt))
		case p.WhyAwake == "" && !p.IdleSince.IsZero():
			st = "can freeze"
			total += mb
		case p.WhyAwake != "":
			note = "   (" + p.WhyAwake + ")"
		}
		if p.State != "frozen" && !p.IdleSince.IsZero() {
			idle = pod.Ago(time.Since(p.IdleSince))
		}
		if r := []rune(title); len(r) > 40 {
			title = string(r[:40])
		}
		fmt.Printf("%7d  %-8s %-10s %4d MB  %11s  %s%s\n", p.ID, p.Agent, st, mb, idle, title, note)
	}
	fmt.Printf("\nFreezing every 'can freeze' pod frees about %d MB.\n", total)
	return 0
}
