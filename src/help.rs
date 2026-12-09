//! Reads an agent's `--help` text to learn which flags take values.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::io::{self, Read};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

#[cfg(unix)]
use nix::sys::signal::{killpg, Signal};
#[cfg(unix)]
use nix::unistd::Pid;

#[cfg(unix)]
use crate::sys;

/// How a flag takes its value, read from the help text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Bool,
    Value,
    Optional,
    Many,
}

impl Kind {
    /// The word the cache file uses (the same as Go v0.2.1).
    fn name(self) -> &'static str {
        match self {
            Kind::Bool => "bool",
            Kind::Value => "value",
            Kind::Optional => "optional",
            Kind::Many => "many",
        }
    }

    fn from_name(s: &str) -> Option<Kind> {
        [Kind::Bool, Kind::Value, Kind::Optional, Kind::Many]
            .into_iter()
            .find(|k| k.name() == s)
    }
}

/// What `--help` told us: the kind of each flag and the subcommand names.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Help {
    pub(crate) flags: HashMap<String, Kind>,
    pub(crate) cmds: HashSet<String>,
}

/// What [`clean`] does with words that are not flags.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Positionals {
    Keep,
    Drop,
}

/// Go's `\s` (and the set its `TrimLeft` calls used): ASCII white space.
const SPACE: [char; 6] = [' ', '\t', '\r', '\n', '\x0b', '\x0c'];

/// Reads `--help` text: the kind of each flag and the subcommand names.
pub(crate) fn parse(text: &str, prog: &str) -> Help {
    let mut h = Help::default();
    let mut in_cmds = false;
    // switches from the last flag line, which a wrapped line's type tag may make value flags
    let mut wrapped: Vec<String> = Vec::new();
    for line in text.split('\n') {
        let s = line.trim();
        if s.is_empty() {
            continue;
        }
        if is_commands_heading(s) {
            in_cmds = true;
            continue;
        }
        if is_heading(s) {
            in_cmds = false;
        }
        let indent = line.len() - line.trim_start_matches(SPACE).len();
        if indent > 6 {
            // a wrapped description line, not a flag or a command; yargs may end it with the
            // type tag of the switch above
            if let Some(kind) = tag_kind(s) {
                for name in wrapped.drain(..) {
                    h.flags.insert(name, kind);
                }
            }
            continue;
        }
        wrapped.clear();
        if s.starts_with('-') {
            wrapped = add_flags(s, &mut h.flags);
        } else if in_cmds && indent > 0 {
            add_cmds(s, prog, &mut h.cmds);
        }
    }
    h
}

/// `(?i)^(Commands|Subcommands)\s*:`
fn is_commands_heading(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    let rest = lower
        .strip_prefix("commands")
        .or_else(|| lower.strip_prefix("subcommands"));
    rest.is_some_and(|r| {
        r.trim_start_matches([' ', '\t', '\r', '\n', '\x0c'])
            .starts_with(':')
    })
}

/// `^[A-Z][A-Za-z ]*:`
fn is_heading(s: &str) -> bool {
    let b = s.as_bytes();
    b.first().is_some_and(u8::is_ascii_uppercase)
        && b[1..]
            .iter()
            .find(|c| !(c.is_ascii_alphabetic() || **c == b' '))
            == Some(&b':')
}

/// The kind a yargs type tag (`[string]`, `[array]`, ...) gives; `None` without one.
fn tag_kind(s: &str) -> Option<Kind> {
    if s.contains("[array]") {
        Some(Kind::Many)
    } else if ["[string", "[number", "[choices"]
        .iter()
        .any(|t| s.contains(t))
        && !s.contains("[boolean]")
    {
        Some(Kind::Value)
    } else {
        None
    }
}

/// Adds the flags on line `s`; returns the names it added as switches.
fn add_flags(s: &str, flags: &mut HashMap<String, Kind>) -> Vec<String> {
    // The head is the flag names and their placeholders; the tail starts at the first gap.
    let gap = s.as_bytes().windows(2).position(|w| {
        w.iter()
            .all(|&c| SPACE.contains(&char::from(c)) && c != 0x0b)
    });
    let (head, tail) = gap.map_or((s, ""), |i| s.split_at(i));
    let names = head.split_once('<').map_or(head, |(n, _)| n);
    let names = names.split_once('[').map_or(names, |(n, _)| n);
    // clap writes an optional value as `[<NAME>]`
    let kind = if head.contains("[<") {
        Kind::Optional
    } else if head.contains('<') {
        if head.contains("...") {
            Kind::Many
        } else {
            Kind::Value
        }
    } else if head.contains('[') {
        Kind::Optional
    } else {
        tag_kind(tail).unwrap_or(Kind::Bool)
    };
    let mut switches = Vec::new();
    for name in flag_names(names) {
        if !flags.contains_key(name) {
            flags.insert(name.to_owned(), kind);
            if kind == Kind::Bool && !tail.contains("[boolean]") {
                switches.push(name.to_owned());
            }
        }
    }
    switches
}

