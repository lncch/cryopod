package pod

import (
	"os"
	"os/exec"
	"sync/atomic"
	"time"

	"github.com/creack/pty"
)

// proc is one run of the agent on its own PTY.
type proc struct {
	cmd     *exec.Cmd
	pty     *os.File
	gen     int
	in      chan []byte   // keys for the agent; a goroutine writes them so a stalled agent cannot block the loop
	exited  chan struct{} // closed after Wait
	outDone chan struct{} // closed when the PTY read ends
}

// startProc runs argv (argv[0] is the name the agent sees) from bin in dir, sized like stdin.
func startProc(bin string, argv []string, dir string, gen int, scr *screen, lastOut *atomic.Int64) (*proc, error) {
	cmd := exec.Command(bin)
	cmd.Args, cmd.Dir = argv, dir
	var f *os.File
	var err error
	if ws, e := pty.GetsizeFull(os.Stdin); e == nil {
		f, err = pty.StartWithSize(cmd, ws)
	} else {
		f, err = pty.Start(cmd)
	}
	if err != nil {
		return nil, err
	}
	p := &proc{cmd: cmd, pty: f, gen: gen, in: make(chan []byte, 256),
		exited: make(chan struct{}), outDone: make(chan struct{})}
	scr.setGen(gen)
	go func() {
		buf := make([]byte, 32<<10)
		for {
			n, err := f.Read(buf)
			if n > 0 {
				scr.agent(gen, buf[:n])
				lastOut.Store(time.Now().UnixNano())
			}
			if err != nil {
				close(p.outDone)
				return
			}
		}
	}()
	go func() { cmd.Wait(); close(p.exited) }()
	go func() {
		for b := range p.in {
			f.Write(b)
		}
	}()
	return p, nil
}

func (p *proc) resize() { pty.InheritSize(os.Stdin, p.pty) }

// end runs after the agent exited: let its last output drain, then cut it off.
func (p *proc) end(scr *screen) {
	select {
	case <-p.outDone:
	case <-time.After(2 * time.Second): // a leftover grandchild still holds the PTY open
	}
	scr.setGen(-1)
	close(p.in)
	p.pty.Close()
}
