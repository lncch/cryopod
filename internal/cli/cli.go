// Package cli is cryopod's command line: run, list, freeze, thaw, version.
package cli

import (
	"fmt"
	"os"
	"regexp"
	"strconv"
	"strings"
	"time"
)

// Version is set at release time via ldflags.
var Version = "0.2.0-dev"

const usage = `usage:
  cryopod run <agent> [args]        start an agent in a pod
  cryopod list [--json]             pods: id, agent, state, memory, idle, title, why awake
  cryopod freeze <id>... | --idle 3h [--dry-run] [--force] [--min-idle 20m]
  cryopod thaw <id>... | --all
  cryopod adopt [--dry-run] [--include-unverified]
  cryopod alias [--fish]            print aliases for agents found on PATH
  cryopod setup [--yes]             add the alias block to your shell file
  cryopod uninstall                 remove that block
  cryopod version`

// Main runs one command and returns the exit code.
func Main(args []string) int {
	if os.Getenv(podEnv) == "1" && os.Getenv(agentEnv) != "" {
		return podMain(args)
	}
	if len(args) == 0 {
		fmt.Fprintln(os.Stderr, usage)
		return 2
	}
	switch args[0] {
	case "run":
		return run(args[1:])
	case "list", "ls":
		return list(args[1:])
	case "freeze":
		return freeze(args[1:])
	case "thaw":
		return thaw(args[1:])
	case "adopt":
		return adoptCmd(args[1:])
	case "alias":
		return aliasCmd(args[1:])
	case "setup":
		return setupCmd(args[1:])
	case "uninstall":
		return uninstallCmd(args[1:])
	case "version", "--version", "-V":
		fmt.Println("cryopod " + Version)
		return 0
	case "help", "-h", "--help":
		fmt.Println(usage)
		return 0
	}
	fmt.Fprintln(os.Stderr, usage)
	return 2
}

var durRe = regexp.MustCompile(`^(\d+(?:\.\d+)?)\s*([smhd]?)$`)

// parseDuration reads 90m, 3h, 1d, 30s; a bare number is minutes (as in v0.1).
func parseDuration(s string) (time.Duration, error) {
	m := durRe.FindStringSubmatch(strings.ToLower(strings.TrimSpace(s)))
	if m == nil {
		return 0, fmt.Errorf("bad duration: %s (try 90m, 3h or 1d)", s)
	}
	n, _ := strconv.ParseFloat(m[1], 64)
	unit := map[string]time.Duration{"s": time.Second, "m": time.Minute, "": time.Minute, "h": time.Hour, "d": 24 * time.Hour}[m[2]]
	return time.Duration(n * float64(unit)), nil
}