/// Every match of `(?:^|[^\w-])(--?[A-Za-z0-9][\w-]*)`, without the regex crate. A flag is a
/// dash run at the start or after a character that is not a word character or a dash.
fn flag_names(names: &str) -> Vec<&str> {
    let b = names.as_bytes();
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let starts = b[i] == b'-' && (i == 0 || !(word(b[i - 1]) || b[i - 1] == b'-'));
        let first =
            if b.get(i + 1) == Some(&b'-') && b.get(i + 2).is_some_and(u8::is_ascii_alphanumeric) {
                Some(i + 2)
            } else {
                b.get(i + 1)
                    .filter(|c| c.is_ascii_alphanumeric())
                    .map(|_| i + 1)
            };
        if let Some(k) = first.filter(|_| starts) {
            let mut end = k + 1;
            while end < b.len() && (word(b[end]) || b[end] == b'-') {
                end += 1;
            }
            out.push(&names[i..end]);
            i = end;
        } else {
            i += 1;
        }
    }
    out
}

fn add_cmds(s: &str, prog: &str, cmds: &mut HashSet<String>) {
    let mut words = s.split_whitespace();
    let mut first = words.next();
    if !prog.is_empty() && first == Some(prog) {
        first = words.next();
    }
    let Some(word) = first.filter(|w| is_cmd_name(w)) else {
        return;
    };
    cmds.extend(word.split('|').map(str::to_owned));
    if let Some(list) = aliases(s) {
        cmds.extend(list.split(',').map(|a| a.trim().to_owned()));
    }
}

/// `^[a-z][\w|-]*$`
fn is_cmd_name(w: &str) -> bool {
    let b = w.as_bytes();
    b.first().is_some_and(u8::is_ascii_lowercase)
        && b[1..]
            .iter()
            .all(|&c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'|' | b'-'))
}

/// The capture of `\[aliases?: ([^\]]+)\]`. That is "aliase" plus an optional "s", so
/// `[alias: x]` is not an alias list. Kept as Go has it.
fn aliases(s: &str) -> Option<&str> {
    let mut from = 0;
    while let Some(i) = s[from..].find("[aliase") {
        let at = from + i + "[aliase".len();
        let rest = s[at..].strip_prefix('s').unwrap_or(&s[at..]);
        if let Some(list) = rest.strip_prefix(": ").and_then(|r| r.split_once(']')) {
            if !list.0.is_empty() {
                return Some(list.0);
            }
        }
        from += i + 1;
    }
    None
}

fn flag_name(a: &str) -> &str {
    a.split_once('=').map_or(a, |(n, _)| n)
}

fn is_flag(a: &str) -> bool {
    a.starts_with('-') && a.len() > 1
}

/// The words that are not flags or flag values.
pub(crate) fn positionals(args: &[String], flags: &HashMap<String, Kind>) -> Vec<String> {
    let mut out = Vec::new();
    let mut it = args.iter().peekable();
    while let Some(a) = it.next() {
        if a == "--" {
            out.extend(it.cloned());
            break;
        }
        if !is_flag(a) {
            out.push(a.clone());
        } else if !a.contains('=') {
            match word(a, flags).0 {
                Some(Kind::Value) => {
                    it.next_if(|v| is_value(v));
                }
                Some(Kind::Many) => while it.next_if(|v| !v.starts_with('-')).is_some() {},
                _ => {}
            }
        }
    }
    out
}

/// The kind of flag word `a` and the flag names it holds: a known flag, or a cluster of short
/// flags (`-yc`, `-mopus`, `-ym`). A cluster takes a separate value like its last letter when
/// nothing is attached after that letter (`-ym k2`); with an attached value it takes none.
fn word(a: &str, flags: &HashMap<String, Kind>) -> (Option<Kind>, Vec<String>) {
    let name = flag_name(a);
    if flags.contains_key(name) || name.starts_with("--") || name.len() <= 2 {
        return (flags.get(name).copied(), vec![name.to_owned()]);
    }
    let names = cluster(name, flags);
    let attached = name.chars().count() - 1 > names.len();
    let kind = names
        .last()
        .filter(|_| !attached)
        .and_then(|n| flags.get(n))
        .copied();
    (kind, names)
}

