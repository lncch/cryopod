package cli

import (
	"bytes"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
)

func env(t *testing.T, shell string) string {
	home := t.TempDir()
	t.Setenv("HOME", home)
	t.Setenv("SHELL", shell)
	return home
}

func setupWith(t *testing.T, answer string, tty bool, args ...string) (int, string) {
	var out bytes.Buffer
	code := setupRun(args, strings.NewReader(answer), &out, tty)
	return code, out.String()
}

func read(t *testing.T, p string) string {
	b, err := os.ReadFile(p)
	if err != nil {
		t.Fatal(err)
	}
	return string(b)
}

func TestSetupAsksAndWrites(t *testing.T) {
	home := env(t, "/bin/zsh")
	rc := filepath.Join(home, ".zshrc")
	os.WriteFile(rc, []byte("export A=1\n"), 0o600)
	setupWith(t, "n\n", true)
	if read(t, rc) != "export A=1\n" {
		t.Fatal("n must not write")
	}
	setupWith(t, "", true) // EOF = no
	if read(t, rc) != "export A=1\n" {
		t.Fatal("EOF must not write")
	}
	_, out := setupWith(t, "YES\n", true)
	got := read(t, rc)
	if strings.Count(got, startMarker) != 1 || !strings.Contains(got, `if command -v cryopod >/dev/null 2>&1; then eval "$(cryopod alias)"; fi`) || !strings.HasPrefix(got, "export A=1\n") {
		t.Fatalf("bad file: %q", got)
	}
	if !strings.Contains(out, "Add it? [y/N] ") {
		t.Fatalf("no prompt: %q", out)
	}
	if fi, _ := os.Stat(rc); fi.Mode().Perm() != 0o600 {
		t.Fatal("mode lost")
	}
}

func TestSetupIdempotent(t *testing.T) {
	home := env(t, "/bin/zsh")
	rc := filepath.Join(home, ".zshrc")
	setupWith(t, "y\n", true)
	first := read(t, rc)
	_, out := setupWith(t, "y\n", true)
	if read(t, rc) != first || !strings.Contains(out, "already set up") {
		t.Fatalf("not idempotent: %q", out)
	}
}

func TestSetupNoTTYNeedsYes(t *testing.T) {
	home := env(t, "/bin/zsh")
	rc := filepath.Join(home, ".zshrc")
	setupWith(t, "y\n", false)
	if _, err := os.Stat(rc); err == nil {
		t.Fatal("wrote without tty and without --yes")
	}
	setupWith(t, "", false, "--yes")
	if !strings.Contains(read(t, rc), startMarker) {
		t.Fatal("--yes must write")
	}
}

func TestSetupFishAndUnknown(t *testing.T) {
	home := env(t, "/usr/bin/fish")
	setupWith(t, "", false, "--yes")
	got := read(t, filepath.Join(home, ".config/fish/config.fish"))
	if !strings.Contains(got, "type -q cryopod; and cryopod alias --fish | source") {
		t.Fatalf("fish: %q", got)
	}
	home = env(t, "/bin/nu")
	code, out := setupWith(t, "", false, "--yes")
	if code != 0 || !strings.Contains(out, "alias claude='cryopod run claude'") {
		t.Fatalf("unknown: %d %q", code, out)
	}
	if ents, _ := os.ReadDir(home); len(ents) != 0 {
		t.Fatal("unknown shell wrote files")
	}
}

func TestSetupThroughSymlink(t *testing.T) {
	home := env(t, "/bin/zsh")
	real := filepath.Join(home, "dots", "zshrc")
	os.MkdirAll(filepath.Dir(real), 0o755)
	os.WriteFile(real, []byte("x\n"), 0o640)
	link := filepath.Join(home, ".zshrc")
	os.Symlink(real, link)
	setupWith(t, "y\n", true)
	if fi, _ := os.Lstat(link); fi.Mode()&os.ModeSymlink == 0 {
		t.Fatal("symlink replaced")
	}
	if !strings.Contains(read(t, real), startMarker) {
		t.Fatal("target not written")
	}
	if fi, _ := os.Stat(real); fi.Mode().Perm() != 0o640 {
		t.Fatal("mode lost")
	}
}

func TestUninstallRemovesOnlyBlock(t *testing.T) {
	home := env(t, "/bin/zsh")
	rc := filepath.Join(home, ".zshrc")
	orig := "# before\r\nexport A=1\n\n  weird   \nlast line no newline"
	os.WriteFile(rc, []byte(orig), 0o644)
	setupWith(t, "y\n", true)
	var out bytes.Buffer
	if uninstallRun(&out) != 0 {
		t.Fatal(out.String())
	}
	got := read(t, rc)
	if strings.Contains(got, "cryopod") || !strings.HasPrefix(got, orig) {
		t.Fatalf("got %q", got)
	}
	// tail after block survives
	os.WriteFile(rc, []byte("a\n"+blockText("zsh")+"b\n"), 0o644)
	uninstallRun(&out)
	if read(t, rc) != "a\nb\n" {
		t.Fatalf("got %q", read(t, rc))
	}
	out.Reset()
	if uninstallRun(&out) != 0 || !strings.Contains(out.String(), "no cryopod block") {
		t.Fatal(out.String())
	}
}

func TestAliasOnlyInstalledAgents(t *testing.T) {
	bin := t.TempDir()
	os.WriteFile(filepath.Join(bin, "codex"), []byte("#!/bin/sh\n"), 0o755)
	t.Setenv("PATH", bin)
	var out bytes.Buffer
	aliasRun(nil, &out)
	if out.String() != "alias codex='cryopod run codex'\n" {
		t.Fatalf("%q", out.String())
	}
	out.Reset()
	aliasRun([]string{"--fish"}, &out)
	if out.String() != "alias codex 'cryopod run codex'\n" {
		t.Fatalf("%q", out.String())
	}
}

func TestUninstallRemovesOldUnguardedBlock(t *testing.T) {
	home := env(t, "/bin/zsh")
	rc := filepath.Join(home, ".zshrc")
	os.WriteFile(rc, []byte("a\n"+startMarker+"\neval \"$(cryopod alias)\"\n"+endMarker+"\nb\n"), 0o644)
	var out bytes.Buffer
	if uninstallRun(&out) != 0 || read(t, rc) != "a\nb\n" {
		t.Fatalf("got %q", read(t, rc))
	}
}

// The v2.0 block body used &&; uninstall still removes it.
func TestUninstallRemovesOldAndBlock(t *testing.T) {
	home := env(t, "/bin/zsh")
	rc := filepath.Join(home, ".zshrc")
	os.WriteFile(rc, []byte("a\n"+startMarker+"\ncommand -v cryopod >/dev/null 2>&1 && eval \"$(cryopod alias)\"\n"+endMarker+"\nb\n"), 0o644)
	var out bytes.Buffer
	if uninstallRun(&out) != 0 || read(t, rc) != "a\nb\n" {
		t.Fatalf("got %q", read(t, rc))
	}
}

// With cryopod not on PATH the block must leave $? at 0, so a prompt shows no error.
func TestBlockKeepsStatusZeroWithoutCryopod(t *testing.T) {
	out, err := exec.Command("/bin/sh", "-c", "PATH=/nonexistent; "+blockText("zsh")+"echo \"status=$?\"").CombinedOutput()
	if err != nil || strings.TrimSpace(string(out)) != "status=0" {
		t.Fatalf("%v %q", err, out)
	}
}
