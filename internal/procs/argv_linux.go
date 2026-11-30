package procs

import (
	"bytes"
	"fmt"
	"os"
)

// Argv returns the exact argv of pid.
func Argv(pid int) ([]string, error) {
	b, err := os.ReadFile(fmt.Sprintf("/proc/%d/cmdline", pid))
	if err != nil {
		return nil, err
	}
	b = bytes.TrimSuffix(b, []byte{0})
	return splitNul(b), nil
}

func splitNul(b []byte) []string {
	var out []string
	for _, s := range bytes.Split(b, []byte{0}) {
		out = append(out, string(s))
	}
	return out
}

// ExecPath is the file pid was started from. A process can change its argv[0] (a pod does), not this.
func ExecPath(pid int) (string, error) {
	p, err := os.Readlink(fmt.Sprintf("/proc/%d/exe", pid))
	return trimDeleted(p), err
}
