//! Tracks whether the user has typed text that was not yet sent.
//!
//! A byte state machine over raw stdin chunks. A split sequence parses like a whole one.

/// Bounds the recorded line so a huge paste cannot grow memory.
const MAX_LINE: usize = 256;
/// Bytes an OSC/DCS/APC/PM/SOS string may hold before it counts as a keystroke, not a reply.
const MAX_STRING: usize = 512;
/// Bounds the kept CSI parameter bytes.
const MAX_CSI_PARAMS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Ground,
    Esc,
    Csi,
    /// ESC O: one more byte follows.
    Ss3,
    /// OSC/DCS/APC/PM/SOS string: ends at BEL or ESC \.
    Str,
    /// Saw ESC inside such a string.
    StrEsc,
    /// ESC [ M: three raw bytes follow.
    Mouse,
}

/// Unsent typed text. Feed it every raw stdin chunk.
#[derive(Debug)]
pub(crate) struct Unsent {
    /// Printable characters typed since the last reset.
    count: usize,
    /// Unknown input may be in the prompt (pending).
    dirty: bool,
    /// The line text is unknown (`take_sent` records "").
    line_dirty: bool,
    /// Bytes seen in the current string.
    str_len: usize,
    line: Vec<u8>,
    sent: Vec<String>,
    /// An edited line that still started like `/loop` or `/schedule` was submitted.
    maybe_schedule: bool,
    state: State,
    /// CSI parameter bytes.
    params: Vec<u8>,
    /// Mouse bytes left.
    skip: usize,
    /// Lines that may be prompts sent since the last `take_prompted`.
    prompts: usize,
}

impl Unsent {
    pub(crate) fn new() -> Unsent {
        Unsent {
            count: 0,
            dirty: false,
            line_dirty: false,
            str_len: 0,
            line: Vec::new(),
            sent: Vec::new(),
            maybe_schedule: false,
            state: State::Ground,
            params: Vec::new(),
            skip: 0,
            prompts: 0,
        }
    }

    /// An open string counts as pending: a real Alt+] swallows later typing.
    /// So does an open CSI or mouse report: `ESC [ 1 2` may be typed text the parser holds.
    pub(crate) fn pending(&self) -> bool {
        self.count > 0
            || self.dirty
            || matches!(
                self.state,
                State::Str | State::StrEsc | State::Csi | State::Mouse
            )
    }

    /// Clears the typed-text state and the parser. Lines already submitted stay in
    /// `take_sent`. A thaw calls it, so an Esc left open before a freeze cannot eat the first
    /// key after it.
    pub(crate) fn reset(&mut self) {
        self.count = 0;
        self.dirty = false;
        self.line_dirty = false;
        self.line.clear();
        self.state = State::Ground;
        self.params.clear();
        self.skip = 0;
        self.str_len = 0;
    }

    /// Returns lines submitted with Enter since the last call.
    /// A line with an unknown escape in it is returned as "".
    pub(crate) fn take_sent(&mut self) -> Vec<String> {
        std::mem::take(&mut self.sent)
    }

    /// Whether an edited line (its exact text unknown, so `take_sent` gave "") still started
    /// like `/loop` or `/schedule` (Tab-completed, or fixed with the arrow keys) since the last
    /// call. A recalled history line shows no text at all and is not caught.
    pub(crate) fn take_maybe_schedule(&mut self) -> bool {
        std::mem::take(&mut self.maybe_schedule)
    }

    /// Whether a prompt may have been sent since the last call: an Enter on a line not known
    /// to be blank (its text unknown, a slash command or any text). A blank Enter, a key that
    /// sends nothing or a terminal reply is not one. Reset does not clear it.
    pub(crate) fn take_prompted(&mut self) -> bool {
        std::mem::take(&mut self.prompts) > 0
    }

    fn unknown(&mut self) {
        self.dirty = true;
        self.line_dirty = true;
    }

    fn enter(&mut self) {
        // `\` then Enter adds a line in the prompt (Claude Code); it sends nothing.
        if self.line.last() == Some(&b'\\') {
            self.line.pop();
            self.add(b'\n');
            return;
        }
        let line = if self.line_dirty {
            if looks_like_schedule(&self.line) {
                self.maybe_schedule = true;
            }
            String::new()
        } else {
            String::from_utf8_lossy(&self.line).into_owned()
        };
        // Any line not known to be blank may be a prompt: a pasted or edited one (text
        // unknown), a slash command, an Alt+key leftover. Too early a first prompt only adds
        // candidates (refusals); too late would skip the pod's own session.
        if self.line_dirty || !line.trim().is_empty() {
            self.prompts = self.prompts.saturating_add(1);
        }
        self.sent.push(line);
        self.reset();
    }

