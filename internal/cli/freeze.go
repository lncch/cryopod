package cli

import (
	"fmt"
	"os"
	"path/filepath"
	"strconv"
	"time"

	"github.com/lncch/cryopod/internal/state"
)

// A freeze waits up to 20 s for the agent, and may queue behind another request.
const freezeTimeout = 60 * time.Second

func title(p state.Pod) string {
	t := p.Title
	if t == "" {
		t = filepath.Base(p.Cwd)
	}
	if r := []rune(t); len(r) > 50 {
		t = string(r[:50])
	}
	return t
}

func freeze(args []string) int {
	var ids []string
	var idle time.Duration
	minIdle, byIdle, dry, force := 20*time.Minute, false, false, false
	for i := 0; i < len(args); i++ {
		switch a := args[i]; a {
		case "--idle", "--min-idle":
			if i+1 >= len(args) {
				fmt.Fprintln(os.Stderr, "cryopod: "+a+" needs a duration (90m, 3h, 1d)")
				return 2
			}
			i++
			d, err := parseDuration(args[i])
			if err != nil {
				fmt.Fprintln(os.Stderr, "cryopod:", err)
				return 2
			}
			if a == "--idle" {
				idle, byIdle = d, true
			} else {
				minIdle = d
			}
		case "--dry-run":
			dry = true
		case "--force":
			force = true
		default:
			ids = append(ids, a)
		}
	}
	if len(ids) == 0 && !byIdle {
		fmt.Fprintln(os.Stderr, "usage: cryopod freeze <id> [<id> ...] | cryopod freeze --idle 3h [--dry-run] [--force]")
		return 2
	}
	if byIdle {
		minIdle = idle
	}
	pods, err := state.List()
	if err != nil {
		fmt.Fprintln(os.Stderr, "cryopod:", err)
		return 1
	}
	byID := map[string]state.Pod{}
	for _, p := range pods {
		byID[strconv.Itoa(p.ID)] = p
	}
	if len(ids) == 0 {
		for _, p := range pods {
			if p.State != "frozen" {
				ids = append(ids, strconv.Itoa(p.ID))
			}
		}
	}
	op := "freeze"
	if dry {
		op = "check"
	}
	freed, failed := 0, false
	for _, id := range ids {
		p, ok := byID[id]
		if !ok {
			fmt.Printf("  %s: no such pod\n", id)
			failed = true
			continue
		}
		rep, err := state.Call(p.ID, state.Request{Op: op, Force: force, Caller: os.Getpid(),
			MinIdleSeconds: minIdle.Seconds()}, freezeTimeout)
		switch {
		case err != nil:
			fmt.Printf("  %s: no answer from the pod: %v\n", id, err)
			failed = true
		case !rep.OK:
			fmt.Printf("  %s: skipped, %s\n", id, rep.Error)
			failed = true
		case dry:
			fmt.Printf("  would freeze %s: %s, %d MB  (%s)\n", id, rep.Pod.Agent, rep.Pod.MB, title(rep.Pod))
			freed += rep.Pod.MB
		default:
			fmt.Printf("  %s: frozen, freed about %d MB  (%s)\n", id, rep.Pod.MB, title(rep.Pod))
			freed += rep.Pod.MB
		}
	}
	if dry {
		fmt.Printf("Would free about %d MB.\n", freed)
	} else {
		fmt.Printf("Freed about %d MB.\n", freed)
	}
	if failed && !byIdle {
		return 1
	}
	return 0
}

func thaw(args []string) int {
	pods, err := state.List()
	if err != nil {
		fmt.Fprintln(os.Stderr, "cryopod:", err)
		return 1
	}
	byID := map[string]state.Pod{}
	var frozen []string
	for _, p := range pods {
		byID[strconv.Itoa(p.ID)] = p
		if p.State == "frozen" {
			frozen = append(frozen, strconv.Itoa(p.ID))
		}
	}
	ids := args
	if len(args) == 1 && args[0] == "--all" {
		ids = frozen
		if len(ids) == 0 {
			fmt.Println("No frozen pods.")
			return 0
		}
	}
	if len(ids) == 0 {
		fmt.Fprintln(os.Stderr, "usage: cryopod thaw <id> [<id> ...] | cryopod thaw --all")
		return 2
	}
	code := 0
	for _, id := range ids {
		p, ok := byID[id]
		if !ok {
			fmt.Printf("  %s: no such pod\n", id)
			code = 1
			continue
		}
		rep, err := state.Call(p.ID, state.Request{Op: "thaw", Caller: os.Getpid()}, 15*time.Second)
		switch {
		case err != nil:
			fmt.Printf("  %s: no answer from the pod: %v\n", id, err)
			code = 1
		case !rep.OK:
			fmt.Printf("  %s: %s\n", id, rep.Error)
			code = 1
		default:
			fmt.Printf("  %s: thawed  (%s)\n", id, title(p))
		}
	}
	return code
}
