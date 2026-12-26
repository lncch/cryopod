//! `alias`, `setup` and `uninstall`: the shell block that makes `claude` start under cryopod.

#[cfg(unix)]
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, IsTerminal, Write};
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

use super::{look_path, look_path_in};
use crate::agents;

const START_MARKER: &str = "# >>> cryopod >>>";
const END_MARKER: &str = "# <<< cryopod <<<";

pub(super) fn alias(args: &[String]) -> i32 {
    alias_run(args, None, &mut io::stdout().lock())
}

/// Runs at every shell start: `PATH` lookups only, nothing slow. `path` overrides `PATH`.
fn alias_run(args: &[String], path: Option<&std::ffi::OsStr>, out: &mut dyn Write) -> i32 {
    let fish = matches!(args, [a] if a == "--fish");
    let ps = matches!(args, [a] if a == "--powershell");
    if !args.is_empty() && !fish && !ps {
        eprintln!("usage: cryopod alias [--fish|--powershell]");
        return 2;
    }
    for n in agents::names() {
        let found = match path {
            Some(p) => look_path_in(n, p),
            None => look_path(n),
        };
        if found.is_none() {
            continue;
        }
        if ps {
            let _ = writeln!(out, "function {n} {{ cryopod run {n} @args }}");
            continue;
        }
        let eq = if fish { ' ' } else { '=' };
        let _ = writeln!(out, "alias {n}{eq}'cryopod run {n}'");
    }
    0
}

fn block_text(shell: &str) -> String {
    // if/fi, not &&: with cryopod missing the shell's $? stays 0
    let line = match shell {
        "fish" => "type -q cryopod; and cryopod alias --fish | source",
        "powershell" => "if (Get-Command cryopod -CommandType Application -ErrorAction SilentlyContinue) { cryopod alias --powershell | Out-String | Invoke-Expression }",
        _ => r#"if command -v cryopod >/dev/null 2>&1; then eval "$(cryopod alias)"; fi"#,
    };
    format!("{START_MARKER}\n{line}\n{END_MARKER}\n")
}

/// The files to edit for a shell; `None` for an unknown shell.
#[cfg(any(unix, test))]
fn rc_files(shell: &str, home: &Path) -> Option<Vec<PathBuf>> {
    match shell {
        "zsh" => Some(vec![home.join(".zshrc")]),
        "bash" => {
            let mut fs = vec![home.join(".bashrc")];
            // a login bash (Terminal.app) reads only the first of these that exists
            let login = [".bash_profile", ".bash_login", ".profile"]
                .iter()
                .map(|f| home.join(f))
                .find_map(|f| fs::read(&f).ok().map(|b| (f, b)));
            if let Some((f, b)) = login.filter(|_| cfg!(target_os = "macos")) {
                if !contains(&b, b".bashrc") {
                    fs.push(f);
                }
            }
            Some(fs)
        }
        "fish" => Some(vec![home.join(".config").join("fish").join("config.fish")]),
        _ => None,
    }
}

/// The agent aliases a shell file already defines: (agent, the line).
fn own_aliases(rc: &[u8]) -> Vec<(&'static str, String)> {
    let mut found = Vec::new();
    for line in String::from_utf8_lossy(rc).lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        // zsh `alias -s` binds a file suffix, not a command
        let mut flags = words.iter().skip(1).take_while(|w| w.starts_with('-'));
        if words.first() != Some(&"alias") || flags.any(|w| *w == "-s") {
            continue;
        }
        let args: Vec<&str> = words[1..]
            .iter()
            .copied()
            .filter(|w| !w.starts_with('-'))
            .collect();
        for n in agents::names() {
            // `name=value` anywhere (several on one line), or fish `alias name value`
            let posix = args
                .iter()
                .any(|w| w.strip_prefix(n).is_some_and(|a| a.starts_with('=')));
            let fish = args.len() > 1 && args[0] == n;
            if posix || fish {
                found.push((n, line.trim().to_owned()));
            }
        }
    }
    found
}

#[cfg(any(unix, test))]
fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

fn has_block(s: &[u8]) -> bool {
    let start = START_MARKER.as_bytes();
    s.split(|&c| c == b'\n').any(|l| trim_eol(l) == start)
}