    /// A line break typed into the prompt (Alt+Enter, Ctrl+J): text stays unsent.
    fn newline(&mut self) {
        self.count += 1;
        self.add(b'\n');
    }

    fn backspace(&mut self) {
        self.count = self.count.saturating_sub(1);
        let n = self.line.len();
        // Drop the last UTF-8 character; bytes that are not one are dropped singly.
        let size = (1..=n.min(4))
            .find(|&k| std::str::from_utf8(&self.line[n - k..]).is_ok())
            .unwrap_or(1.min(n));
        self.line.truncate(n - size);
    }

    pub(crate) fn feed(&mut self, bytes: &[u8]) {
        for &c in bytes {
            match self.state {
                State::Ground => self.ground(c),
                State::Esc => self.esc(c),
                State::Ss3 => self.state = State::Ground,
                State::Str | State::StrEsc => self.string(c),
                State::Mouse => {
                    self.skip -= 1;
                    if self.skip == 0 {
                        self.state = State::Ground;
                    }
                }
                State::Csi => match c {
                    0x1b => self.state = State::Esc,
                    0x20..=0x3f => {
                        if self.params.len() < MAX_CSI_PARAMS {
                            self.params.push(c);
                        }
                    }
                    0x40..=0x7e => self.csi(c),
                    _ => {
                        self.unknown();
                        self.state = State::Ground;
                    }
                },
            }
        }
    }

    fn esc(&mut self, c: u8) {
        match c {
            b'[' => {
                self.state = State::Csi;
                self.params.clear();
            }
            // OSC, DCS, APC, PM, SOS: terminal replies that end at ST.
            b']' | b'P' | b'_' | b'^' | b'X' => {
                self.state = State::Str;
                self.str_len = 0;
            }
            b'O' => {
                self.unknown();
                self.state = State::Ss3;
            }
            // Alt+Enter, and Shift+Enter as /terminal-setup maps it: a line break, not a send.
            // (Esc then Enter with nothing between parses the same; it stays pending, the safe side.)
            b'\r' => {
                self.state = State::Ground;
                self.newline();
            }
            0x1b => {}
            _ => {
                self.state = State::Ground;
                if (0x20..0x7f).contains(&c) {
                    // Esc then a typed key, or Alt+key.
                    self.dirty = true;
                }
                self.ground(c);
            }
        }
    }

    fn string(&mut self, c: u8) {
        self.str_len += 1;
        if self.str_len > MAX_STRING || matches!(c, b'\r' | b'\n' | 0x03) {
            // Not a real reply: a keystroke opened it. Leave and keep the byte's meaning.
            self.unknown();
            self.state = State::Ground;
            self.ground(c);
        } else if self.state == State::StrEsc {
            if c == b'\\' {
                self.state = State::Ground;
            } else if c != 0x1b {
                self.state = State::Str;
            }
        } else if c == 0x07 {
            self.state = State::Ground;
        } else if c == 0x1b {
            self.state = State::StrEsc;
        }
    }

    fn ground(&mut self, c: u8) {
        match c {
            0x1b => self.state = State::Esc,
            b'\r' => self.enter(),
            0x03 => self.reset(),
            // Ctrl+U clears the cursor's line only: the whole draft just when it is one known
            // line with the cursor at its end.
            0x15 if !self.dirty && !self.line.contains(&b'\n') && self.line.len() < MAX_LINE => {
                self.reset();
            }
            0x7f | 0x08 => self.backspace(),
            // Tab, history, paste, yank: unseen text. Cursor keys (Ctrl+A/B/E/F/P/N), edit
            // keys (Ctrl+D/K/T/W/_) and the other Ctrl+U: the text and cursor are not known.
            0x09 | 0x12 | 0x16 | 0x19 | 0x01 | 0x02 | 0x04 | 0x05 | 0x06 | 0x0b | 0x0e | 0x10
            | 0x14 | 0x15 | 0x17 | 0x1f => self.unknown(),
            // Ctrl+J is a newline in the prompt.
            b'\n' => self.newline(),
            0x20..=0x7e | 0xc0..=0xff => {
                self.count += 1;
                self.add(c);
            }
            // UTF-8 continuation: part of the same character.
            0x80..=0xbf => self.add(c),
            _ => {}
        }
    }