/// After a flag that takes a value, the next word is that value unless it is a flag by its
/// shape (`-x`, `-xyz`, `--long`, `--long=v`) or exactly `--` (the end of the options). A
/// prompt like "-- fix bug" or "- hello", a number like `-5` or a path is a value. The shape
/// decides, not the agent's flag table, which may lack switches (Hermes' table lists only
/// value flags; yargs' `--no-*` negations are never listed).
fn is_value(v: &str) -> bool {
    let word = |s: &str, extra: &[u8]| {
        let mut b = s.bytes();
        b.next().is_some_and(|c| c.is_ascii_alphabetic())
            && b.all(|c| c.is_ascii_alphanumeric() || extra.contains(&c))
    };
    let flag = if let Some(long) = v.strip_prefix("--") {
        word(long.split_once('=').map_or(long, |(n, _)| n), b"_-")
    } else {
        v.strip_prefix('-').is_some_and(|short| word(short, b""))
    };
    v != "--" && !flag
}

/// The flags to start the agent with again: drops the flags in `drop` and the first prompt.
/// A prompt must never be kept, or thawing would send it twice, so a flag whose value is
/// optional never takes the next word with it.
pub(crate) fn clean(
    args: &[String],
    flags: &HashMap<String, Kind>,
    drop: &HashSet<&str>,
    mode: Positionals,
) -> Vec<String> {
    let mut out = Vec::new();
    let mut it = args.iter().peekable();
    while let Some(a) = it.next() {
        if a == "--" {
            break;
        }
        if !is_flag(a) {
            if mode == Positionals::Keep {
                out.push(a.clone());
            }
            continue;
        }
        // A cluster (`-rlatest`, `-yc`, `-vq`) holding a dropped letter goes as a whole.
        let (kind, names) = word(a, flags);
        let dropped = names.iter().any(|n| drop.contains(n.as_str()));
        let mut take = vec![a.clone()];
        if !a.contains('=') {
            match kind {
                Some(Kind::Value) => take.extend(it.next_if(|v| is_value(v)).cloned()),
                // a kept flag whose value is optional never takes the next word: it may be a prompt
                Some(Kind::Optional) if dropped => {
                    it.next_if(|v| is_value(v));
                }
                Some(Kind::Many) => {
                    while let Some(v) = it.next_if(|v| !v.starts_with('-')) {
                        take.push(v.clone());
                    }
                }
                _ => {}
            }
        }
        if !dropped {
            out.extend(take);
        }
    }
    out
}

/// The short flags in a cluster like `-yc` (`-y`, `-c`) or `-mopus` (`-m` and its attached
/// value): each letter is a flag until one that takes a value.
pub(crate) fn cluster(name: &str, flags: &HashMap<String, Kind>) -> Vec<String> {
    let mut out = Vec::new();
    for c in name.chars().skip(1) {
        let short = format!("-{c}");
        let takes_value = flags.get(&short).is_some_and(|k| *k != Kind::Bool);
        out.push(short);
        if takes_value {
            break;
        }
    }
    out
}

const HELP_TIMEOUT: Duration = Duration::from_secs(30);

/// Runs `bin [sub...] --help` and parses it. The result is cached per binary version, in the
/// same file and format as Go v0.2.1, so a cache it wrote is reused.
pub(crate) fn load(state_dir: &Path, bin: &Path, sub: &[&str]) -> Help {
    let path = state_dir
        .join("help")
        .join(format!("{}.json", cache_key(&key_text(bin, sub))));
    if let Some(h) = fs::read_to_string(&path).ok().and_then(|t| from_json(&t)) {
        return h;
    }
    let Some(text) = run_help(bin, sub, HELP_TIMEOUT) else {
        return Help::default(); // not cached
    };
    let prog = bin.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let h = parse(&String::from_utf8_lossy(&text), prog);
    // The cache is best effort.
    let _ = fs::create_dir_all(state_dir.join("help")).and_then(|()| fs::write(&path, to_json(&h)));
    h
}

