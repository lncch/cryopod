package e2e

import "golang.org/x/sys/unix"

// argv returns the exact argv of pid from kern.procargs2.
func argv(pid int) ([]string, error) {
	b, err := unix.SysctlRaw("kern.procargs2", pid)
	if err != nil {
		return nil, err
	}
	return parseProcargs(b)
}