    fn add(&mut self, c: u8) {
        if self.line.len() < MAX_LINE {
            self.line.push(c);
        }
    }

    fn csi(&mut self, final_byte: u8) {
        self.state = State::Ground;
        let p = self.params.as_slice();
        let first = p.first().copied();
        match final_byte {
            // DECRPM reply ESC [ ? n ; m $ y
            b'y' if !p.ends_with(b"$") => self.unknown(),
            b'I' | b'O' if !p.is_empty() => self.unknown(),
            b'M' => match first {
                None => {
                    self.state = State::Mouse;
                    self.skip = 3;
                }
                Some(b'<') => {}
                Some(_) => self.unknown(),
            },
            b'm' if first != Some(b'<') => self.unknown(),
            b'c' if !matches!(first, Some(b'?' | b'>')) => self.unknown(),
            b'u' => match p {
                b"13" | b"13;1" => self.enter(),
                b"99;5" => self.reset(),
                _ if first == Some(b'?') => {}
                _ => self.unknown(),
            },
            b'~' => {
                if p == b"27;1;13" {
                    self.enter();
                } else {
                    self.unknown();
                }
            }
            b'y' | b'I' | b'O' | b'R' | b't' | b'm' | b'c' => {}
            _ => self.unknown(),
        }
    }
}

/// Whether a line's known bytes start like `/loop` or `/schedule`: the first word is at least
/// `/lo` or `/sc` and fits one of them (`/lo` Tab-completed) or extends it (`/loop5m`).
fn looks_like_schedule(line: &[u8]) -> bool {
    let text = String::from_utf8_lossy(line);
    let word = text.split_whitespace().next().unwrap_or("");
    word.len() >= 3
        && ["/loop", "/schedule"]
            .iter()
            .any(|cmd| cmd.starts_with(word) || word.starts_with(cmd))
}

#[cfg(test)]
mod tests {
    use super::*;

    const GHOSTTY: &[u8] = b"\x1b[I\x1bP>|ghostty 1.4.0\x1b\\\x1b[?5u\x1b[?62;22;52c\x1b[?2026;2$y\x1b_Gi=31;OK\x1b\\\x1b[6;41;17t\x1b[?1016;2$y\x1b[?62;22;52c";

    fn cases() -> Vec<(Vec<u8>, bool)> {
        let ghostty_hi = [GHOSTTY, b"hi"].concat();
        let raw: Vec<(&[u8], bool)> = vec![
            (b"abc", true),
            (b"abc\r", false),
            (b"ab\x7f\x7f", false),
            (b"ab\x03", false),
            (b"ab\x15", false),
            (b"\x1b[A", true),
            (b"\x1b[A\r", false),
            (b"\x1b[I\x1b[O", false),
            (b"\x1b[<0;10;5M\x1b[<0;10;5m", false),
            (b"\x1b[M abc", true),
            (b"\x1b[M   ", false),
            (b"\x1b[12;40R", false),
            (b"\x1b]11;rgb:0000/0000/0000\x1b\\", false),
            (b"\x1b]0;title\x07", false),
            (b"\x1bPq1\x1b\\", false),
            (b"\x1b[?1u", false),
            (b"\x1b[?62;4c\x1b[>0;1;2c", false),
            (b"\x1b[8;24;80t", false),
            (b"hi\x1b[13u", false),
            (b"hi\x1b[13;1u", false),
            (b"hi\x1b[27;1;13~", false),
            (b"hi\x1b[99;5u", false),
            (b"\x1b", false),
            (b"\x1b[200~text\x1b[201~", true),
            ("é".as_bytes(), true),
            ("é\x7f".as_bytes(), false),
            (b"abc\n", true),
            (b"\x1b[?2004;2$y", false),
            (b"\x1b[?1;2$y\x1b[1;2$y", false),
            (b"\t", true),
            (b"\x12", true),
            (b"\x16", true),
            (b"\x19", true),
            (b"\x1b]abc", true),
            (b"\x1b]abcxyz\r", false),
            (b"\x1bPabc\x03", false),
            (b"\x1b\r", true),
            (b"\x1bx", true),
            (b"\x1b[12", true),
            (b"\x1b[", true),
            (b"\x1b[M a", true),
            (GHOSTTY, false),
            (&ghostty_hi, true),
            (b"\x1b_Gi=31;OKhi", true),
            (b"\x1b_Gi=31;OK\rhi", true),
            (b"\x1b^pm\x1b\\\x1bXsos\x1b\\", false),
            // Alt+Enter (and Shift+Enter after /terminal-setup) and \ + Enter add a line
            (b"ab\x1b\r", true),
            (b"ab\\\r", true),
            (b"ab\\\x1b[13u", true),
            // Ctrl+U clears only the cursor's line of a draft with several lines
            (b"ab\ncd\x15", true),
            // cursor keys (Ctrl+A/B/E/F) and edit keys (Ctrl+K/W/D/T/_): unseen effect
            (b"abc\x01\x7f\x7f\x7f", true),
            (b"abc\x02\x7f\x7f\x7f", true),
            (b"abc\x17", true),
        ];
        raw.into_iter().map(|(b, w)| (b.to_vec(), w)).collect()
    }

