//! Reading a pane's screen: is Claude's live input box empty? Losing typed text is the worst
//! failure, so anything this cannot parse counts as typed text.

/// How long the escape sequence at the start of `s` is: a CSI (`ESC [ ... final`) or an OSC
/// (`ESC ] ... BEL` or `ESC ] ... ESC \`). `None` if `s` does not start with one.
fn ansi_len(s: &[u8]) -> Option<usize> {
    match s {
        [0x1b, b'[', rest @ ..] => {
            let params = rest
                .iter()
                .take_while(|b| (0x30..=0x3f).contains(*b))
                .count();
            let inter = rest[params..]
                .iter()
                .take_while(|b| (0x20..=0x2f).contains(*b))
                .count();
            let end = params + inter;
            rest.get(end)
                .filter(|b| (0x40..=0x7e).contains(*b))
                .map(|_| 2 + end + 1)
        }
        [0x1b, b']', rest @ ..] => {
            let body = rest.iter().take_while(|&&b| b != 0x07 && b != 0x1b).count();
            match rest.get(body..)? {
                [0x07, ..] => Some(2 + body + 1),
                [0x1b, b'\\', ..] => Some(2 + body + 2),
                _ => None,
            }
        }
        _ => None,
    }
}

fn strip_ansi(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if let Some(n) = (b[i] == 0x1b).then(|| ansi_len(&b[i..])).flatten() {
            i += n;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    // Only whole escape sequences (ASCII) were cut, so the rest is still UTF-8.
    String::from_utf8_lossy(&out).into_owned()
}

/// Whether text is drawn faint (SGR 2).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ink {
    Normal,
    Faint,
}

/// Which kind of line is judged.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Line {
    /// The line with the `❯`.
    Prompt,
    /// A line below it, inside the box: judged whole.
    Continuation,
}

/// Applies one SGR parameter list. `Err` holds the state so far when a parameter cannot be read.
fn sgr_ink(params: &str, mut ink: Ink) -> Result<Ink, Ink> {
    let f: Vec<&str> = params.split(';').collect();
    let mut i = 0;
    while i < f.len() {
        let Ok(n) = (if f[i].is_empty() { "0" } else { f[i] }).parse::<i64>() else {
            return Err(ink);
        };
        match n {
            0 | 22 => ink = Ink::Normal,
            2 => ink = Ink::Faint,
            // extended colour: skip its arguments (38;5;n or 38;2;r;g;b)
            38 | 48 | 58 => i += if f.get(i + 1) == Some(&"5") { 2 } else { 4 },
            _ => {}
        }
        i += 1;
    }
    Ok(ink)
}

/// After the first `❯` of a raw (coloured) line, every visible character is whitespace
/// (U+00A0 too) or drawn faint (Claude's suggested next prompt). A box edge (`│` or `|`) is
/// allowed only as the last visible character. Anything unparseable counts as typed text. A
/// continuation line is judged whole, and a box edge may also open it.
fn empty_after_prompt(raw: &str, line: Line) -> bool {
    let (mut ink, mut seen, mut edge, mut started) =
        (Ink::Normal, line == Line::Continuation, false, false);
    let mut i = 0;
    while i < raw.len() {
        if raw.as_bytes()[i] == 0x1b {
            let Some(n) = ansi_len(&raw.as_bytes()[i..]) else {
                return !seen; // unknown escape: typed if after the prompt
            };
            let seq = &raw[i..i + n];
            i += n;
            if let Some(params) = seq.strip_prefix("\x1b[").and_then(|s| s.strip_suffix('m')) {
                match sgr_ink(params, ink) {
                    Ok(now) => ink = now,
                    Err(now) => {
                        ink = now;
                        if seen {
                            return false;
                        }
                    }
                }
            }
            continue;
        }
        let Some(r) = raw[i..].chars().next() else {
            break;
        };
        i += r.len_utf8();
        match r {
            _ if !seen => seen = r == '❯',
            _ if r.is_whitespace() => {}
            _ if edge => return false, // something visible follows the edge: it was text
            _ if ink == Ink::Faint => started = true,
            '│' | '|' => {
                if line == Line::Prompt || started {
                    edge = true;
                }
                started = true;
            }
            _ => return false,
        }
    }
    seen
}

fn is_border(l: &str) -> bool {
    l.trim().starts_with("───")
}

/// A prompt line: optional box edge, then `❯`, with only ASCII white space around the edge.
fn any_prompt(l: &str) -> bool {
    let ws = |c: char| matches!(c, ' ' | '\t' | '\n' | '\x0c' | '\r');
    let rest = l.trim_start_matches(ws);
    let rest = rest.strip_prefix(['│', '|']).unwrap_or(rest);
    rest.trim_start_matches(ws).starts_with('❯')
}

/// Judges only the live input box: the last prompt line, inside the last pair of border lines
/// when there are two. Scrollback prompt lines (past messages) are ignored. A permission
/// dialog (`❯ 1. Yes`) makes the last prompt line non-empty, so it skips.
pub(super) fn prompt_empty(screen: &str) -> bool {
    let raw: Vec<&str> = screen.split('\n').collect();
    let lines: Vec<String> = raw.iter().map(|l| strip_ansi(l)).collect();
    let borders: Vec<usize> = (0..lines.len()).filter(|&i| is_border(&lines[i])).collect();
    let (lo, hi) = match borders.as_slice() {
        [.., a, b] => (*a, *b),
        _ => (0, lines.len()),
    };
    for i in (lo..hi).rev() {
        if any_prompt(&lines[i]) {
            // Shift+Enter text sits on lines below the prompt line, inside the box.
            if raw[i + 1..hi]
                .iter()
                .any(|l| !empty_after_prompt(l, Line::Continuation))
            {
                return false;
            }
            return empty_after_prompt(raw[i], Line::Prompt);
        }
    }
    false
}
