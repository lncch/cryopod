//! The pure parsers behind `procs`: `ps` lines, `ps` elapsed time and `kern.procargs2`, plus
//! the per-OS readers that feed them.

#[cfg(any(unix, test))]
use std::ffi::OsStr;
use std::io;
#[cfg(any(unix, test))]
use std::path::Path;
use std::path::PathBuf;
#[cfg(any(unix, test))]
use std::time::Duration;

#[cfg(any(unix, test))]
use super::Proc;

/// More days than any process has run. Linux procps prints a wrapped negative number here
/// (`441077234-00:18:40`) for a process whose start is a tick ahead of its clock read.
#[cfg(any(unix, test))]
const WRAPPED_DAYS: u64 = 100 * 365;

/// Reads `ps` etime: `[[dd-]hh:]mm:ss`. A wrapped value means the process just started.
#[cfg(any(unix, test))]
pub(super) fn parse_etime(s: &str) -> Option<Duration> {
    let (days, rest) = match s.split_once('-') {
        Some((d, rest)) => (d.parse::<u64>().ok()?, rest),
        None => (0, s),
    };
    if days > WRAPPED_DAYS {
        return Some(Duration::ZERO);
    }
    let mut secs: u64 = 0;
    for field in rest.split(':') {
        secs = secs.checked_mul(60)?.checked_add(field.parse().ok()?)?;
    }
    Some(Duration::from_secs(
        secs.checked_add(days.checked_mul(86_400)?)?,
    ))
}

/// Reads one line of `ps -axo pid=,ppid=,uid=,rss=,etime=,args=`; `None` if it is short or a
/// number does not parse. `args` is the rest of the line, spaces kept. `comm` and `args` are
/// copied only when `keep(comm)`; otherwise they stay empty (no allocation).
#[cfg(any(unix, test))]
pub(super) fn parse_ps_line(line: &str, keep: &dyn Fn(&str) -> bool) -> Option<Proc> {
    let mut rest = line.trim();
    let mut head = [""; 5];
    for field in &mut head {
        let (word, tail) = rest.split_once(char::is_whitespace)?;
        *field = word;
        rest = tail.trim_start();
    }
    let [id, parent, owner, rss, etime] = head;
    let first = rest.split_whitespace().next()?;
    let comm = Path::new(first)
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or(first)
        .trim_start_matches('-');
    let (comm, args) = if keep(comm) {
        (comm.to_owned(), rest.to_owned())
    } else {
        (String::new(), String::new())
    };
    Some(Proc {
        pid: id.parse().ok()?,
        ppid: parent.parse().ok()?,
        uid: owner.parse().ok()?,
        rss_kb: rss.parse().ok()?,
        elapsed: parse_etime(etime)?,
        comm,
        args,
    })
}

/// Reads `kern.procargs2`: an int32 argc, the exec path, NUL padding, then argc NUL-terminated
/// strings. The kernel pads path+NUL to a multiple of 8 bytes (measured on macOS), so an empty
/// argv[0] is not eaten as padding.
#[cfg(any(target_os = "macos", test))]
pub(super) fn parse_procargs(b: &[u8]) -> io::Result<Vec<String>> {
    let bad = |msg| io::Error::new(io::ErrorKind::InvalidData, msg);
    let (argc, b) = b
        .split_first_chunk::<4>()
        .ok_or_else(|| bad("procargs2 too short"))?;
    let argc = usize::try_from(u32::from_ne_bytes(*argc)).unwrap_or(usize::MAX);
    let path_end = b
        .iter()
        .position(|&c| c == 0)
        .ok_or_else(|| bad("procargs2 malformed: no exec path end"))?;
    let start = ((path_end + 1 + 7) & !7).min(b.len());
    let mut out = Vec::new();
    for arg in b[start..].split_inclusive(|&c| c == 0).take(argc) {
        // A last string without its NUL is kept as it is.
        let arg = arg.strip_suffix(&[0]).unwrap_or(arg);
        out.push(String::from_utf8_lossy(arg).into_owned());
    }
    Ok(out)
}

/// Drops the ` (deleted)` suffix Linux adds to `/proc/pid/exe` when the file was replaced.
#[cfg(any(target_os = "linux", test))]
pub(super) fn trim_deleted(p: &str) -> &str {
    p.strip_suffix(" (deleted)").unwrap_or(p)
}

/// The exact argv of `pid`.
#[cfg(target_os = "macos")]
pub(super) fn read_argv(pid: i32) -> io::Result<Vec<String>> {
    parse_procargs(&crate::sys::procargs2(pid)?)
}

/// The file `pid` was started from.
#[cfg(target_os = "macos")]
pub(super) fn read_exec_path(pid: i32) -> io::Result<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let b = crate::sys::procargs2(pid)?;
    let b = b
        .get(4..)
        .ok_or_else(|| io::Error::other("procargs2 unreadable"))?;
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    Ok(PathBuf::from(OsStr::from_bytes(&b[..end])))
}

/// The exact argv of `pid`.
#[cfg(target_os = "linux")]
pub(super) fn read_argv(pid: i32) -> io::Result<Vec<String>> {
    let b = std::fs::read(format!("/proc/{pid}/cmdline"))?;
    let b = b.strip_suffix(&[0]).unwrap_or(&b);
    Ok(b.split(|&c| c == 0)
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect())
}

/// The file `pid` was started from.
#[cfg(target_os = "linux")]
pub(super) fn read_exec_path(pid: i32) -> io::Result<PathBuf> {
    let p = std::fs::read_link(format!("/proc/{pid}/exe"))?;
    Ok(PathBuf::from(trim_deleted(&p.to_string_lossy())))
}