    fn split_feed(input: &[u8]) -> Unsent {
        let mut u = Unsent::new();
        for b in input {
            u.feed(&[*b]);
        }
        u
    }

    /// The first prompt is the first Enter on a line not known to be blank (review r3 #1/#3):
    /// a line with unknown text (a paste, an arrow edit, a recalled history line), a slash
    /// command or an Alt+key leftover counts, so the bound is never later than the pod's real
    /// first prompt. A blank Enter, keys with no Enter, a `\`-continued line, terminal replies,
    /// focus and mouse reports do not.
    #[test]
    fn first_prompt_is_the_first_enter_on_a_line_not_known_blank() {
        let mut u = Unsent::new();
        for (input, prompted) in [
            (GHOSTTY, false),
            (b"\x1b[I\x1b[O".as_slice(), false),
            (b"\x1b[<0;10;5M\x1b[<0;10;5m".as_slice(), false),
            (b"\x0c".as_slice(), false),
            (b"\x03".as_slice(), false),
            (b"\x7f".as_slice(), false),
            (b"a\x7f".as_slice(), false),
            (b"\r".as_slice(), false),
            (b"draft\x15".as_slice(), false),
            (b"   \r".as_slice(), false),
            (b"\x1b\x7f\r".as_slice(), false),
            (b"line one\\\r".as_slice(), false),
            (b"\x03".as_slice(), false),
            (b"/help\r".as_slice(), true),
            (b"\x1b[A\r".as_slice(), true),
            (b"\x1b[200~fix bug\x1b[201~\r".as_slice(), true),
            (b"fix bg\x1b[Du\r".as_slice(), true),
            (b"\x1bx\r".as_slice(), true),
            (b"h".as_slice(), false),
            (b"\r".as_slice(), true),
            (b"fix it\x1b[13u".as_slice(), true),
            (b"".as_slice(), false),
        ] {
            u.feed(input);
            assert_eq!(u.take_prompted(), prompted, "{input:?}");
        }
        let mut split = split_feed(GHOSTTY);
        assert!(!split.take_prompted(), "split replies");
    }

    #[test]
    fn ghostty_replies_send_nothing() {
        let mut whole = Unsent::new();
        whole.feed(GHOSTTY);
        let mut split = split_feed(GHOSTTY);
        assert!(!whole.pending(), "whole: pending");
        assert!(whole.take_sent().is_empty(), "whole: sent lines");
        assert!(!split.pending(), "split: pending");
        assert!(split.take_sent().is_empty(), "split: sent lines");
    }

    #[test]
    fn pending_table() {
        for (input, want) in cases() {
            let mut u = Unsent::new();
            u.feed(&input);
            assert_eq!(u.pending(), want, "{:?}", String::from_utf8_lossy(&input));
        }
    }

    #[test]
    fn pending_table_split_feeds() {
        for (input, want) in cases() {
            let u = split_feed(&input);
            assert_eq!(
                u.pending(),
                want,
                "split {:?}",
                String::from_utf8_lossy(&input)
            );
        }
    }