/// Writes atomically to the real file behind a symlink. Unix keeps the file's mode.
fn write_through(path: &Path, data: &[u8]) -> io::Result<()> {
    static N: AtomicU32 = AtomicU32::new(0);
    let path = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(dir)?;
    let (tmp, mut file) = loop {
        let tmp = dir.join(format!(
            ".cryopod-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        match create_tmp(&tmp) {
            Ok(f) => break (tmp, f),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    };
    let done = write_file(&mut file, data, &path).and_then(|()| fs::rename(&tmp, &path));
    if done.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    done
}

/// A new temp file. Unix gives it mode 0600 until `write_file` sets the target's mode.
#[cfg(unix)]
fn create_tmp(tmp: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(tmp)
}

#[cfg(not(unix))]
fn create_tmp(tmp: &Path) -> io::Result<File> {
    OpenOptions::new().write(true).create_new(true).open(tmp)
}

#[cfg(unix)]
fn write_file(file: &mut File, data: &[u8], target: &Path) -> io::Result<()> {
    let mode = fs::metadata(target).map_or(0o644, |m| m.permissions().mode() & 0o777);
    file.write_all(data)?;
    file.set_permissions(fs::Permissions::from_mode(mode))?;
    file.sync_all()
}

#[cfg(not(unix))]
fn write_file(file: &mut File, data: &[u8], _target: &Path) -> io::Result<()> {
    file.write_all(data)?;
    file.sync_all()
}

/// Where `setup` reads the answer from.
enum Input<'a> {
    /// A terminal: ask.
    Terminal(&'a mut dyn BufRead),
    /// Not a terminal: never write without `--yes`.
    Piped,
    /// `--yes`: write without asking.
    Yes,
}

#[cfg(unix)]
pub(super) fn setup(args: &[String]) -> i32 {
    let Some(home) = home_dir() else {
        eprintln!("cryopod: $HOME is not defined");
        return 1;
    };
    let shell = env::var("SHELL").unwrap_or_default();
    let stdin = io::stdin();
    let mut lock = stdin.lock();
    let input = if stdin.is_terminal() {
        Input::Terminal(&mut lock)
    } else {
        Input::Piped
    };
    setup_run(args, &home, &shell, input, &mut io::stdout().lock())
}

#[cfg(unix)]
fn home_dir() -> Option<PathBuf> {
    env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

/// `--yes`, or no arguments: `Some(yes)`. `None` for anything else.
fn parse_setup_args(args: &[String]) -> Option<bool> {
    let mut yes = false;
    for a in args {
        if a != "--yes" {
            return None;
        }
        yes = true;
    }
    Some(yes)
}

/// `shell` is `$SHELL` as it is (a path, or empty).
#[cfg(any(unix, test))]
fn setup_run(
    args: &[String],
    home: &Path,
    shell: &str,
    input: Input<'_>,
    out: &mut dyn Write,
) -> i32 {
    let Some(yes) = parse_setup_args(args) else {
        eprintln!("usage: cryopod setup [--yes]");
        return 2;
    };
    let name = Path::new(shell)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let Some(files) = rc_files(name, home) else {
        let _ = writeln!(
            out,
            "Unknown shell {shell:?}. Add these lines to your shell's startup file:"
        );
        for n in agents::names() {
            let _ = writeln!(out, "alias {n}='cryopod run {n}'");
        }
        let _ = writeln!(out, r#"Or, in a POSIX shell: eval "$(cryopod alias)""#);
        return 0;
    };
    let input = if yes { Input::Yes } else { input };
    add_block(&files, name, input, out)
}

/// Adds the block to each file, asking first unless the input says `Yes`. Returns the exit code.
fn add_block(files: &[PathBuf], name: &str, mut input: Input<'_>, out: &mut dyn Write) -> i32 {
    for f in files {
        let shown = f.display();
        let old = match read_rc(f) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("cryopod: {shown}: {e}; nothing written");
                return 1;
            }
        };
        if has_block(&old) {
            let _ = writeln!(out, "{shown}: already set up. Nothing changed.");
            continue;
        }
        let _ = writeln!(out, "Add this to {shown}:\n\n{}", block_text(name));
        // the PowerShell block has no alias lines to compare against
        let notes = if name == "powershell" {
            Vec::new()
        } else {
            own_aliases(&old)
        };
        for (n, line) in notes {
            let _ = writeln!(
                out,
                "Note: {shown} already has its own alias for {n}: {line}\n\
                 The line that comes last wins. To keep your flags under cryopod, write:\n  \
                 alias {n}='cryopod run {n} <your flags>'\n"
            );
        }
        match &mut input {
            Input::Yes => {}
            Input::Piped => {
                let _ = writeln!(
                    out,
                    "Not a terminal, so nothing was written. Add it by hand, or run: cryopod setup --yes"
                );
                continue;
            }
            Input::Terminal(r) => {
                let _ = write!(out, "Add it? [y/N] ");
                let _ = out.flush();
                let mut ans = String::new();
                let _ = r.read_line(&mut ans);
                if !matches!(ans.trim().to_lowercase().as_str(), "y" | "yes") {
                    let _ = writeln!(out, "Nothing written.");
                    continue;
                }
            }
        }
        // the file may have been edited while the question waited
        let mut data = match read_rc(f) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("cryopod: {shown}: {e}; nothing written");
                return 1;
            }
        };
        if has_block(&data) {
            let _ = writeln!(out, "{shown}: already set up. Nothing changed.");
            continue;
        }
        if !data.is_empty() && !data.ends_with(b"\n") {
            data.push(b'\n');
        }
        data.extend_from_slice(block_text(name).as_bytes());
        if let Err(e) = write_through(f, &data) {
            eprintln!("cryopod: {e}");
            return 1;
        }
        let _ = writeln!(out, "Added to {shown}. Open a new shell to use it.");
    }
    0
}

