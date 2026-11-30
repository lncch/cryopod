package cli

import (
	"bufio"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"

	"github.com/lncch/cryopod/internal/agents"
	"golang.org/x/term"
)

const (
	startMarker = "# >>> cryopod >>>"
	endMarker   = "# <<< cryopod <<<"
)

func aliasCmd(args []string) int { return aliasRun(args, os.Stdout) }

// aliasRun runs at every shell start: PATH lookups only, nothing slow.
func aliasRun(args []string, out io.Writer) int {
	fish := len(args) == 1 && args[0] == "--fish"
	if len(args) > 0 && !fish {
		fmt.Fprintln(os.Stderr, "usage: cryopod alias [--fish]")
		return 2
	}
	for _, n := range agents.Names() {
		if _, err := exec.LookPath(n); err != nil {
			continue
		}
		if fish {
			fmt.Fprintf(out, "alias %s 'cryopod run %s'\n", n, n)
		} else {
			fmt.Fprintf(out, "alias %s='cryopod run %s'\n", n, n)
		}
	}
	return 0
}

func blockText(shell string) string {
	// if/fi, not &&: with cryopod missing the shell's $? stays 0
	line := `if command -v cryopod >/dev/null 2>&1; then eval "$(cryopod alias)"; fi`
	if shell == "fish" {
		line = "type -q cryopod; and cryopod alias --fish | source"
	}
	return startMarker + "\n" + line + "\n" + endMarker + "\n"
}

// rcFiles lists the files to edit for a shell; nil for an unknown shell.
func rcFiles(shell, home string) []string {
	switch shell {
	case "zsh":
		return []string{filepath.Join(home, ".zshrc")}
	case "bash":
		fs := []string{filepath.Join(home, ".bashrc")}
		bp := filepath.Join(home, ".bash_profile")
		if b, err := os.ReadFile(bp); runtime.GOOS == "darwin" && err == nil && !strings.Contains(string(b), ".bashrc") {
			fs = append(fs, bp)
		}
		return fs
	case "fish":
		return []string{filepath.Join(home, ".config", "fish", "config.fish")}
	}
	return nil
}

func hasBlock(s string) bool {
	return strings.Contains(s, startMarker+"\n") || strings.HasSuffix(s, startMarker)
}

// writeThrough writes atomically to the real file behind a symlink, keeping its mode.
func writeThrough(path string, data []byte) error {
	if p, err := filepath.EvalSymlinks(path); err == nil {
		path = p
	}
	mode := os.FileMode(0o644)
	if fi, err := os.Stat(path); err == nil {
		mode = fi.Mode().Perm()
	}
	if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
		return err
	}
	tmp, err := os.CreateTemp(filepath.Dir(path), ".cryopod-*")
	if err != nil {
		return err
	}
	defer os.Remove(tmp.Name())
	if _, err := tmp.Write(data); err != nil {
		tmp.Close()
		return err
	}
	if err := tmp.Chmod(mode); err != nil {
		tmp.Close()
		return err
	}
	if err := tmp.Close(); err != nil {
		return err
	}
	return os.Rename(tmp.Name(), path)
}

func setupCmd(args []string) int {
	return setupRun(args, os.Stdin, os.Stdout, term.IsTerminal(0))
}

func setupRun(args []string, in io.Reader, out io.Writer, tty bool) int {
	yes := false
	for _, a := range args {
		if a != "--yes" {
			fmt.Fprintln(os.Stderr, "usage: cryopod setup [--yes]")
			return 2
		}
		yes = true
	}
	home, err := os.UserHomeDir()
	shell := filepath.Base(os.Getenv("SHELL"))
	if err != nil {
		fmt.Fprintln(os.Stderr, "cryopod:", err)
		return 1
	}
	files := rcFiles(shell, home)
	if files == nil {
		fmt.Fprintf(out, "Unknown shell %q. Add these lines to your shell's startup file:\n", os.Getenv("SHELL"))
		for _, n := range agents.Names() {
			fmt.Fprintf(out, "alias %s='cryopod run %s'\n", n, n)
		}
		fmt.Fprintln(out, "Or, in a POSIX shell: "+`eval "$(cryopod alias)"`)
		return 0
	}
	r := bufio.NewReader(in)
	for _, f := range files {
		old, _ := os.ReadFile(f)
		if hasBlock(string(old)) {
			fmt.Fprintf(out, "%s: already set up. Nothing changed.\n", f)
			continue
		}
		fmt.Fprintf(out, "Add this to %s:\n\n%s\n", f, blockText(shell))
		if !yes {
			if !tty {
				fmt.Fprintln(out, "Not a terminal, so nothing was written. Add it by hand, or run: cryopod setup --yes")
				continue
			}
			fmt.Fprint(out, "Add it? [y/N] ")
			ans, _ := r.ReadString('\n')
			if a := strings.ToLower(strings.TrimSpace(ans)); a != "y" && a != "yes" {
				fmt.Fprintln(out, "Nothing written.")
				continue
			}
		}
		s := string(old)
		if s != "" && !strings.HasSuffix(s, "\n") {
			s += "\n"
		}
		if err := writeThrough(f, []byte(s+blockText(shell))); err != nil {
			fmt.Fprintln(os.Stderr, "cryopod:", err)
			return 1
		}
		fmt.Fprintf(out, "Added to %s. Open a new shell to use it.\n", f)
	}
	return 0
}

func uninstallCmd(args []string) int {
	if len(args) > 0 {
		fmt.Fprintln(os.Stderr, "usage: cryopod uninstall")
		return 2
	}
	return uninstallRun(os.Stdout)
}

// uninstallRun strips the marker block from every known rc file, touching nothing else.
func uninstallRun(out io.Writer) int {
	home, err := os.UserHomeDir()
	if err != nil {
		fmt.Fprintln(os.Stderr, "cryopod:", err)
		return 1
	}
	found, code := false, 0
	for _, f := range []string{".zshrc", ".bashrc", ".bash_profile", ".config/fish/config.fish"} {
		f = filepath.Join(home, f)
		b, err := os.ReadFile(f)
		if err != nil || !hasBlock(string(b)) {
			continue
		}
		found = true
		var keep strings.Builder
		in, done := false, false
		for _, l := range strings.SplitAfter(string(b), "\n") {
			t := strings.TrimRight(l, "\r\n")
			switch {
			case !done && !in && t == startMarker:
				in = true
			case in && t == endMarker:
				in, done = false, true
			case !in:
				keep.WriteString(l)
			}
		}
		if in { // no end marker: removing would eat the rest of the file
			fmt.Fprintf(os.Stderr, "cryopod: %s: start marker without end marker; left unchanged\n", f)
			code = 1
			continue
		}
		if err := writeThrough(f, []byte(keep.String())); err != nil {
			fmt.Fprintln(os.Stderr, "cryopod:", err)
			code = 1
			continue
		}
		fmt.Fprintf(out, "Removed the cryopod block from %s.\n", f)
	}
	if !found {
		fmt.Fprintln(out, "no cryopod block found. Nothing to remove.")
	}
	return code
}
