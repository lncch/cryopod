package cli

import (
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"syscall"

	"github.com/lncch/cryopod/internal/agents"
	"github.com/lncch/cryopod/internal/config"
	"github.com/lncch/cryopod/internal/pod"
	"github.com/lncch/cryopod/internal/state"
	"golang.org/x/term"
)

// The pod re-executes cryopod with argv[0] set to the agent's name (herdr finds agents by
// process name); these tell the second exec it is the pod and which agent to run.
const (
	podEnv   = "CRYOPOD_POD"
	agentEnv = "CRYOPOD_AGENT"
)

func run(args []string) int {
	if len(args) == 0 {
		fmt.Fprintln(os.Stderr, "usage: cryopod run <agent> [args ...]")
		return 2
	}
	name, rest := args[0], args[1:]
	bin, err := exec.LookPath(name)
	if err != nil {
		fmt.Fprintf(os.Stderr, "cryopod: %s: command not found\n", name)
		return 127
	}
	a := agents.New(filepath.Base(name), bin, state.StateDir())
	if a == nil || !term.IsTerminal(0) || !term.IsTerminal(1) || !a.Interactive(rest) {
		err = syscall.Exec(bin, append([]string{name}, rest...), os.Environ())
		fmt.Fprintf(os.Stderr, "cryopod: exec %s: %v\n", bin, err)
		return 126
	}
	self, err := os.Executable()
	if err == nil {
		env := append(os.Environ(), podEnv+"=1", agentEnv+"="+name)
		err = syscall.Exec(self, append([]string{filepath.Base(name)}, rest...), env)
	}
	fmt.Fprintf(os.Stderr, "cryopod: start pod: %v\n", err)
	return 1
}

// podMain is the re-executed pod; args are the agent's own arguments.
func podMain(args []string) int {
	name := os.Getenv(agentEnv)
	os.Unsetenv(podEnv) // the agent and anything it runs (a nested cryopod) must not see these
	os.Unsetenv(agentEnv)
	bin, err := exec.LookPath(name)
	if err != nil {
		fmt.Fprintf(os.Stderr, "cryopod: %s: command not found\n", name)
		return 127
	}
	a := agents.New(filepath.Base(name), bin, state.StateDir())
	if a == nil {
		fmt.Fprintf(os.Stderr, "cryopod: %s: not a supported agent\n", name)
		return 2
	}
	return pod.Run(a, name, args, config.LoadConfig(a.Name()))
}