/// The rc file's bytes; a missing file is empty. Any other read error, or a symlink to a
/// missing file, is an error: writing would replace what is there.
fn read_rc(f: &Path) -> io::Result<Vec<u8>> {
    match fs::read(f) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if fs::symlink_metadata(f).is_ok() {
                return Err(io::Error::other(
                    "a symlink to a missing file; not replacing the link",
                ));
            }
            Ok(Vec::new())
        }
        r => r,
    }
}

#[cfg(unix)]
pub(super) fn uninstall(args: &[String]) -> i32 {
    if !args.is_empty() {
        eprintln!("usage: cryopod uninstall");
        return 2;
    }
    let Some(home) = home_dir() else {
        eprintln!("cryopod: $HOME is not defined");
        return 1;
    };
    uninstall_run(&unix_rc_files(&home), &mut io::stdout().lock())
}

/// The rc files `uninstall` checks, in the order it reports them.
#[cfg(any(unix, test))]
fn unix_rc_files(home: &Path) -> Vec<PathBuf> {
    [
        ".zshrc",
        ".bashrc",
        ".bash_profile",
        ".bash_login",
        ".profile",
        ".config/fish/config.fish",
    ]
    .iter()
    .map(|f| home.join(f))
    .collect()
}

/// Strips the marker block from each file, touching nothing else.
fn uninstall_run(files: &[PathBuf], out: &mut dyn Write) -> i32 {
    let (mut found, mut code) = (false, 0);
    for f in files {
        let Ok(b) = fs::read(f) else { continue };
        if !has_block(&b) {
            continue;
        }
        found = true;
        let (mut keep, mut inside, mut done) = (Vec::new(), false, false);
        for l in b.split_inclusive(|&c| c == b'\n') {
            let t = trim_eol(l);
            if !done && !inside && t == START_MARKER.as_bytes() {
                inside = true;
            } else if inside && t == END_MARKER.as_bytes() {
                (inside, done) = (false, true);
            } else if !inside {
                keep.extend_from_slice(l);
            }
        }
        if inside {
            // no end marker: removing would eat the rest of the file
            eprintln!(
                "cryopod: {}: start marker without end marker; left unchanged",
                f.display()
            );
            code = 1;
            continue;
        }
        if let Err(e) = write_through(f, &keep) {
            eprintln!("cryopod: {e}");
            code = 1;
            continue;
        }
        let _ = writeln!(out, "Removed the cryopod block from {}.", f.display());
    }
    if !found {
        let _ = writeln!(out, "no cryopod block found. Nothing to remove.");
    }
    code
}

