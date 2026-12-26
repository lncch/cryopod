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

/// A draft put aside with Ctrl+S.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stash {
    Empty,
    /// The agent still holds it.
    Held,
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
    /// The last byte typed past `MAX_LINE`, where `line` stops recording.
    over: Option<u8>,
    stash: Stash,
    /// The last ground byte: Ctrl+X starts a two-key command.
    prev: u8,
    sent: Vec<String>,
    /// An edited line that still started like `/loop` or `/schedule` was submitted.
    maybe_schedule: bool,
    state: State,
    /// CSI parameter bytes.
    params: Vec<u8>,
    /// Mouse bytes left.
    skip: usize,
    /// Keys pressed since the last `take_keyed`.
    keys: usize,
    /// Enters and unknown sequences that may have sent a prompt since the last `take_may_send`.
    gate: usize,
    /// Keys fed since the last reset or submit; zero: the line is pristine.
    line_keys: usize,
}

impl Unsent {
    pub(crate) fn new() -> Unsent {
        Unsent {
            count: 0,
            dirty: false,
            line_dirty: false,
            str_len: 0,
            line: Vec::new(),
            over: None,
            stash: Stash::Empty,
            prev: 0,
            sent: Vec::new(),
            maybe_schedule: false,
            state: State::Ground,
            params: Vec::new(),
            skip: 0,
            keys: 0,
            gate: 0,
            line_keys: 0,
        }
    }

    /// An open string counts as pending: a real Alt+] swallows later typing.
    /// So does an open CSI or mouse report: `ESC [ 1 2` may be typed text the parser holds.
    pub(crate) fn pending(&self) -> bool {
        self.count > 0
            || self.dirty
            || self.stash == Stash::Held
            || matches!(
                self.state,
                State::Str | State::StrEsc | State::Csi | State::Mouse
            )
    }

    /// Clears the typed-text state and the parser. Lines already submitted stay in
    /// `take_sent`. A thaw calls it, so an Esc left open before a freeze cannot eat the first
    /// key after it.
    pub(crate) fn reset(&mut self) {
        self.stash = Stash::Empty;
        self.prev = 0;
        self.clear();
    }

