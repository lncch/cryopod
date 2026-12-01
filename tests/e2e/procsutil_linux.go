package e2e

import (
	"bytes"
	"fmt"
	"os"
)

// argv returns the exact argv of pid from /proc/<pid>/cmdline.
func argv(pid int) ([]string, error) {
	b, err := os.ReadFile(fmt.Sprintf("/proc/%d/cmdline", pid))
	if err != nil {
		return nil, err
	}
	b = bytes.TrimSuffix(b, []byte{0})
	var out []string
	for _, s := range bytes.Split(b, []byte{0}) {
		out = append(out, string(s))
	}
	return out, nil
}