/// What identifies this build of the binary: its real path, mtime in ns, size and subcommand.
fn key_text(bin: &Path, sub: &[&str]) -> String {
    let sub = sub.join(" ");
    match fs::metadata(bin) {
        Ok(m) => {
            let real = fs::canonicalize(bin).unwrap_or_else(|_| bin.to_path_buf());
            let ns = mtime_ns(&m);
            format!("{}|{ns}|{}|{sub}", real.display(), m.len())
        }
        Err(_) => format!("{}{sub}", bin.display()),
    }
}

/// Modification time in ns since the epoch (Go's `ModTime().UnixNano()`).
#[cfg(unix)]
fn mtime_ns(m: &fs::Metadata) -> i128 {
    i128::from(m.mtime()) * 1_000_000_000 + i128::from(m.mtime_nsec())
}

/// Windows: the same clock, read from the file system's last-write time.
#[cfg(windows)]
fn mtime_ns(m: &fs::Metadata) -> i128 {
    m.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| i128::try_from(d.as_nanos()).unwrap_or(0))
}

/// The first 16 hex digits of the SHA-1 of `key`.
fn cache_key(key: &str) -> String {
    let mut hex = sha1_smol::Sha1::from(key).digest().to_string();
    hex.truncate(16);
    hex
}

/// The combined stdout and stderr of `bin [sub...] --help`; `None` if it did not start, did
/// not end within `timeout` (30 s in use) or kept its output open. A non-zero exit still prints help, so it counts.
#[cfg(unix)]
fn run_help(bin: &Path, sub: &[&str], timeout: Duration) -> Option<Vec<u8>> {
    let (mut reader, writer) = io::pipe().ok()?;
    let mut cmd = Command::new(bin);
    cmd.args(sub)
        .arg("--help")
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(writer.try_clone().ok()?)
        .stderr(writer);
    // A new session without our terminal; it leads its own group, so a timeout can kill
    // grandchildren holding the pipe.
    let mut child = sys::new_session(&mut cmd).spawn().ok()?;
    let group = Pid::from_raw(i32::try_from(child.id()).ok()?);
    drop(cmd); // closes our copies of the write end, so the reader sees the end
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = reader.read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = killpg(group, Signal::SIGKILL);
                let _ = child.wait();
                return None;
            }
        }
    }
    let out = rx.recv_timeout(Duration::from_secs(1)).ok();
    if out.is_none() {
        // a grandchild still holds the pipe: end it, so the reader thread ends too
        let _ = killpg(group, Signal::SIGKILL);
    }
    out
}

/// Windows: the same run with no process group to end. A timeout ends the process itself; a
/// grandchild that keeps the pipe open is left to end with the pod.
#[cfg(windows)]
fn run_help(bin: &Path, sub: &[&str], timeout: Duration) -> Option<Vec<u8>> {
    let (mut reader, writer) = io::pipe().ok()?;
    let mut cmd = Command::new(bin);
    cmd.args(sub)
        .arg("--help")
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(writer.try_clone().ok()?)
        .stderr(writer);
    let mut child = cmd.spawn().ok()?;
    drop(cmd); // closes our copies of the write end, so the reader sees the end
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = reader.read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    rx.recv_timeout(Duration::from_secs(1)).ok()
}

// The cache file is `{"flags":{"-r":"optional",...},"cmds":["a","b"]}` with sorted keys, as Go's
// encoding/json wrote it. No JSON crate: the shape is this small.

fn to_json(h: &Help) -> String {
    let mut flags: Vec<_> = h.flags.iter().collect();
    flags.sort_by_key(|(k, _)| *k);
    let mut cmds: Vec<_> = h.cmds.iter().collect();
    cmds.sort();
    let mut s = String::from("{\"flags\":{");
    for (i, (name, kind)) in flags.into_iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        push_json_str(&mut s, name);
        s.push(':');
        push_json_str(&mut s, kind.name());
    }
    s.push_str("},\"cmds\":[");
    for (i, cmd) in cmds.into_iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        push_json_str(&mut s, cmd);
    }
    s.push_str("]}");
    s
}

fn push_json_str(s: &mut String, text: &str) {
    s.push('"');
    for c in text.chars() {
        match c {
            '"' => s.push_str("\\\""),
            '\\' => s.push_str("\\\\"),
            '\n' => s.push_str("\\n"),
            '\r' => s.push_str("\\r"),
            '\t' => s.push_str("\\t"),
            c if c < ' ' => {
                let _ = write!(s, "\\u{:04x}", u32::from(c));
            }
            c => s.push(c),
        }
    }
    s.push('"');
}