    /// The prompt is empty now; a stashed draft is not in it and stays.
    fn clear(&mut self) {
        self.count = 0;
        self.dirty = false;
        self.line_dirty = false;
        self.line.clear();
        self.over = None;
        self.prev = 0;
        self.state = State::Ground;
        self.params.clear();
        self.skip = 0;
        self.str_len = 0;
        self.line_keys = 0;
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

    /// Whether a key was pressed since the last call: any byte outside a terminal reply, a
    /// focus report or a mouse report. No prompt can be sent before one. Reset does not clear it.
    pub(crate) fn take_keyed(&mut self) -> bool {
        std::mem::take(&mut self.keys) > 0
    }

    /// Whether a prompt may have been sent since the last call: an Enter on a line that was not
    /// pristine (a key fed since the last reset or submit, in any parser state), or a sequence
    /// the tracker does not know (a Kitty or keypad Enter among them). This does not judge the
    /// line's text, so it errs to "maybe". Reset does not clear it.
    pub(crate) fn take_may_send(&mut self) -> bool {
        std::mem::take(&mut self.gate) > 0
    }

    /// A key was fed.
    fn key(&mut self) {
        self.keys = self.keys.saturating_add(1);
        self.line_keys = self.line_keys.saturating_add(1);
    }

    fn unknown(&mut self) {
        self.key();
        self.gate = self.gate.saturating_add(1);
        self.dirty = true;
        self.line_dirty = true;
        self.prev = 0;
    }

    /// Every Enter key, raw or as a Kitty or modifyOtherKeys sequence: it may send a prompt
    /// unless the line is pristine, whatever the tracker makes of the line.
    fn enter_key(&mut self) {
        self.gate_unless_pristine();
        self.key();
        self.enter();
    }

    /// The one gate rule: an Enter on a line with any key fed since the last reset or submit.
    fn gate_unless_pristine(&mut self) {
        if self.line_keys > 0 {
            self.gate = self.gate.saturating_add(1);
        }
    }

    fn enter(&mut self) {
        // `\` then Enter adds a line in the prompt (Claude Code); it sends nothing.
        if self.over == Some(b'\\') {
            self.over = Some(b'\n');
            return;
        }
        if self.over.is_none() && self.line.last() == Some(&b'\\') {
            self.line.pop();
            self.add(b'\n');
            return;
        }
        // The Enter may only take the highlighted file or emoji; the next one sends. A line that
        // was sent anyway stays pending until then, the safe side.
        if self.over.is_none() && ends_in_completion(&self.line) {
            self.maybe_schedule |= looks_like_schedule(&self.line);
            self.line.clear();
            self.dirty = true;
            self.line_dirty = true;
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
        let had_text = self.count > 0 || self.dirty;
        self.sent.push(line);
        self.clear();
        if had_text && std::mem::replace(&mut self.stash, Stash::Empty) == Stash::Held {
            // the agent puts the stashed draft back after a send
            self.dirty = true;
            self.line_dirty = true;
        }
    }

    /// A line break typed into the prompt (Alt+Enter, Ctrl+J): text stays unsent.
    fn newline(&mut self) {
        self.count += 1;
        self.add(b'\n');
    }

    fn backspace(&mut self) {
        self.count = self.count.saturating_sub(1);
        if self.over.is_some() {
            // the byte before it was not recorded; keep the prefix in `line` intact
            self.over = Some(0);
            if self.count == 0 && !self.dirty {
                self.over = None;
                self.line.clear();
            }
            return;
        }
        let n = self.line.len();
        // Drop the last UTF-8 character; bytes that are not one are dropped singly.
        let size = (1..=n.min(4))
            .find(|&k| std::str::from_utf8(&self.line[n - k..]).is_ok())
            .unwrap_or(1.min(n));
        self.line.truncate(n - size);
    }

    pub(crate) fn feed(&mut self, bytes: &[u8]) {
        for &c in bytes {
            // An Enter byte while a sequence is open (Alt+Enter, inside a string) is never on a
            // pristine line; in the ground state `ground` judges it.
            if matches!(c, b'\r' | b'\n') && !matches!(self.state, State::Ground | State::Mouse) {
                self.gate = self.gate.saturating_add(1);
            }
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
                self.prev = 0;
                self.newline();
            }
            0x1b => {}
            _ => {
                self.state = State::Ground;
                self.prev = 0;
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
        // ESC starts a sequence (a reply, a Kitty key, or bare Esc); do not overwrite `prev`
        // until the sequence turns out to be a key.
        if c == 0x1b {
            self.state = State::Esc;
            return;
        }
        let after_ctrl_x = std::mem::replace(&mut self.prev, c) == 0x18;
        match c {
            b'\r' => return self.enter_key(),
            // Ctrl+J: a line break in the prompt, judged like an Enter for the gate
            b'\n' => self.gate_unless_pristine(),
            _ => {}
        }
        // outside an escape sequence every byte is a key (replies all start with ESC)
        self.key();
        match c {
            0x03 => self.clear(),
            // Ctrl+S puts the draft aside, or back into an empty prompt. After Ctrl+X it is
            // another command.
            0x13 if !after_ctrl_x && (self.count > 0 || self.dirty) => {
                self.clear();
                self.stash = Stash::Held;
            }
            0x13 if !after_ctrl_x && self.stash == Stash::Held => {
                self.stash = Stash::Empty;
                self.unknown();
            }
            // Ctrl+U clears the cursor's line only: the whole draft just when it is one known
            // line with the cursor at its end.
            0x15 if !self.dirty
                && self.over.is_none()
                && !self.line.contains(&b'\n')
                && self.line.len() < MAX_LINE =>
            {
                self.clear();
            }
            0x7f | 0x08 => self.backspace(),
            // Tab, history, paste, yank, external editor (Ctrl+G): unseen text. Cursor keys (Ctrl+A/B/E/F/P/N), edit
            // keys (Ctrl+D/K/T/W/_) and the other Ctrl+U: the text and cursor are not known.
            0x07 | 0x09 | 0x12 | 0x16 | 0x19 | 0x01 | 0x02 | 0x04 | 0x05 | 0x06 | 0x0b | 0x0e
            | 0x10 | 0x14 | 0x15 | 0x17 | 0x1f => self.unknown(),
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
        if self.over.is_none() && self.line.len() < MAX_LINE {
            self.line.push(c);
        } else {
            self.over = Some(c);
        }
    }

    fn csi(&mut self, final_byte: u8) {
        self.state = State::Ground;
        let p = self.params.as_slice();
        let first = p.first().copied();
        // Kitty key release (`code ; mods:3`, any final byte): nothing was typed
        if p.split(|&c| c == b';')
            .nth(1)
            .is_some_and(|m| m.ends_with(b":3"))
        {
            return;
        }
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
                b"13" | b"13;1" => self.enter_key(),
                b"99;5" => self.clear(),
                // Kitty Esc (Claude Code turns the protocol on): a key that types nothing, like
                // a bare ESC
                b"27" | b"27;1" => {
                    self.prev = 0;
                    self.key();
                }
                _ if first == Some(b'?') => {}
                _ => match kitty_ctrl(p) {
                    Some(byte) => self.ground(byte),
                    None => self.unknown(),
                },
            },
            b'~' => {
                if p == b"27;1;13" {
                    self.enter_key();
                } else {
                    self.unknown();
                }
            }
            // DSR replies with `?` (the color scheme, `CSI ? 997 ; 1 n`): no key sends them
            b'n' if first == Some(b'?') => {}
            b'y' | b'I' | b'O' | b'R' | b't' | b'm' | b'c' => {}
            _ => self.unknown(),
        }
    }
}

/// Splits a stdin chunk into terminal replies and the rest, each in order. Replies are DA
/// (`CSI ? c`, `CSI > c`), CPR, DECRPM, window reports, Kitty flags (`CSI ? u`), focus reports
/// and OSC/DCS/APC strings. Keys and mouse reports are the rest. A reply split across chunks
/// is not seen as one.
pub(crate) fn split_replies(b: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let (mut replies, mut rest) = (Vec::new(), Vec::new());
    let mut i = 0;
    while i < b.len() {
        if let Some(n) = reply_len(&b[i..]) {
            replies.extend_from_slice(&b[i..i + n]);
            i += n;
        } else {
            rest.push(b[i]);
            i += 1;
        }
    }
    (replies, rest)
}

/// The length of the terminal reply that starts `b`, if one does.
fn reply_len(b: &[u8]) -> Option<usize> {
    match b {
        [0x1b, b'[', rest @ ..] => {
            let end = rest.iter().position(|c| !(0x20..=0x3f).contains(c))?;
            let p = &rest[..end];
            // DECXCPR (`CSI ? 6 n`) answers `CSI ? row ; col R`
            let n = p.strip_prefix(b"?").unwrap_or(p);
            let numbers = !n.is_empty() && n.iter().all(|c| c.is_ascii_digit() || *c == b';');
            let reply = match rest[end] {
                b'c' => matches!(p.first(), Some(b'?' | b'>')),
                b'R' | b't' => numbers,
                // DSR replies, like the color scheme report `CSI ? 997 ; 1 n` (VS Code)
                b'n' => p.first() == Some(&b'?') && numbers,
                b'y' => p.ends_with(b"$"),
                b'u' => p.first() == Some(&b'?'),
                // focus reports: the agent asked for them, like a reply
                b'I' | b'O' => p.is_empty(),
                _ => false,
            };
            reply.then_some(end + 3)
        }
        [0x1b, b']' | b'P' | b'_', rest @ ..] => {
            for (i, &c) in rest.iter().enumerate().take(MAX_STRING) {
                match c {
                    0x07 => return Some(i + 3),
                    0x1b => return (rest.get(i + 1) == Some(&b'\\')).then_some(i + 4),
                    // Enter, Ctrl+C and the like: typing, not a reply
                    0x00..=0x1f | 0x7f => return None,
                    _ => {}
                }
            }
            None
        }
        _ => None,
    }
}

/// The control byte a Kitty Ctrl+letter (`CSI code ; 5 u`) stands for, so it is judged like the
/// legacy key. Ctrl+J and Ctrl+M are left out: legacy reads them as a newline and an Enter.
fn kitty_ctrl(p: &[u8]) -> Option<u8> {
    let code: u8 = std::str::from_utf8(p.strip_suffix(b";5")?)
        .ok()?
        .parse()
        .ok()?;
    let byte = code & 0x1f;
    (code.is_ascii_lowercase() && !matches!(byte, b'\n' | b'\r')).then_some(byte)
}

/// Whether the last word looks like an open completion: `@file`, or `:` and two more letters (an
/// emoji name).
fn ends_in_completion(line: &[u8]) -> bool {
    let word = line
        .rsplit(u8::is_ascii_whitespace)
        .next()
        .unwrap_or_default();
    match word {
        [b'@', _, ..] => true,
        [b':', name @ ..] => name.len() >= 2 && name.iter().all(u8::is_ascii_alphabetic),
        _ => false,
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

    /// VS Code 1.149 (xterm.js 6.1): its replies at start, then one focus-in, which also
    /// reports the color scheme (`CSI ? 997 ; 1 n`, mode 2031).
    const VSCODE: &[u8] = b"\x1b[I\x1bP>|xterm.js(6.1.0-beta.337)\x1b\\\x1b[?0u\x1b[?1;2c\x1b[?2026;2$y\x1b[6;14;7t\x1b[?1016;2$y\x1b[?1;2c\x1b[O\x1b[I\x1b[6;14;7t\x1b[?1;2c\x1b[?997;1n";

    /// herdr 0.9.5 (libghostty, under Ghostty): its replies at Claude Code's start, recorded.
    const HERDR: &[u8] = b"\x1bP>|libghostty\x1b\\\x1b[?0u\x1b[?62;22c\x1b[?2026;2$y\x1b_Gi=31;OK\x1b\\\x1b[?1016;2$y\x1b[?62;22c";

    fn cases() -> Vec<(Vec<u8>, bool)> {
        let ghostty_hi = [GHOSTTY, b"hi"].concat();
        let vscode_hi = [VSCODE, b"hi"].concat();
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
            (VSCODE, false),
            (&vscode_hi, true),
            (b"\x1b[?997;2n", false),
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
            // herdr 0.9.5 (libghostty) with Claude Code's Kitty flags on: replies, then Esc
            (HERDR, false),
            (b"\x1b[27u", false),
            (b"\x1b[27;1u", false),
            (b"abc\x1b[27u", true),
            // Kitty Ctrl+letter is judged like the control byte it stands for
            (b"\x1b[111;5u", false),
            (b"\x1b[108;5u", false),
            (b"\x1b[116;5u", true),
            (b"abc\x1b[97;5u\x7f\x7f\x7f", true),
            (b"ab\x1b[117;5u", false),
            // Ctrl+M and Ctrl+J are not read as Enter or a newline: unknown, pending
            (b"\x1b[109;5u", true),
            (b"\x1b[106;5u", true),
            // Shift+Tab stays unknown, like the legacy `CSI Z`
            (b"\x1b[9;2u", true),
            (b"\x1b[Z", true),
        ];
        raw.into_iter().map(|(b, w)| (b.to_vec(), w)).collect()
    }

    /// An Enter that sends nothing must leave the draft pending, or a freeze loses it.
    #[test]
    fn a_draft_the_agent_still_holds_stays_pending() {
        let long = [&[b'a'; 300][..], b"\\\r"].concat();
        let long_bs = [&[b'a'; 257][..], b"\x7f\\\r"].concat();
        let cut = [&[b'a'; 300][..], b"\x15"].concat();
        let cases: Vec<(&[u8], bool)> = vec![
            // `\` + Enter past the recorded bytes is still a line break, even after a backspace
            (&long, true),
            (&long_bs, true),
            (&cut, true),
            // Ctrl+G and Ctrl+X Ctrl+E open an editor whose text lands in the prompt
            (b"\x07", true),
            (b"\x1b[103;5u", true),
            // Ctrl+S stashes a draft: it outlives empty Enters and the next send, not the one after
            (b"draft\x13", true),
            (b"draft\x13\r\r", true),
            (b"draft\x13quick question\r", true),
            (b"draft\x13quick question\rdraft\r", false),
            (b"\x13", false),
            // Ctrl+X Ctrl+S sends queued messages; it stashes nothing (legacy and Kitty, with release)
            (b"hi\x18\x13\r", false),
            (b"hi\x1b[120;5u\x1b[115;5u\r", false),
            (b"hi\x1b[120;5u\x1b[120;5:3u\x1b[115;5u\r", false),
            // Esc between Ctrl+X and Ctrl+S cancels the two-key chord, so Ctrl+S stashes
            (b"hi\x18\x1b[27u\x13\r", true),
            // Enter takes the highlighted file or emoji; the next one sends
            (b"look at @src/ma\r", true),
            (b"look at @src/ma\r\r", false),
            (b"nice :hea\r", true),
            (b"mail me@example.com\r", false),
            (b"at 10:30\r", false),
            (b"look at @src/main.rs now\r", false),
        ];
        for (input, want) in cases {
            let mut u = Unsent::new();
            u.feed(input);
            assert_eq!(u.pending(), want, "{:?}", String::from_utf8_lossy(input));
        }
        let mut u = Unsent::new();
        u.feed(b"draft\x13");
        u.reset();
        assert!(!u.pending(), "a thaw starts with an empty prompt");
    }

    fn split_feed(input: &[u8]) -> Unsent {
        let mut u = Unsent::new();
        for b in input {
            u.feed(&[*b]);
        }
        u
    }

    /// Review r4: the first key bounds when a prompt can have been sent (a reply, focus or mouse
    /// report is not a key), and a prompt may have been sent once the input held an Enter on a
    /// line that was not pristine (any key fed since the last reset or submit, in any parser
    /// state) or a sequence the tracker does not know (Kitty and keypad Enters among them).
    #[test]
    fn first_key_and_the_prompt_gate() {
        let long = [
            vec![b'a'; 255],
            b"\\".to_vec(),
            vec![b'b'; 44],
            b"\r".to_vec(),
        ]
        .concat();
        let cases: Vec<(&[u8], bool, bool)> = vec![
            (GHOSTTY, false, false),
            (VSCODE, false, false),
            (b"\x1b[I\x1b[O", false, false),
            (b"\x1b[<0;10;5M\x1b[<0;10;5m", false, false),
            (b"\x1b[M !!", false, false),
            (b"\x0c", true, false),
            (b"a\x7f", true, false),
            (b"\r", true, false),
            (b"draft\x15\r", true, false),
            (b"\x1bp\x7f\r", true, true),
            (b"\x1b \r", true, true),
            (b"\\\x1b[A\r", true, true),
            (b"\\\t\r", true, true),
            (&long, true, true),
            (b"fix C:\\\r", true, true),
            (b"\x1b[13;129u", true, true),
            (b"\x1bOM", true, true),
            (b"hi\r", true, true),
            // a pasted prompt: its text is unknown, the Enter still counts
            (b"\x1b[200~fix bug\x1b[201~\r", true, true),
            // review r5 #3: the Enters the tracker knows (Kitty, modifyOtherKeys) too
            (b"hi\x1b[13u", true, true),
            (b"hi\x1b[13;1u", true, true),
            (b"hi\x1b[27;1;13~", true, true),
            (b"fix C:\\\x1b[13u", true, true),
            (b"\x1b[13u", true, false),
            (b"\x1b[13;1u", true, false),
            (b"\x1b[27;1;13~", true, false),
            (HERDR, false, false),
            // Kitty Esc is a key, never a send
            (b"\x1b[27u", true, false),
            (b"\x1b[111;5u", true, false),
        ];
        for (input, keyed, gate) in cases {
            let mut u = Unsent::new();
            u.feed(input);
            assert_eq!(
                (u.take_keyed(), u.take_may_send()),
                (keyed, gate),
                "{:?}",
                String::from_utf8_lossy(input)
            );
            assert_eq!((u.take_keyed(), u.take_may_send()), (false, false), "taken");
        }
        let mut split = split_feed(GHOSTTY);
        assert_eq!((split.take_keyed(), split.take_may_send()), (false, false));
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

    /// Kitty flag 2 reports key releases (`CSI code ; mods:3 u`). A release types nothing.
    #[test]
    fn kitty_release_events_type_nothing() {
        for input in [
            &b"abc\x1b[99;5u\x1b[99;5:3u"[..],
            b"hi\r\x1b[105;1:3u",
            b"\x1b[13;1:3u",
            b"hi\r\x1b[1;1:3A",
            b"hi\r\x1b[3;1:3~",
            b"\x03\x1b[1;5:3D",
        ] {
            let mut u = Unsent::new();
            u.feed(input);
            assert!(!u.pending(), "{:?}", String::from_utf8_lossy(input));
        }
        let mut u = Unsent::new();
        u.feed(b"abc\x1b[100;1:3u");
        assert!(u.pending(), "a release must not clear typed text");
    }

    /// Terminal replies (DA, CPR, DECRPM, window reports, Kitty flags, focus reports, OSC, DCS
    /// and APC strings) pass a thawing agent's key queue; keys and mouse reports wait, in order.
    #[test]
    fn split_replies_table() {
        for (input, replies, rest) in [
            (&b"\x1b[?62;22c"[..], &b"\x1b[?62;22c"[..], &b""[..]),
            (
                b"\x1b[>1;10;0c\x1b[12;40R",
                b"\x1b[>1;10;0c\x1b[12;40R",
                b"",
            ),
            (
                b"\x1b[?2026;2$y\x1b[8;50;120t",
                b"\x1b[?2026;2$y\x1b[8;50;120t",
                b"",
            ),
            (
                b"\x1b]11;rgb:0/0/0\x07\x1bP>|kitty\x1b\\",
                b"\x1b]11;rgb:0/0/0\x07\x1bP>|kitty\x1b\\",
                b"",
            ),
            (GHOSTTY, GHOSTTY, b""),
            (&[GHOSTTY, b"hi"].concat(), GHOSTTY, b"hi"),
            (VSCODE, VSCODE, b""),
            (b"a\x1b[?1ub", b"\x1b[?1u", b"ab"),
            (b"\x1b[A\x1b[?1u", b"\x1b[?1u", b"\x1b[A"),
            (b"\x1b[<0;10;5M", b"", b"\x1b[<0;10;5M"),
            (b"\x1b[13u\x1b[105;1:3u", b"", b"\x1b[13u\x1b[105;1:3u"),
            // a control byte or a letter inside is typing, not a reply
            (b"\x1b[1\rt", b"", b"\x1b[1\rt"),
            (b"\x1b]x\ry\x07", b"", b"\x1b]x\ry\x07"),
            (b"\x1b[1;1:1R", b"", b"\x1b[1;1:1R"),
            // DECXCPR, the extended cursor report
            (
                b"\x1b[?12;40R\x1b[?12;40;1R",
                b"\x1b[?12;40R\x1b[?12;40;1R",
                b"",
            ),
            (b"\x1b]11;rgb", b"", b"\x1b]11;rgb"),
            (b"", b"", b""),
        ] {
            let (r, k) = split_replies(input);
            let show = String::from_utf8_lossy(input);
            assert_eq!((r.as_slice(), k.as_slice()), (replies, rest), "{show:?}");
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