    #[test]
    fn reset_clears_pending() {
        let mut u = Unsent::new();
        u.feed(b"abc\x1b[A");
        u.reset();
        assert!(!u.pending(), "pending after reset");
    }

    #[test]
    fn sent_lines() {
        let cases: Vec<(&str, Vec<&str>)> = vec![
            ("/loop 5m check\r", vec!["/loop 5m check"]),
            ("ab\x7fc\r", vec!["ac"]),
            ("\x1b[Ax\r", vec![""]),
            ("abc\x03", vec![]),
            ("abc\x15", vec![]),
            ("hi\x1b[13u", vec!["hi"]),
            ("a\rb\r", vec!["a", "b"]),
            ("é\x7fx\r", vec!["x"]),
            ("\x1b/loop 5m x\r", vec!["/loop 5m x"]),
            ("ab\ncd\r", vec!["ab\ncd"]),
            ("\x1b]ab\rx\r", vec!["", "x"]),
            ("a\tb\r", vec![""]),
            ("\x1b[?1;2$y/x\r", vec!["/x"]),
            ("\x1b[I/loop\x1b[O\r", vec!["/loop"]),
            ("ab\\\rcd\r", vec!["ab\ncd"]),
            ("ab\x1b\rcd\r", vec!["ab\ncd"]),
        ];
        for (input, want) in cases {
            let mut u = Unsent::new();
            u.feed(input.as_bytes());
            assert_eq!(u.take_sent(), want, "{input:?}");
            assert!(u.take_sent().is_empty(), "{input:?}: second take_sent");
            let mut s = split_feed(input.as_bytes());
            assert_eq!(s.take_sent(), want, "split {input:?}");
        }
    }

    #[test]
    fn line_is_bounded() {
        let mut u = Unsent::new();
        u.feed(&vec![b'a'; 100_000]);
        assert!(u.line.len() <= MAX_LINE, "line grew to {}", u.line.len());
        u.feed(b"\r");
        let sent = u.take_sent();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].len(), MAX_LINE);
    }

    #[test]
    fn osc_swallow_is_capped() {
        let mut u = Unsent::new();
        u.feed(b"\x1b]abc");
        u.feed(b"xyz");
        assert!(u.pending(), "typing after open OSC must be pending");
        u.feed(&[0u8; 600]);
        u.feed(b"\x1b[A");
        u.reset();
        u.feed(b"\x1b]");
        let mut long = vec![0u8; 600];
        long.push(b'q');
        u.feed(&long);
        u.feed(b"\r");
        assert_eq!(
            u.take_sent().len(),
            1,
            "enter after capped OSC not recorded"
        );
    }

    #[test]
    fn esc_then_type_split() {
        let mut u = Unsent::new();
        u.feed(b"\x1b");
        u.feed(b"/loop 5m x\r");
        assert_eq!(u.take_sent(), vec!["/loop 5m x"]);
    }

    /// An edited line (arrows, Tab) is not known exactly, but one that still starts like
    /// `/loop` or `/schedule` may start a loop, so the pod must not freeze it away.
    #[test]
    fn edited_schedule_lines_are_flagged() {
        let cases: Vec<(&[u8], bool)> = vec![
            (b"/loop 5m x\x1b[D\x1b[Cy\r", true),
            (b"/lo\t 5m check\r", true),
            (b"/sch\t daily\r", true),
            (b"hello\x1b[Dx\r", false),
            (b"/status\x1b[D\r", false),
            (b"/loop 5m x\r", false), // exact: take_sent reports it
        ];
        for (input, want) in cases {
            let mut u = Unsent::new();
            u.feed(input);
            assert_eq!(
                u.take_maybe_schedule(),
                want,
                "{:?}",
                String::from_utf8_lossy(input)
            );
            assert!(!u.take_maybe_schedule(), "second take");
            let mut s = split_feed(input);
            assert_eq!(
                s.take_maybe_schedule(),
                want,
                "split {:?}",
                String::from_utf8_lossy(input)
            );
        }
    }

    /// A thaw resets the tracker; a lone Esc before the freeze must not eat the first key.
    #[test]
    fn reset_returns_to_ground() {
        let mut u = Unsent::new();
        u.feed(b"\x1b");
        u.reset();
        u.feed(b"[a\r");
        assert_eq!(u.take_sent(), vec!["[a"]);
    }
}