/// A JSON value of the kinds the cache holds.
enum Json {
    Null,
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

/// `None` for anything that is not a valid cache: the caller then runs the binary again.
fn from_json(text: &str) -> Option<Help> {
    let mut p = Parser {
        b: text.as_bytes(),
        i: 0,
    };
    let top = p.value()?;
    p.skip_space();
    let (Json::Obj(fields), true) = (top, p.i == p.b.len()) else {
        return None;
    };
    let field = |name: &str| fields.iter().find(|(k, _)| k == name).map(|(_, v)| v);
    let Some(Json::Obj(flags)) = field("flags") else {
        return None;
    };
    let mut h = Help::default();
    for (name, kind) in flags {
        let Json::Str(kind) = kind else { return None };
        h.flags.insert(name.clone(), Kind::from_name(kind)?);
    }
    match field("cmds") {
        None | Some(Json::Null) => {}
        Some(Json::Arr(cmds)) => {
            for c in cmds {
                let Json::Str(c) = c else { return None };
                h.cmds.insert(c.clone());
            }
        }
        Some(_) => return None,
    }
    Some(h)
}

struct Parser<'a> {
    b: &'a [u8],
    i: usize,
}

impl Parser<'_> {
    fn skip_space(&mut self) {
        while self.b.get(self.i).is_some_and(u8::is_ascii_whitespace) {
            self.i += 1;
        }
    }

    /// The next byte after white space, left in place.
    fn peek(&mut self) -> Option<u8> {
        self.skip_space();
        self.b.get(self.i).copied()
    }

    fn eat(&mut self, c: u8) -> Option<()> {
        (self.peek()? == c).then(|| self.i += 1)
    }

    fn value(&mut self) -> Option<Json> {
        match self.peek()? {
            b'{' => {
                self.i += 1;
                let mut fields = Vec::new();
                if self.peek()? == b'}' {
                    self.i += 1;
                    return Some(Json::Obj(fields));
                }
                loop {
                    let key = self.string()?;
                    self.eat(b':')?;
                    fields.push((key, self.value()?));
                    match self.peek()? {
                        b',' => self.i += 1,
                        b'}' => break,
                        _ => return None,
                    }
                }
                self.i += 1;
                Some(Json::Obj(fields))
            }
            b'[' => {
                self.i += 1;
                let mut items = Vec::new();
                if self.peek()? == b']' {
                    self.i += 1;
                    return Some(Json::Arr(items));
                }
                loop {
                    items.push(self.value()?);
                    match self.peek()? {
                        b',' => self.i += 1,
                        b']' => break,
                        _ => return None,
                    }
                }
                self.i += 1;
                Some(Json::Arr(items))
            }
            b'"' => self.string().map(Json::Str),
            b'n' if self.b[self.i..].starts_with(b"null") => {
                self.i += 4;
                Some(Json::Null)
            }
            _ => None,
        }
    }

    fn string(&mut self) -> Option<String> {
        self.eat(b'"')?;
        let mut out = Vec::new();
        loop {
            let c = *self.b.get(self.i)?;
            self.i += 1;
            match c {
                b'"' => break,
                b'\\' => {
                    let e = *self.b.get(self.i)?;
                    self.i += 1;
                    match e {
                        b'"' | b'\\' | b'/' => out.push(e),
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'b' => out.push(8),
                        b'f' => out.push(12),
                        b'u' => {
                            let hex = std::str::from_utf8(self.b.get(self.i..self.i + 4)?).ok()?;
                            self.i += 4;
                            // A surrogate pair is not supported: the cache is then ignored.
                            let ch = char::from_u32(u32::from_str_radix(hex, 16).ok()?)?;
                            out.extend(ch.encode_utf8(&mut [0; 4]).as_bytes());
                        }
                        _ => return None,
                    }
                }
                _ => out.push(c),
            }
        }
        String::from_utf8(out).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::testutil::{write_exe, TempDir};
    use std::collections::{HashMap, HashSet};
    #[cfg(unix)]
    use std::fs;

    const CLAUDE_HELP: &str = "Usage: claude [options] [command] [prompt]

Options:
  -c, --continue                        Continue the most recent conversation
  -p, --print                           Print response and exit
  -r, --resume [value]                  Resume a conversation by session ID or
                                        --resume <id> to pick the session)
  --model <model>                       Model for the current session
  --allowedTools, --allowed-tools <tools...>  Tools to allow

Commands:
  mcp                                   Configure and manage MCP servers
  plugin|plugins                        Manage plugins
  install [options] [target]            Install the native build. Use
                                        `claude install` to (requires a flag)
