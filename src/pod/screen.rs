//! The real terminal's output side: agent output gated by generation, the frozen screen, and
//! the text helpers it needs.

use std::fs::File;
#[cfg(unix)]
use std::io::ErrorKind;
use std::io::{self, Write};
#[cfg(unix)]
use std::os::fd::AsFd;
#[cfg(windows)]
use std::os::windows::io::AsHandle;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::SystemTime;

#[cfg(unix)]
use nix::poll::PollFlags;
use time::{OffsetDateTime, UtcOffset};

use crate::sys;

/// Undoes modes an agent may have left on: alternate screen, hidden cursor, colors, mouse,
/// bracketed paste, focus reporting, kitty keyboard, modifyOtherKeys.
pub(super) const RESET: &str = "\x1b[?1049l\x1b[?25h\x1b[0m\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?2004l\x1b[?1004l\x1b[<u\x1b[>4;0m";
pub(super) const FOCUS_ON: &str = "\x1b[?1004h";
pub(super) const FOCUS_OFF: &str = "\x1b[?1004l";
pub(super) const FOCUS_IN: &[u8] = b"\x1b[I";
pub(super) const FOCUS_OUT: &[u8] = b"\x1b[O";
pub(super) const CLEAR: &str = "\x1b[2J\x1b[H";

/// Guards stdout. Agent output is written only while its generation is current, so a late read
/// from a dead agent's PTY cannot draw over the frozen screen.
#[derive(Debug)]
pub(super) struct Screen(Mutex<(Option<u64>, Option<File>)>);

impl Screen {
    pub(super) fn new() -> Screen {
        // An unbuffered handle on fd 1: std's stdout is line-buffered.
        #[cfg(unix)]
        let out = io::stdout()
            .as_fd()
            .try_clone_to_owned()
            .ok()
            .map(File::from);
        #[cfg(windows)]
        let out = io::stdout()
            .as_handle()
            .try_clone_to_owned()
            .ok()
            .map(File::from);
        Screen(Mutex::new((None, out)))
    }

    pub(super) fn agent(&self, generation: u64, b: &[u8]) {
        let mut g = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if g.0 == Some(generation) {
            if let Some(out) = &mut g.1 {
                let _ = write_all_waiting(out, b);
            }
        }
    }

    pub(super) fn print(&self, s: &str) {
        let mut g = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(out) = &mut g.1 {
            let _ = write_all_waiting(out, s.as_bytes());
        }
    }

    /// Turns terminal focus reporting on (wake on focus); a panic turns it off again.
    pub(super) fn focus_on(&self) {
        FOCUS_REPORTING.store(true, Ordering::SeqCst);
        self.print(FOCUS_ON);
    }

    pub(super) fn focus_off(&self) {
        self.print(FOCUS_OFF);
        FOCUS_REPORTING.store(false, Ordering::SeqCst);
    }

    /// `None`: no agent may draw.
    pub(super) fn set_generation(&self, generation: Option<u64>) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).0 = generation;
    }
}