/// Windows: `setup` and `uninstall` act on the PowerShell profile files.
#[cfg(windows)]
pub(super) fn setup(args: &[String]) -> i32 {
    let Some(yes) = parse_setup_args(args) else {
        eprintln!("usage: cryopod setup [--yes]");
        return 2;
    };
    let (files, policy) = match ps_profiles() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("cryopod: {e}");
            return 1;
        }
    };
    let mut lock = io::stdin().lock();
    let input = if yes {
        Input::Yes
    } else if io::stdin().is_terminal() {
        Input::Terminal(&mut lock)
    } else {
        Input::Piped
    };
    let mut out = io::stdout().lock();
    let code = add_block(&files, "powershell", input, &mut out);
    let policy = policy.trim();
    if code == 0
        && ["restricted", "allsigned"]
            .iter()
            .any(|p| policy.eq_ignore_ascii_case(p))
    {
        let _ = writeln!(
            out,
            "PowerShell blocks profile scripts here (execution policy: {policy}). To allow them for your account, run:\n  Set-ExecutionPolicy -Scope CurrentUser RemoteSigned"
        );
    }
    code
}

#[cfg(windows)]
pub(super) fn uninstall(args: &[String]) -> i32 {
    if !args.is_empty() {
        eprintln!("usage: cryopod uninstall");
        return 2;
    }
    match ps_profiles() {
        Ok((files, _)) => uninstall_run(&files, &mut io::stdout().lock()),
        Err(e) => {
            eprintln!("cryopod: {e}");
            1
        }
    }
}

/// The PowerShell profile paths (Windows PowerShell, and pwsh if installed) and the execution policy.
#[cfg(windows)]
fn ps_profiles() -> Result<(Vec<PathBuf>, String), String> {
    let (profile, policy) = ps_query("powershell.exe")?;
    let mut files = vec![PathBuf::from(profile)];
    if look_path("pwsh").is_some() {
        let pwsh = PathBuf::from(ps_query("pwsh")?.0);
        if !files.contains(&pwsh) {
            files.push(pwsh);
        }
    }
    Ok((files, policy))
}

