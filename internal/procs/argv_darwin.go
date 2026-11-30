package procs

import (
	"bytes"
	"encoding/binary"
	"errors"

	"golang.org/x/sys/unix"
)

// Argv returns the exact argv of pid.
func Argv(pid int) ([]string, error) {
	b, err := unix.SysctlRaw("kern.procargs2", pid)
	if err != nil {
		return nil, err
	}
	return parseProcargs(b)
}

// parseProcargs reads kern.procargs2: int32 argc, exec path, NUL padding, then
// argc NUL-terminated strings. The kernel pads path+NUL to a multiple of 8
// bytes (measured on macOS), so an empty argv[0] is not eaten as padding.
func parseProcargs(b []byte) ([]string, error) {
	if len(b) < 4 {
		return nil, errors.New("procargs2 too short")
	}
	argc := int(binary.NativeEndian.Uint32(b))
	b = b[4:]
	i := bytes.IndexByte(b, 0)
	if i < 0 {
		return nil, errors.New("procargs2 malformed: no exec path end")
	}
	start := (i + 1 + 7) &^ 7
	if start > len(b) {
		start = len(b)
	}
	b = b[start:]
	var out []string
	for len(out) < argc && len(b) > 0 {
		i := bytes.IndexByte(b, 0)
		if i < 0 { // missing final NUL: keep what is there
			out = append(out, string(b))
			break
		}
		out = append(out, string(b[:i]))
		b = b[i+1:]
	}
	return out, nil
}

// ExecPath is the file pid was started from. A process can change its argv[0] (a pod does), not this.
func ExecPath(pid int) (string, error) {
	b, err := unix.SysctlRaw("kern.procargs2", pid)
	if err != nil || len(b) < 4 {
		return "", errors.New("procargs2 unreadable")
	}
	b = b[4:]
	i := bytes.IndexByte(b, 0)
	if i < 0 {
		i = len(b)
	}
	return string(b[:i]), nil
}