";

    const CODEX_HELP: &str = "Usage: codex [OPTIONS] [PROMPT]

Commands:
  exec        Run Codex non-interactively [aliases: e]
  resume      Resume a previous interactive session

Options:
  -c, --config <key=value>
          Override a configuration value
  -m, --model <MODEL>
          Model the agent should use
";

    const YARGS_HELP: &str = "opencode [project]

Commands:
  opencode run [message..]     run opencode with a message
  opencode [project]           start opencode tui                    [default]

Options:
  -m, --model         model to use                                    [string]
  -c, --continue      continue the last session                      [boolean]
  -s, --session       session id to continue                          [string]
      --cors          additional domains                [array] [default: []]
";

    const CLAUDE_DROP: [&str; 7] = [
        "-r",
        "--resume",
        "-c",
        "--continue",
        "--session-id",
        "--fork-session",
        "--from-pr",
    ];
    const OPENCODE_DROP: [&str; 6] = ["-c", "--continue", "-s", "--session", "--fork", "--prompt"];

    fn set(names: &[&str]) -> HashSet<String> {
        names.iter().map(|&n| n.to_owned()).collect()
    }

    fn strs(args: &[&str]) -> Vec<String> {
        args.iter().map(|&a| a.to_owned()).collect()
    }

    fn flags(text: &str, prog: &str) -> HashMap<String, Kind> {
        parse(text, prog).flags
    }

    #[test]
    fn commander_style() {
        let h = parse(CLAUDE_HELP, "claude");
        assert_eq!(h.flags["-r"], Kind::Optional);
        assert_eq!(h.flags["--model"], Kind::Value);
        assert_eq!(h.flags["--allowed-tools"], Kind::Many);
        assert_eq!(h.flags["-p"], Kind::Bool);
        assert_eq!(h.cmds, set(&["mcp", "plugin", "plugins", "install"]));
    }

    #[test]
    fn clap_style() {
        let h = parse(CODEX_HELP, "codex");
        assert_eq!(h.flags["-m"], Kind::Value);
        assert_eq!(h.flags["-c"], Kind::Value);
        assert_eq!(h.cmds, set(&["exec", "e", "resume"]));
    }

    /// clap writes an optional value as `[<NAME>]` (grok's `-r, --resume [<ID>]`): a bare `-r`
    /// must not take the next word with it.
    #[test]
    fn clap_optional_value() {
        let f = flags(
            "  -r, --resume [<SESSION_ID>]  Resume\n  -m <M>  Model\n",
            "grok",
        );
        assert_eq!(f["-r"], Kind::Optional);
        assert_eq!(f["--resume"], Kind::Optional);
        assert_eq!(f["-m"], Kind::Value);
    }

    /// yargs wraps a long description and puts the type tag on the continuation line.
    #[test]
    fn yargs_type_tag_on_a_wrapped_line() {
        let text = "Options:
  -i, --prompt-interactive    Execute the provided prompt and continue in
                              interactive mode                        [string]
  -d, --debug                 Run in debug mode
                              with more logs                         [boolean]
      --dirs                  Extra folders to include in the
                              workspace                                [array]
  -y, --yolo                  Approve everything                     [boolean]
";
        let f = flags(text, "qwen");
        assert_eq!(
            (f["-i"], f["--prompt-interactive"]),
            (Kind::Value, Kind::Value)
        );
        assert_eq!(
            (f["-d"], f["--dirs"], f["-y"]),
            (Kind::Bool, Kind::Many, Kind::Bool)
        );
    }

    /// A dropped value flag given no value (`--resume -m x`) must not take the next flag with
    /// it; an attached or bundled short flag holding a dropped letter goes as a whole.
    #[test]
    fn clean_drops_flags_without_eating_the_next_one() {
        let mut f = HashMap::new();
        for (n, k) in [
            ("-r", Kind::Value),
            ("--resume", Kind::Value),
            ("-m", Kind::Value),
            ("-y", Kind::Bool),
            ("-c", Kind::Bool),
        ] {
            f.insert(n.to_owned(), k);
        }
        let drop: HashSet<&str> = HashSet::from(["-r", "--resume", "-c"]);
        let got = |a: &[&str]| clean(&strs(a), &f, &drop, Positionals::Drop);
        assert_eq!(got(&["--resume", "-m", "x"]), ["-m", "x"]);
        assert_eq!(got(&["-r", "id", "-m", "x"]), ["-m", "x"]);
        assert_eq!(got(&["-rlatest", "-yc", "-mopus", "-y"]), ["-mopus", "-y"]);
    }

    #[test]
    fn yargs_style() {
        let h = parse(YARGS_HELP, "opencode");
        assert_eq!(h.flags["-m"], Kind::Value);
        assert_eq!(h.flags["-c"], Kind::Bool);
        assert_eq!(h.flags["--cors"], Kind::Many);
        assert_eq!(h.cmds, set(&["run"]));
    }

    fn clean_claude(args: &[&str]) -> Vec<String> {
        let drop = CLAUDE_DROP.into_iter().collect();
        clean(
            &strs(args),
            &flags(CLAUDE_HELP, "claude"),
            &drop,
            Positionals::Drop,
        )
    }

    #[test]
    fn prompt_never_kept() {
        assert_eq!(clean_claude(&["fix the bug"]), strs(&[]));
        assert_eq!(
            clean_claude(&["--model", "opus", "fix it"]),
            strs(&["--model", "opus"])
        );
        assert_eq!(
            clean_claude(&["--model", "opus", "--", "fix it"]),
            strs(&["--model", "opus"])
        );
    }

    #[test]
    fn resume_flags_dropped() {
        assert_eq!(
            clean_claude(&["-r", "abc", "--model", "x"]),
            strs(&["--model", "x"])
        );
        assert_eq!(clean_claude(&["--resume=abc", "-c"]), strs(&[]));
    }

    #[test]
    fn optional_value_does_not_swallow_prompt() {
        let mut f = flags(CLAUDE_HELP, "claude");
        f.insert("--debug".to_owned(), Kind::Optional);
        let drop = CLAUDE_DROP.into_iter().collect();
        assert_eq!(
            clean(&strs(&["--debug", "do it"]), &f, &drop, Positionals::Drop),
            strs(&["--debug"])
        );
    }

    #[test]
    fn unknown_flags_kept() {
        assert_eq!(
            clean_claude(&["--dangerously-skip-permissions"]),
            strs(&["--dangerously-skip-permissions"])
        );
    }

    #[test]
    fn keep_positionals() {
        let drop = OPENCODE_DROP.into_iter().collect();
        let out = clean(
            &strs(&["proj", "-s", "old", "-m", "a/b"]),
            &flags(YARGS_HELP, "opencode"),
            &drop,
            Positionals::Keep,
        );
        assert_eq!(out, strs(&["proj", "-m", "a/b"]));
    }

    #[test]
    fn positionals_skip_flag_values() {
        let f = flags(CLAUDE_HELP, "claude");
        assert_eq!(
            positionals(&strs(&["--model", "x", "hi", "--", "a", "b"]), &f),
            strs(&["hi", "a", "b"])
        );
        assert_eq!(
            positionals(&strs(&["--allowed-tools", "A", "B", "-p", "go"]), &f),
            strs(&["go"])
        );
    }

    #[test]
    #[cfg(unix)]
    fn load_caches() {
        let dir = TempDir::new();
        let count = dir.path().join("count");
        let bin = dir.path().join("fakeagent");
        let script = format!(
            "#!/bin/sh\necho x >> {}\ncat <<'EOF'\n{CODEX_HELP}EOF\n",
            count.display()
        );
        write_exe(&bin, &script);
        let state = dir.path().join("state");
        let a = load(&state, &bin, &[]);
        let b = load(&state, &bin, &[]);
        assert_eq!(a.cmds, set(&["exec", "e", "resume"]));
        assert_eq!(b, a);
        let runs = fs::read_to_string(&count).unwrap().matches('x').count();
        assert_eq!(runs, 1, "binary ran {runs} times, want 1");
    }

    /// `--help` runs in a new session, without the pod's terminal: a background process group
    /// on the user's terminal would be stopped (SIGTTIN/SIGTTOU) by any `/dev/tty` access and
    /// stall every pod start for the full timeout.
    #[test]
    #[cfg(unix)]
    fn help_runs_in_its_own_session() {
        let dir = TempDir::new();
        let bin = dir.path().join("sid");
        let script = "#!/bin/sh\nexec python3 -c 'import os; print(\"leader\", os.getsid(0) == os.getpid())'\n";
        write_exe(&bin, script);
        let out = run_help(&bin, &[], Duration::from_secs(10)).expect("help output");
        assert_eq!(String::from_utf8_lossy(&out).trim(), "leader True");
    }

    /// A `--help` that hangs while a grandchild holds its stdout: on timeout the whole process
    /// group dies (grandchild too), so the pipe closes and the reader thread ends.
    ///
    /// On a busy machine the 500 ms timeout can kill the script before it writes the
    /// grandchild's pid; such a run has nothing to check, so it is tried again (at most 3
    /// times). Every run that wrote a pid gets the full check.
    #[test]
    #[cfg(unix)]
    fn help_timeout_kills_the_grandchild_holding_stdout() {
        use nix::sys::signal::kill;
        use nix::unistd::Pid;
        let dir = TempDir::new();
        let pidfile = dir.path().join("grandchild");
        let bin = dir.path().join("hangs");
        let script = format!(
            "#!/bin/sh\nsleep 60 &\necho $! > {}\nsleep 60\n",
            pidfile.display()
        );
        write_exe(&bin, &script);
        let mut written = None;
        for _ in 0..3 {
            let start = Instant::now();
            assert_eq!(run_help(&bin, &[], Duration::from_millis(500)), None);
            assert!(
                start.elapsed() < Duration::from_secs(3),
                "run_help took {:?}",
                start.elapsed()
            );
            // `echo $! > f` creates f before it writes: an empty file is not written yet.
            if let Ok(text) = fs::read_to_string(&pidfile) {
                if !text.trim().is_empty() {
                    written = Some(text);
                    break;
                }
            }
        }
        let pid: i32 = written
            .expect("the script never wrote its pidfile in 3 tries")
            .trim()
            .parse()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while kill(Pid::from_raw(pid), None).is_ok() {
            if Instant::now() > deadline {
                let _ = kill(Pid::from_raw(pid), nix::sys::signal::Signal::SIGKILL);
                panic!("the grandchild {pid} outlived the timeout");
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    // The next tests cover what Go's tests did not: the cache file format Go v0.2.1 wrote.

    /// Key and file name computed by the Go code (`sha1(real|mtime_ns|size|sub)[:16]`).
    #[test]
    fn cache_key_matches_go() {
        assert_eq!(
            cache_key("/usr/bin/x|1700000000123456789|42|mcp list"),
            "dd03086eb9d8ea02"
        );
    }

    #[test]
    fn reads_a_cache_file_written_by_go() {
        let go = r#"{"flags":{"--model":"value","-r":"optional","--tools":"many","-p":"bool"},"cmds":["e","exec"]}"#;
        let h = from_json(go).unwrap();
        assert_eq!(h.flags["--model"], Kind::Value);
        assert_eq!(h.flags["-r"], Kind::Optional);
        assert_eq!(h.flags["--tools"], Kind::Many);
        assert_eq!(h.flags["-p"], Kind::Bool);
        assert_eq!(h.cmds, set(&["e", "exec"]));
        assert!(from_json(r#"{"flags":null,"cmds":[]}"#).is_none());
        assert!(from_json("not json").is_none());
        assert_eq!(
            from_json(r#"{"flags":{},"cmds":null}"#).unwrap().cmds,
            set(&[])
        );
    }

    #[test]
    fn json_round_trip_and_go_shape() {
        let h = parse(CODEX_HELP, "codex");
        let text = to_json(&h);
        assert_eq!(
            text,
            r#"{"flags":{"--config":"value","--model":"value","-c":"value","-m":"value"},"cmds":["e","exec","resume"]}"#
        );
        assert_eq!(from_json(&text).unwrap(), h);
        let odd = Help {
            flags: HashMap::new(),
            cmds: set(&["a\"b\\c\u{e9}"]),
        };
        assert_eq!(from_json(&to_json(&odd)).unwrap(), odd);
    }

    // Go quirks, kept on purpose.

    #[test]
    fn alias_marker_needs_aliase() {
        // `\[aliases?: ` is "aliase" plus an optional "s": "[alias: x]" is not an alias list.
        let h = parse(
            "Commands:\n  go  Run [alias: g]\n  ex  Run [aliases: a, b]\n",
            "p",
        );
        assert_eq!(h.cmds, set(&["go", "ex", "a", "b"]));
    }

    #[test]
    fn wrapped_description_lines_are_skipped() {
        let h = parse(
            "Options:\n        --fake <x>  too indented\n  --real  ok\n",
            "p",
        );
        assert!(!h.flags.contains_key("--fake"));
        assert_eq!(h.flags["--real"], Kind::Bool);
    }

    #[test]
    fn first_flag_kind_wins() {
        let h = parse("  --a <x>  one\n  --a  two\n", "p");
        assert_eq!(h.flags["--a"], Kind::Value);
    }
}
