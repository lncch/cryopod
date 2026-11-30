package agents

import (
	"database/sql"
	"path/filepath"
	"regexp"
	"strconv"
	"time"

	"github.com/lncch/cryopod/internal/help"
	_ "modernc.org/sqlite" // pure Go driver: the build needs no C compiler
)

type codex struct{ base }

func newCodex(bin, stateDir string) *codex {
	b := newBase("codex", bin, stateDir)
	b.drop = set("--last", "--all")
	b.ok = set("resume")
	b.homeEnv, b.homeDef = "CODEX_HOME", ".codex"
	return &codex{b}
}

func (c *codex) RecordedID(args []string) string {
	pos := help.Positionals(args, c.loadHelp().Flags)
	if len(pos) > 1 && pos[0] == "resume" {
		return pos[1]
	}
	return ""
}

type thread map[string]any

func (t thread) str(k string) string { s, _ := t[k].(string); return s }
func (t thread) num(k string) int64 {
	switch v := t[k].(type) {
	case int64:
		return v
	case float64:
		return int64(v)
	}
	return 0
}

// ms reads <col>_ms, or <col> in seconds when the ms column is missing or empty.
func (t thread) ms(col string) int64 {
	if v := t.num(col + "_ms"); v != 0 {
		return v
	}
	return t.num(col) * 1000
}

var digitsRe = regexp.MustCompile(`\d+`)

func (c *codex) Find(p PodView) (*Info, error) {
	home := c.home(p)
	dbs, _ := filepath.Glob(filepath.Join(home, "state_*.sqlite"))
	if len(dbs) == 0 {
		return nil, nil
	}
	ver := func(path string) int {
		n, _ := strconv.Atoi(digitsRe.FindString(filepath.Base(path)))
		return n
	}
	db := dbs[0]
	for _, d := range dbs[1:] {
		if ver(d) > ver(db) {
			db = d
		}
	}
	con, err := sql.Open("sqlite", "file:"+db+"?mode=ro&_pragma=busy_timeout(5000)")
	if err != nil {
		return nil, err
	}
	defer con.Close()
	rs, err := con.Query("SELECT * FROM threads WHERE archived = 0 AND (cwd = ? OR id = ?)", p.Cwd, p.Recorded)
	if err != nil {
		return nil, err
	}
	defer rs.Close()
	cols, _ := rs.Columns()
	var rows []thread
	for rs.Next() {
		vals := make([]any, len(cols))
		ptrs := make([]any, len(cols))
		for i := range vals {
			ptrs[i] = &vals[i]
		}
		if err := rs.Scan(ptrs...); err != nil {
			return nil, err
		}
		t := thread{}
		for i, c := range cols {
			if b, ok := vals[i].([]byte); ok {
				vals[i] = string(b)
			}
			t[c] = vals[i]
		}
		rows = append(rows, t)
	}
	if err := rs.Err(); err != nil {
		return nil, err
	}
	start := p.Started.UnixMilli() - slack.Milliseconds()
	var fresh []thread
	var rec *thread
	for i, r := range rows {
		if r.str("cwd") == p.Cwd && r.ms("created_at") >= start && r.str("source") != "exec" {
			fresh = append(fresh, r)
		}
		if p.Recorded != "" && rec == nil && r.str("id") == p.Recorded {
			rec = &rows[i]
		}
	}
	r, err := pick(fresh, rec, p.Recorded, func(t thread) string { return t.str("id") }, "codex")
	if err != nil || r == nil {
		return nil, err
	}
	title := r.str("title")
	if title == "" {
		title = r.str("first_user_message")
	}
	if len([]rune(title)) > 60 {
		title = string([]rune(title)[:60])
	}
	return &Info{SID: r.str("id"), Title: title, Active: time.UnixMilli(r.ms("updated_at"))}, nil
}

func (c *codex) ResumeArgv(name string, args []string, info Info) []string {
	flags := c.loadHelp().Flags
	rflags := c.loadHelp("resume").Flags
	drop := map[string]bool{}
	for k := range c.drop {
		drop[k] = true
	}
	if len(rflags) > 0 {
		for f := range flags {
			if _, ok := rflags[f]; !ok {
				drop[f] = true // resume does not take this flag
			}
		}
	}
	return append([]string{name, "resume", info.SID}, help.Clean(args, flags, drop, false)...)
}