/// `write_all` that waits when the terminal was made non-blocking, so no output is dropped.
#[cfg(unix)]
fn write_all_waiting<W: Write + AsFd>(out: &mut W, mut b: &[u8]) -> io::Result<()> {
    while !b.is_empty() {
        match out.write(b) {
            Ok(0) => return Err(ErrorKind::WriteZero.into()),
            Ok(n) => b = &b[n..],
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                sys::wait_ready(out.as_fd(), PollFlags::POLLOUT)?;
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Console output is blocking, so a plain `write_all` keeps every byte.
#[cfg(windows)]
fn write_all_waiting<W: Write>(out: &mut W, b: &[u8]) -> io::Result<()> {
    out.write_all(b)
}

/// Whether the pod turned focus reporting on and has not turned it off: the panic hook must
/// then turn it off, or the shell after the pod gets focus reports (Go's deferred focusOff ran
/// on a panic; `panic = "abort"` skips the pod's own epilogue).
static FOCUS_REPORTING: AtomicBool = AtomicBool::new(false);

/// For the panic hook: writes [`FOCUS_OFF`] straight to stdout if focus reporting is on.
pub(super) fn focus_off_after_panic() {
    if FOCUS_REPORTING.swap(false, Ordering::SeqCst) {
        let mut out = io::stdout();
        let _ = out
            .write_all(FOCUS_OFF.as_bytes())
            .and_then(|()| out.flush());
    }
}

/// `t` in the local time zone, as Go's `time.Now()` holds it; UTC if the zone is unknown.
pub(super) fn local(t: SystemTime) -> OffsetDateTime {
    let utc = OffsetDateTime::from(t);
    let off = sys::utc_offset(utc.unix_timestamp())
        .ok()
        .and_then(|s| UtcOffset::from_whole_seconds(s).ok())
        .unwrap_or(UtcOffset::UTC);
    utc.to_offset(off)
}

/// What became of the session when the agent exited on a freeze.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Chat {
    Saved,
    /// The agent deleted it as it exited, so a key starts a new one.
    Deleted,
}

/// Drawn in raw mode, so lines end in `\r\n`. Wake-on-focus sends [`FOCUS_ON`] after it.
pub(super) fn frozen_screen(
    title: &str,
    agent: &str,
    mb: i64,
    at: OffsetDateTime,
    chat: Chat,
) -> String {
    let day = at.weekday().to_string();
    let day = day.get(..3).unwrap_or(&day);
    let (saved, key) = match chat {
        Chat::Deleted => (
            format!("{agent} deleted this chat as it closed, so there is nothing to resume."),
            "Press any key to start a new chat.",
        ),
        Chat::Saved => (
            "Nothing is lost. The whole conversation is saved.".to_owned(),
            "Press any key to thaw it.",
        ),
    };
    format!(
        "{RESET}\x1b]0;❄ {title}\x07{CLEAR}\
         \r\n   ❄  {title}   ({agent})\r\n\r\n\
         \x20  Frozen at {day} {:02}:{:02} to free memory (about {mb} MB).\r\n\
         \x20  {saved}\r\n\r\n\
         \x20  {key}   (q: stay closed)\r\n\r\n   ",
        at.hour(),
        at.minute()
    )
}

/// Drawn below the agent's own last output (no clear), so its error message stays readable.
pub(super) fn resume_failed_screen(agent: &str, status: i32) -> String {
    format!(
        "{RESET}\r\n\r\n   ❄  {agent} exited right after the thaw (status {status}); its message is above.\r\n\
         \x20  The pod is still frozen. Press any key to try again.   (q: stay closed)\r\n\r\n   "
    )
}

/// Drops control characters, so a session title cannot send terminal escapes.
pub(super) fn printable(s: &str) -> String {
    s.chars()
        .filter(|&c| !(c < '\u{20}' || ('\u{7f}'..'\u{a0}').contains(&c)))
        .collect()
}

/// Joins `argv` so a POSIX shell reads it back unchanged.
pub(super) fn shell_quote(argv: &[String]) -> String {
    let plain = |a: &str| {
        !a.is_empty()
            && a.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&b))
    };
    argv.iter()
        .map(|a| {
            if plain(a) {
                a.clone()
            } else {
                format!("'{}'", a.replace('\'', r#"'"'"'"#))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::{Date, Month};

    fn at(month: Month, day: u8, hour: u8, minute: u8, offset_hours: i8) -> OffsetDateTime {
        Date::from_calendar_date(2026, month, day)
            .unwrap()
            .with_hms(hour, minute, 0)
            .unwrap()
            .assume_offset(UtcOffset::from_hms(offset_hours, 0, 0).unwrap())
    }

    /// A non-blocking writer whose buffer fills must wait for room, not drop output.
    #[cfg(unix)]
    #[test]
    fn write_all_waiting_keeps_every_byte_on_a_full_non_blocking_fd() {
        use std::io::Read;
        use std::os::unix::net::UnixStream;
        let data: Vec<u8> = (0..4_000_000_u32).map(|i| i.to_le_bytes()[0]).collect();
        let (mut probe, _keep) = UnixStream::pair().unwrap();
        probe.set_nonblocking(true).unwrap();
        let err = probe.write_all(&data).unwrap_err();
        assert_eq!(
            err.kind(),
            ErrorKind::WouldBlock,
            "plain write_all fails here"
        );

        let (mut w, mut r) = UnixStream::pair().unwrap();
        w.set_nonblocking(true).unwrap();
        let reader = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(200)); // let the buffer fill
            let mut got = Vec::new();
            r.read_to_end(&mut got).unwrap();
            got
        });
        write_all_waiting(&mut w, &data).unwrap();
        drop(w);
        assert!(reader.join().unwrap() == data, "output lost or changed");
    }

    const GOLDEN: &str = include_str!("../../tests/golden/frozen_screen.bin");

    /// tests/golden/README.md rule 1: the time and the memory figure are masked.
    fn mask(s: &str, when: &str, mb: i64) -> String {
        s.replace(&format!("Frozen at {when}"), "Frozen at <DAY HH:MM>")
            .replace(&format!("about {mb} MB"), "about <N> MB")
    }

    #[test]
    fn printable_and_quote() {
        // Go: TestPrintableAndQuote
        assert_eq!(printable("a\x1b]0;x\x07b\u{9b}c ❄"), "a]0;xbc ❄");
        let argv: Vec<String> = ["claude", "--model", "opus", "it's", "a b"]
            .map(String::from)
            .into();
        assert_eq!(
            shell_quote(&argv),
            r#"claude --model opus 'it'"'"'s' 'a b'"#
        );
    }

    #[test]
    fn shell_quote_empty_word_is_quoted() {
        assert_eq!(shell_quote(&[String::new(), "x".into()]), "'' x");
    }

    #[test]
    fn frozen_screen_matches_golden() {
        let at = at(Month::November, 30, 19, 2, 3);
        let got = frozen_screen("fake chat", "claude", 412, at, Chat::Saved);
        assert!(got.contains("Frozen at Mon 19:02 "), "{got:?}");
        assert_eq!(mask(&got, "Mon 19:02", 412), GOLDEN);
    }

    #[test]
    fn frozen_screen_says_when_the_agent_deleted_the_chat() {
        let at = at(Month::December, 4, 0, 10, 0);
        let got = frozen_screen("proj", "gemini", 206, at, Chat::Deleted);
        assert!(
            got.contains("gemini deleted this chat as it closed"),
            "{got:?}"
        );
        assert!(
            got.contains("Press any key to start a new chat."),
            "{got:?}"
        );
        assert!(!got.contains("Nothing is lost"), "{got:?}");
    }

    #[test]
    fn frozen_screen_with_arabic_title_matches_golden() {
        // Review Focus 3: the title is written as is (UTF-8), in the tab title and the heading.
        let at = at(Month::December, 1, 8, 5, 0);
        let got = frozen_screen("حنش dev", "claude", 7, at, Chat::Saved);
        assert_eq!(
            mask(&got, "Tue 08:05", 7),
            GOLDEN.replace("fake chat", "حنش dev")
        );
    }

    #[test]
    fn local_matches_the_c_library_offset() {
        let now = SystemTime::now();
        let off = sys::utc_offset(OffsetDateTime::from(now).unix_timestamp()).unwrap();
        assert_eq!(local(now).offset().whole_seconds(), off);
    }
}