/// The exact argv of `pid`: its command line, split the way Windows splits one.
#[cfg(windows)]
#[expect(
    dead_code,
    reason = "only procs::argv reads it, and adopt, which asks, is Unix-only"
)]
pub(super) fn read_argv(pid: i32) -> io::Result<Vec<String>> {
    Ok(crate::sys::split_command_line(&crate::sys::command_line(
        pid,
    )?))
}

/// The file `pid` was started from.
#[cfg(windows)]
pub(super) fn read_exec_path(pid: i32) -> io::Result<PathBuf> {
    crate::sys::image_path(pid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn buf(argc: u32, rest: &str) -> Vec<u8> {
        let mut b = argc.to_ne_bytes().to_vec();
        b.extend(rest.as_bytes());
        b
    }

    #[test]
    fn parse_procargs_cases() {
        let pad = "\0\0\0\0\0"; // "/bin/sleep"+NUL = 11 bytes, padded to 16
        let sleep = format!("/bin/sleep\0{pad}");
        let args = |v: &[&str]| Some(v.iter().map(|&s| s.to_owned()).collect::<Vec<_>>());
        for (name, input, want) in [
            (
                "normal",
                buf(2, &format!("{sleep}sleep\x0030\0ENV=1\0")),
                args(&["sleep", "30"]),
            ),
            (
                "empty argv0",
                buf(2, &format!("{sleep}\x0030\0ENV=1\0")),
                args(&["", "30"]),
            ),
            (
                "huge argc",
                buf(0xFFFF_FFFF, &format!("{sleep}a\0b\0")),
                args(&["a", "b"]),
            ),
            ("short", vec![1, 0], None),
            (
                "no final NUL",
                buf(2, &format!("{sleep}a\0b")),
                args(&["a", "b"]),
            ),
            ("no path end", buf(1, "/bin/sleep"), None),
        ] {
            assert_eq!(parse_procargs(&input).ok(), want, "{name}");
        }
    }

    #[test]
    fn parse_etime_cases() {
        for (input, want) in [
            ("1-02:03:04", Duration::from_secs(26 * 3600 + 3 * 60 + 4)),
            ("05:06", Duration::from_secs(5 * 60 + 6)),
            ("00:07", Duration::from_secs(7)),
            // procps, for a process whose start is a tick ahead of its clock read
            ("441077234-00:18:40", Duration::ZERO),
        ] {
            assert_eq!(parse_etime(input), Some(want), "{input}");
        }
        assert_eq!(parse_etime("x"), None);
    }

    #[test]
    fn trim_deleted_cases() {
        assert_eq!(
            trim_deleted("/usr/bin/cryopod (deleted)"),
            "/usr/bin/cryopod"
        );
        assert_eq!(trim_deleted("/usr/bin/cryopod"), "/usr/bin/cryopod");
    }

    /// Review Focus 5. NOT captured from a machine: built by hand from procps-ng conventions
    /// for `ps -axo pid=,ppid=,uid=,rss=,etime=,args=` (stdout only; procps also prints
    /// `Warning: bad syntax, perhaps a bogus '-'?` on stderr). Numbers are right-aligned in
    /// fixed-width columns, so a line starts with spaces and a short number has many; etime is
    /// `[[dd-]hh:]mm:ss`; args is the rest of the line, spaces inside kept.
    const LINUX_PS: &str = "\
    1     0     0  12952 12-04:55:10 /sbin/init splash
  842     1     0   9120    05:06:07 /usr/sbin/sshd -D
 2177   842  1000   7432       00:07 sshd: dev [priv]
 2301  2177  1000   5004       00:05 -bash
 2410  2301  1000 183460       00:03 /home/dev/.local/bin/claude --model opus fix the bug
 2455  2410  1000   3012       00:01 sh -c sleep 30; :
99999 99998  1000      0       00:00 [kworker/0:1-events]
 3000  2301  1000   1024
  abc     1     0   1024       00:01 not-a-number
";

    #[test]
    fn ps_lines_from_linux() {
        let procs: Vec<Proc> = LINUX_PS
            .lines()
            .filter_map(|l| parse_ps_line(l, &|_| true))
            .collect();
        let pids: Vec<i32> = procs.iter().map(|p| p.pid).collect();
        assert_eq!(
            pids,
            [1, 842, 2177, 2301, 2410, 2455, 99999],
            "short and bad lines skipped"
        );
        let p = |pid: i32| procs.iter().find(|p| p.pid == pid).unwrap();
        assert_eq!(
            p(1).elapsed,
            Duration::from_secs(12 * 86400 + 4 * 3600 + 55 * 60 + 10)
        );
        assert_eq!((p(1).ppid, p(1).uid, p(1).rss_kb), (0, 0, 12952));
        assert_eq!(p(1).comm, "init");
        assert_eq!(p(1).args, "/sbin/init splash");
        assert_eq!(
            (p(2301).comm.as_str(), p(2301).args.as_str()),
            ("bash", "-bash")
        );
        assert_eq!(p(2410).uid, 1000);
        assert_eq!(p(2410).comm, "claude");
        assert_eq!(
            p(2410).args,
            "/home/dev/.local/bin/claude --model opus fix the bug"
        );
        assert_eq!(p(2455).args, "sh -c sleep 30; :");
        // Go's filepath.Base cuts at the slash inside the brackets too; kept.
        assert_eq!(p(99999).comm, "0:1-events]");
    }
}