/// Runs `exe` to print `$PROFILE` (line 1) and the execution policy (line 2).
#[cfg(windows)]
fn ps_query(exe: &str) -> Result<(String, String), String> {
    let out = Command::new(exe)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "$PROFILE; Get-ExecutionPolicy",
        ])
        .output()
        .map_err(|e| format!("cannot run {exe}: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout);
    let mut lines = text.lines().map(str::trim);
    match lines.next() {
        Some(profile) if !profile.is_empty() => Ok((
            profile.to_owned(),
            lines.next().unwrap_or_default().to_owned(),
        )),
        _ => Err(format!(
            "{exe} printed no profile path: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )),
    }
}

/// The line without its trailing `\r` and `\n` characters.
fn trim_eol(l: &[u8]) -> &[u8] {
    let n = l
        .iter()
        .rposition(|b| !matches!(b, b'\r' | b'\n'))
        .map_or(0, |i| i + 1);
    &l[..n]
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::ffi::OsStr;
    use std::io::Cursor;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;
    #[cfg(unix)]
    use std::process::Command;

    use super::*;
    use crate::testutil::TempDir;

    fn read(p: &Path) -> String {
        fs::read_to_string(p).expect("read file")
    }

    /// Runs setup with `answer` typed on a terminal (`Some`) or with no terminal (`None`).
    fn setup_with(home: &Path, shell: &str, answer: Option<&str>, args: &[&str]) -> (i32, String) {
        let args: Vec<String> = args.iter().map(|&a| a.to_owned()).collect();
        let mut out = Vec::new();
        let mut typed = Cursor::new(answer.unwrap_or_default().as_bytes().to_vec());
        let input = match answer {
            Some(_) => Input::Terminal(&mut typed),
            None => Input::Piped,
        };
        let code = setup_run(&args, home, shell, input, &mut out);
        (code, String::from_utf8(out).expect("utf-8"))
    }

    fn uninstall(home: &Path) -> (i32, String) {
        let mut out = Vec::new();
        let code = uninstall_run(&unix_rc_files(home), &mut out);
        (code, String::from_utf8(out).expect("utf-8"))
    }

    #[cfg(unix)]
    #[test]
    fn setup_asks_and_writes() {
        let home = TempDir::new();
        let rc = home.path().join(".zshrc");
        fs::write(&rc, "export A=1\n").expect("write");
        fs::set_permissions(&rc, fs::Permissions::from_mode(0o600)).expect("chmod");
        setup_with(home.path(), "/bin/zsh", Some("n\n"), &[]);
        assert_eq!(read(&rc), "export A=1\n", "n must not write");
        setup_with(home.path(), "/bin/zsh", Some(""), &[]); // EOF = no
        assert_eq!(read(&rc), "export A=1\n", "EOF must not write");
        let (_, out) = setup_with(home.path(), "/bin/zsh", Some("YES\n"), &[]);
        let got = read(&rc);
        assert!(
            got.matches(START_MARKER).count() == 1
                && got.contains(
                    r#"if command -v cryopod >/dev/null 2>&1; then eval "$(cryopod alias)"; fi"#
                )
                && got.starts_with("export A=1\n"),
            "bad file: {got:?}"
        );
        assert!(out.contains("Add it? [y/N] "), "no prompt: {out:?}");
        let mode = fs::metadata(&rc).expect("stat").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "mode lost");
    }

    #[test]
    fn setup_idempotent() {
        let home = TempDir::new();
        let rc = home.path().join(".zshrc");
        setup_with(home.path(), "/bin/zsh", Some("y\n"), &[]);
        let first = read(&rc);
        let (_, out) = setup_with(home.path(), "/bin/zsh", Some("y\n"), &[]);
        assert!(
            read(&rc) == first && out.contains("already set up"),
            "not idempotent: {out:?}"
        );
    }

    #[test]
    fn setup_no_tty_needs_yes() {
        let home = TempDir::new();
        let rc = home.path().join(".zshrc");
        setup_with(home.path(), "/bin/zsh", None, &[]);
        assert!(!rc.exists(), "wrote without tty and without --yes");
        setup_with(home.path(), "/bin/zsh", None, &["--yes"]);
        assert!(read(&rc).contains(START_MARKER), "--yes must write");
    }

    #[test]
    fn setup_fish_and_unknown() {
        let home = TempDir::new();
        setup_with(home.path(), "/usr/bin/fish", None, &["--yes"]);
        let got = read(&home.path().join(".config/fish/config.fish"));
        assert!(
            got.contains("type -q cryopod; and cryopod alias --fish | source"),
            "fish: {got:?}"
        );
        let home = TempDir::new();
        let (code, out) = setup_with(home.path(), "/bin/nu", None, &["--yes"]);
        assert!(
            code == 0 && out.contains("alias claude='cryopod run claude'"),
            "unknown: {code} {out:?}"
        );
        assert_eq!(
            fs::read_dir(home.path()).expect("ls").count(),
            0,
            "unknown shell wrote files"
        );
    }

    #[cfg(unix)]
    #[test]
    fn setup_through_symlink() {
        let home = TempDir::new();
        let real = home.path().join("dots").join("zshrc");
        fs::create_dir_all(real.parent().expect("parent")).expect("mkdir");
        fs::write(&real, "x\n").expect("write");
        fs::set_permissions(&real, fs::Permissions::from_mode(0o640)).expect("chmod");
        let link = home.path().join(".zshrc");
        symlink(&real, &link).expect("symlink");
        setup_with(home.path(), "/bin/zsh", Some("y\n"), &[]);
        assert!(
            fs::symlink_metadata(&link)
                .expect("lstat")
                .file_type()
                .is_symlink(),
            "symlink replaced"
        );
        assert!(read(&real).contains(START_MARKER), "target not written");
        assert_eq!(
            fs::metadata(&real).expect("stat").permissions().mode() & 0o777,
            0o640,
            "mode lost"
        );
    }

    /// An rc file that exists but cannot be read must not be replaced by the block alone.
    #[cfg(unix)]
    #[test]
    fn setup_refuses_an_unreadable_rc() {
        let home = TempDir::new();
        let rc = home.path().join(".zshrc");
        fs::write(&rc, "export KEEP=1\n").expect("write");
        fs::set_permissions(&rc, fs::Permissions::from_mode(0o000)).expect("chmod");
        let (code, _) = setup_with(home.path(), "/bin/zsh", None, &["--yes"]);
        fs::set_permissions(&rc, fs::Permissions::from_mode(0o600)).expect("chmod back");
        assert_eq!(code, 1, "an unreadable rc must be refused");
        assert_eq!(read(&rc), "export KEEP=1\n", "rc replaced");
    }

    /// A symlink to a missing file is left alone, not replaced by a regular file.
    #[cfg(unix)]
    #[test]
    fn setup_refuses_a_dangling_symlink_rc() {
        let home = TempDir::new();
        let link = home.path().join(".zshrc");
        let target = home.path().join("dots").join("zshrc");
        symlink(&target, &link).expect("symlink");
        let (code, _) = setup_with(home.path(), "/bin/zsh", None, &["--yes"]);
        assert_eq!(code, 1, "a dangling symlink rc must be refused");
        assert!(
            fs::symlink_metadata(&link)
                .expect("lstat")
                .file_type()
                .is_symlink(),
            "symlink replaced"
        );
        assert!(!target.exists(), "wrote through a dangling symlink");
    }

    /// A login bash (Terminal.app on macOS) reads the first of `.bash_profile`, `.bash_login` and
    /// `.profile`. When that file does not load `.bashrc`, it gets the block too.
    #[test]
    fn setup_bash_writes_the_login_file_bash_reads() {
        let mac = cfg!(target_os = "macos");
        for (files, want_login) in [
            (&[(".profile", "export P=1\n")][..], Some(".profile")),
            (
                &[(".bash_login", "x\n"), (".profile", "y\n")],
                Some(".bash_login"),
            ),
            (
                &[(".bash_profile", ". ~/.bashrc\n"), (".profile", "y\n")],
                None,
            ),
            (&[], None),
        ] {
            let home = TempDir::new();
            for (f, body) in files {
                fs::write(home.path().join(f), body).expect("write");
            }
            setup_with(home.path(), "/bin/bash", None, &["--yes"]);
            assert!(read(&home.path().join(".bashrc")).contains(START_MARKER));
            for f in [".bash_profile", ".bash_login", ".profile"] {
                let got = fs::read_to_string(home.path().join(f)).unwrap_or_default();
                let want = mac && want_login == Some(f);
                assert_eq!(got.contains(START_MARKER), want, "{files:?}: {f}");
            }
            let (_, out) = uninstall(home.path());
            for f in [".bashrc", ".bash_profile", ".bash_login", ".profile"] {
                let got = fs::read_to_string(home.path().join(f)).unwrap_or_default();
                assert!(!got.contains(START_MARKER), "{f} kept the block: {out}");
            }
        }
    }

    /// The shell file's own alias for an agent: the line that comes last wins, so say so.
    #[test]
    fn setup_warns_about_an_own_agent_alias() {
        let home = TempDir::new();
        let rc = home.path().join(".zshrc");
        fs::write(
            &rc,
            "alias claude=\"claude --model opus\"\n  alias goose='goose session'\n# alias codex=x\nalias claudex=y\nalias\tcrush='crush -y'\nalias -g droid='droid --auto'\nalias ll='ls -la' qwen='qwen -y'\nalias -s kimi=less\nalias gemini\nalias opencode='opencode -s x'\n",
        )
        .expect("write");
        let (_, out) = setup_with(home.path(), "/bin/zsh", None, &["--yes"]);
        assert!(
            out.contains(
                "already has its own alias for claude: alias claude=\"claude --model opus\""
            ) && out.contains("alias claude='cryopod run claude <your flags>'")
                && out.contains("already has its own alias for goose")
                && out.contains("already has its own alias for crush")
                && out.contains("already has its own alias for droid")
                && out.contains("already has its own alias for qwen")
                && out.contains("already has its own alias for opencode"),
            "{out}"
        );
        assert!(
            ["codex", "claudex", "kimi", "gemini"]
                .iter()
                .all(|n| !out.contains(&format!("alias for {n}:"))),
            "{out}"
        );
        let home = TempDir::new();
        let (_, out) = setup_with(home.path(), "/bin/zsh", None, &["--yes"]);
        assert!(!out.contains("its own alias"), "{out}");
    }

    #[test]
    fn uninstall_removes_only_block() {
        let home = TempDir::new();
        let rc = home.path().join(".zshrc");
        let orig = "# before\r\nexport A=1\n\n  weird   \nlast line no newline";
        fs::write(&rc, orig).expect("write");
        setup_with(home.path(), "/bin/zsh", Some("y\n"), &[]);
        let (code, out) = uninstall(home.path());
        assert_eq!(code, 0, "{out}");
        let got = read(&rc);
        assert!(
            !got.contains("cryopod") && got.starts_with(orig),
            "got {got:?}"
        );
        // tail after block survives
        fs::write(&rc, format!("a\n{}b\n", block_text("zsh"))).expect("write");
        uninstall(home.path());
        assert_eq!(read(&rc), "a\nb\n");
        let (code, out) = uninstall(home.path());
        assert!(code == 0 && out.contains("no cryopod block"), "{out}");
    }

    #[cfg(unix)]
    #[test]
    fn alias_only_installed_agents() {
        let bin = TempDir::new();
        let codex = bin.path().join("codex");
        fs::write(&codex, "#!/bin/sh\n").expect("write");
        fs::set_permissions(&codex, fs::Permissions::from_mode(0o755)).expect("chmod");
        let path: &OsStr = bin.path().as_os_str();
        let mut out = Vec::new();
        alias_run(&[], Some(path), &mut out);
        assert_eq!(
            String::from_utf8_lossy(&out),
            "alias codex='cryopod run codex'\n"
        );
        out.clear();
        alias_run(&["--fish".to_owned()], Some(path), &mut out);
        assert_eq!(
            String::from_utf8_lossy(&out),
            "alias codex 'cryopod run codex'\n"
        );
    }

    #[test]
    fn uninstall_removes_old_unguarded_block() {
        let home = TempDir::new();
        let rc = home.path().join(".zshrc");
        fs::write(
            &rc,
            format!("a\n{START_MARKER}\neval \"$(cryopod alias)\"\n{END_MARKER}\nb\n"),
        )
        .expect("write");
        assert_eq!(uninstall(home.path()).0, 0);
        assert_eq!(read(&rc), "a\nb\n");
    }

    /// The v2.0 block body used `&&`; uninstall still removes it.
    #[test]
    fn uninstall_removes_old_and_block() {
        let home = TempDir::new();
        let rc = home.path().join(".zshrc");
        let old = r#"command -v cryopod >/dev/null 2>&1 && eval "$(cryopod alias)""#;
        fs::write(&rc, format!("a\n{START_MARKER}\n{old}\n{END_MARKER}\nb\n")).expect("write");
        assert_eq!(uninstall(home.path()).0, 0);
        assert_eq!(read(&rc), "a\nb\n");
    }

    /// With cryopod not on PATH the block must leave `$?` at 0, so a prompt shows no error.
    #[cfg(unix)] // runs /bin/sh; Windows uses the PowerShell block
    #[test]
    fn block_keeps_status_zero_without_cryopod() {
        let script = format!("PATH=/nonexistent; {}echo \"status=$?\"", block_text("zsh"));
        let out = Command::new("/bin/sh")
            .args(["-c", &script])
            .output()
            .expect("run sh");
        assert!(out.status.success(), "{out:?}");
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "status=0");
    }

    #[test]
    fn uninstall_without_end_marker_changes_nothing() {
        let home = TempDir::new();
        let rc = home.path().join(".zshrc");
        let text = format!("a\n{START_MARKER}\nkeep me\n");
        fs::write(&rc, &text).expect("write");
        assert_eq!(uninstall(home.path()).0, 1);
        assert_eq!(read(&rc), text);
    }

    /// A runnable file named `name` in `dir`, as `look_path_in` finds it on this platform.
    fn fake_agent(dir: &Path, name: &str) {
        #[cfg(unix)]
        {
            let p = dir.join(name);
            fs::write(&p, "#!/bin/sh\n").expect("write");
            fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).expect("chmod");
        }
        #[cfg(windows)]
        fs::write(dir.join(format!("{name}.exe")), "").expect("write");
    }

    #[test]
    fn alias_powershell_defines_functions() {
        let bin = TempDir::new();
        fake_agent(bin.path(), "codex");
        let mut out = Vec::new();
        let code = alias_run(
            &["--powershell".to_owned()],
            Some(bin.path().as_os_str()),
            &mut out,
        );
        assert_eq!(code, 0);
        assert_eq!(
            String::from_utf8_lossy(&out),
            "function codex { cryopod run codex @args }\n"
        );
    }

    #[test]
    fn block_text_powershell_line() {
        assert_eq!(
            block_text("powershell").lines().collect::<Vec<_>>(),
            [
                START_MARKER,
                "if (Get-Command cryopod -CommandType Application -ErrorAction SilentlyContinue) { cryopod alias --powershell | Out-String | Invoke-Expression }",
                END_MARKER,
            ]
        );
    }

    /// A profile in a folder that does not exist yet gets the block once. Uninstall keeps the
    /// other lines, including CRLF ones.
    #[test]
    fn profile_block_added_once_and_removed() {
        let home = TempDir::new();
        let profile = home
            .path()
            .join("Documents")
            .join("PowerShell")
            .join("profile.ps1");
        let files = [profile.clone()];
        assert_eq!(
            add_block(&files, "powershell", Input::Yes, &mut Vec::new()),
            0
        );
        assert_eq!(read(&profile), block_text("powershell"));
        let mut out = Vec::new();
        assert_eq!(add_block(&files, "powershell", Input::Yes, &mut out), 0);
        assert!(String::from_utf8_lossy(&out).contains("already set up"));
        assert_eq!(read(&profile), block_text("powershell"), "added twice");

        fs::write(&profile, "a\r\nb\r\n").expect("write");
        add_block(&files, "powershell", Input::Yes, &mut Vec::new());
        assert!(read(&profile).starts_with("a\r\nb\r\n"), "CRLF lost");
        assert_eq!(uninstall_run(&files, &mut Vec::new()), 0);
        assert_eq!(read(&profile), "a\r\nb\r\n");

        // CRLF inside the marker block itself (e.g. edited on Windows)
        let crlf_block = format!("a\r\n{START_MARKER}\r\nline\r\n{END_MARKER}\r\nb\r\n");
        fs::write(&profile, &crlf_block).expect("write");
        let mut out = Vec::new();
        assert_eq!(add_block(&files, "powershell", Input::Yes, &mut out), 0);
        assert!(
            String::from_utf8_lossy(&out).contains("already set up"),
            "CRLF block not seen: {out:?}"
        );
        assert_eq!(read(&profile), crlf_block, "CRLF block duplicated");
        assert_eq!(uninstall_run(&files, &mut Vec::new()), 0);
        assert_eq!(read(&profile), "a\r\nb\r\n", "CRLF block not removed");
    }

    /// Edits the rc file while the question waits, then answers yes.
    struct EditsThenYes(PathBuf);
    impl io::Read for EditsThenYes {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Ok(0)
        }
    }
    impl BufRead for EditsThenYes {
        fn fill_buf(&mut self) -> io::Result<&[u8]> {
            fs::write(&self.0, "export EDITED=1\n")?;
            Ok(b"y\n")
        }
        fn consume(&mut self, _: usize) {}
    }

    #[test]
    fn an_edit_made_while_the_question_waits_is_kept() {
        let tmp = crate::testutil::TempDir::new();
        let rc = tmp.path().join("rc");
        fs::write(&rc, "export OLD=1\n").unwrap();
        let mut typed = EditsThenYes(rc.clone());
        let input = Input::Terminal(&mut typed);
        assert_eq!(
            add_block(std::slice::from_ref(&rc), "zsh", input, &mut Vec::new()),
            0
        );
        let got = fs::read_to_string(&rc).unwrap();
        assert!(
            got.starts_with("export EDITED=1\n") && has_block(got.as_bytes()),
            "{got}"
        );
    }
}
