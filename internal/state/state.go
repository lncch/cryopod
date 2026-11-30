// Package state keeps one JSON file per pod and a control socket per pod.
package state

import (
	"encoding/json"
	"errors"
	"os"
	"path/filepath"
	"strconv"
	"syscall"
	"time"
)

type Pod struct {
	ID       int       `json:"id"`
	Agent    string    `json:"agent"`
	Bin      string    `json:"bin"`
	Name     string    `json:"name"`
	Cwd      string    `json:"cwd"`
	Home     string    `json:"home"`
	TTY      string    `json:"tty"`
	Args     []string  `json:"args"`
	Child    int       `json:"child"`
	Started  time.Time `json:"started"`
	State    string    `json:"state"`
	SID      string    `json:"sid"`
	Title    string    `json:"title"`
	MB       int       `json:"mb"`
	FrozenAt time.Time `json:"frozen_at"`
	Resume   []string  `json:"resume"`
	WhyAwake string    `json:"why_awake"`
	Socket   string    `json:"socket"`
}

func StateDir() string {
	if d := os.Getenv("CRYOPOD_STATE"); d != "" {
		return d
	}
	if d := os.Getenv("XDG_STATE_HOME"); d != "" {
		return filepath.Join(d, "cryopod")
	}
	h, _ := os.UserHomeDir()
	return filepath.Join(h, ".local", "state", "cryopod")
}

func PodsDir() string { return filepath.Join(StateDir(), "pods") }

func podFile(id int) string { return filepath.Join(PodsDir(), strconv.Itoa(id)+".json") }

// socketPath: macOS sun_path holds 104 bytes, so long state paths use a short dir in $TMPDIR.
func socketPath(id int) string {
	p := filepath.Join(PodsDir(), strconv.Itoa(id)+".sock")
	if len(p) <= 100 {
		return p
	}
	return filepath.Join(os.TempDir(), "cryopod-"+strconv.Itoa(os.Getuid()), strconv.Itoa(id)+".sock")
}

func Save(p Pod) error {
	if p.Socket == "" {
		p.Socket = socketPath(p.ID)
	}
	if err := os.MkdirAll(PodsDir(), 0o700); err != nil {
		return err
	}
	b, err := json.Marshal(p)
	if err != nil {
		return err
	}
	tmp := podFile(p.ID) + ".tmp"
	if err := os.WriteFile(tmp, b, 0o600); err != nil {
		return err
	}
	return os.Rename(tmp, podFile(p.ID))
}

func Load(id int) (Pod, error) {
	var p Pod
	b, err := os.ReadFile(podFile(id))
	if err != nil {
		return p, err
	}
	err = json.Unmarshal(b, &p)
	return p, err
}

func Remove(id int) {
	p, err := Load(id)
	sock := socketPath(id)
	if err == nil && p.Socket != "" {
		sock = p.Socket
	}
	os.Remove(sock)
	os.Remove(podFile(id))
}

func alive(pid int) bool {
	err := syscall.Kill(pid, 0)
	return err == nil || errors.Is(err, syscall.EPERM)
}

// List returns live pods and deletes the files of dead ones.
func List() ([]Pod, error) {
	fs, err := filepath.Glob(filepath.Join(PodsDir(), "*.json"))
	if err != nil {
		return nil, err
	}
	var out []Pod
	for _, f := range fs {
		id, err := strconv.Atoi(filepath.Base(f[:len(f)-len(".json")]))
		if err != nil {
			continue
		}
		p, err := Load(id)
		if err != nil {
			continue
		}
		if !alive(id) {
			Remove(id)
			continue
		}
		out = append(out, p)
	}
	return out, nil
}
