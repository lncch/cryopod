//! Windows Terminal's win32-input-mode key reports, rewritten to the plain bytes they stand for.
//!
//! The pod reads these only to track typed text. The agent still gets the raw bytes.
//! A report is `ESC [ Vk ; Sc ; Uc ; Kd ; Cs ; Rc _`: virtual key, scan code, UTF-16 unit,
//! key down (1) or up (0), control state, repeat count. Numbers are decimal; an empty one is 0.

/// A report repeats at most this many times here. shortcut: larger repeats are cut, upgrade
/// if a real key repeat ever goes above this.
const MAX_REPEAT: u32 = 1000;

/// What a lone surrogate, or a half pair, becomes.
const REPLACEMENT: char = '\u{FFFD}';

/// Rewrites every complete win32 key report in `b`. Key-ups and modifiers vanish, a key with a
/// character becomes that character, and a key this does not know stays as it was. Bytes that
/// are not a complete report pass through unchanged.
pub(super) fn to_legacy(b: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(b.len());
    // a high surrogate that waits for its low half
    let mut high = None;
    let mut i = 0;
    while i < b.len() {
        let Some((n, [vk, _, uc, kd, _, rc])) = report(&b[i..]) else {
            flush(&mut out, &mut high);
            out.push(b[i]);
            i += 1;
            continue;
        };
        let raw = &b[i..i + n];
        i += n;
        let repeat = rc.clamp(1, MAX_REPEAT);
        if kd == 0 {
            continue;
        }
        if uc == 0 {
            match no_char_key(vk) {
                Keyed::Drop => {}
                Keyed::Bytes(seq) => {
                    flush(&mut out, &mut high);
                    for _ in 0..repeat {
                        out.extend_from_slice(seq);
                    }
                }
                Keyed::Unknown => {
                    flush(&mut out, &mut high);
                    out.extend_from_slice(raw);
                }
            }
        } else if let Ok(unit) = u16::try_from(uc) {
            push_unit(&mut out, &mut high, unit, repeat);
        } else {
            flush(&mut out, &mut high);
            out.extend_from_slice(raw);
        }
    }
    flush(&mut out, &mut high);
    out
}

/// What a key with no character sends.
enum Keyed {
    Drop,
    Bytes(&'static [u8]),
    Unknown,
}

/// The legacy bytes for a virtual-key code with no character.
fn no_char_key(vk: u32) -> Keyed {
    match vk {
        // Shift, Ctrl, Alt, Caps Lock, the two Win keys and the menu key send nothing
        16 | 17 | 18 | 20 | 91 | 92 | 93 => Keyed::Drop,
        33 => Keyed::Bytes(b"\x1b[5~"),
        34 => Keyed::Bytes(b"\x1b[6~"),
        35 => Keyed::Bytes(b"\x1b[F"),
        36 => Keyed::Bytes(b"\x1b[H"),
        37 => Keyed::Bytes(b"\x1b[D"),
        38 => Keyed::Bytes(b"\x1b[A"),
        39 => Keyed::Bytes(b"\x1b[C"),
        40 => Keyed::Bytes(b"\x1b[B"),
        46 => Keyed::Bytes(b"\x1b[3~"),
        _ => Keyed::Unknown,
    }
}

/// The length and six fields of the complete report that starts `b`. `None` for anything else,
/// including a report cut off at the end of `b` and a field too big for a `u32`.
fn report(b: &[u8]) -> Option<(usize, [u32; 6])> {
    let body = b.strip_prefix(b"\x1b[")?;
    let end = body
        .iter()
        .position(|c| !(c.is_ascii_digit() || *c == b';'))?;
    if body[end] != b'_' {
        return None;
    }
    let fields = body[..end]
        .split(|c| *c == b';')
        .map(field)
        .collect::<Option<Vec<u32>>>()?;
    let fields: [u32; 6] = fields.try_into().ok()?;
    Some((end + 3, fields))
}

/// One decimal field; an empty one is 0.
fn field(p: &[u8]) -> Option<u32> {
    if p.is_empty() {
        return Some(0);
    }
    std::str::from_utf8(p).ok()?.parse().ok()
}

/// Adds one UTF-16 unit of a key's character, joining a high and a low half into one char.
fn push_unit(out: &mut Vec<u8>, high: &mut Option<u16>, unit: u16, repeat: u32) {
    if (0xD800..0xDC00).contains(&unit) {
        flush(out, high);
        // the repeat count of a high half is not used: the low half carries the char
        *high = Some(unit);
        return;
    }
    let low = (0xDC00..0xE000).contains(&unit);
    let c = match high.take() {
        Some(h) if low => {
            let code = 0x1_0000 + ((u32::from(h) - 0xD800) << 10) + (u32::from(unit) - 0xDC00);
            char::from_u32(code).unwrap_or(REPLACEMENT)
        }
        pending => {
            if pending.is_some() {
                push_char(out, REPLACEMENT, 1);
            }
            char::from_u32(u32::from(unit)).unwrap_or(REPLACEMENT)
        }
    };
    push_char(out, c, repeat);
}

/// Writes a waiting high half as the replacement character.
fn flush(out: &mut Vec<u8>, high: &mut Option<u16>) {
    if high.take().is_some() {
        push_char(out, REPLACEMENT, 1);
    }
}

fn push_char(out: &mut Vec<u8>, c: char, repeat: u32) {
    let mut buf = [0; 4];
    let bytes = c.encode_utf8(&mut buf).as_bytes();
    for _ in 0..repeat {
        out.extend_from_slice(bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pod::unsent::Unsent;

    /// `to_legacy` of `raw`, fed into a fresh tracker.
    fn typed(raw: &[u8]) -> Unsent {
        let mut u = Unsent::new();
        u.feed(&to_legacy(raw));
        u
    }

    #[test]
    fn letters_become_their_characters() {
        assert_eq!(to_legacy(b"\x1b[65;30;97;1;0;1_"), b"a", "a key down");
        assert_eq!(to_legacy(b"\x1b[66;48;98;1;0;1_"), b"b", "b key down");
    }

    #[test]
    fn backspace_and_esc_are_their_control_bytes() {
        assert_eq!(to_legacy(b"\x1b[8;14;8;1;0;1_"), b"\x08", "Backspace");
        assert_eq!(to_legacy(b"\x1b[27;1;27;1;0;1_"), b"\x1b", "Esc");
    }

    #[test]
    fn up_arrow_sent_as_three_chars_is_legacy_up() {
        let up = b"\x1b[0;0;27;1;0;1_\x1b[0;0;91;1;0;1_\x1b[0;0;65;1;0;1_";
        assert_eq!(to_legacy(up), b"\x1b[A", "ESC [ A typed as three chars");
    }

    #[test]
    fn up_arrow_by_virtual_key_is_legacy_up() {
        assert_eq!(to_legacy(b"\x1b[38;72;0;1;0;1_"), b"\x1b[A", "VK_UP");
    }

    #[test]
    fn key_up_is_dropped() {
        assert_eq!(to_legacy(b"\x1b[65;30;97;0;0;1_"), b"", "a key up");
    }

    #[test]
    fn modifiers_send_nothing() {
        assert_eq!(to_legacy(b"\x1b[16;42;0;1;0;1_"), b"", "Shift down");
    }

    #[test]
    fn unknown_key_stays_as_it_was() {
        let f1 = b"\x1b[112;59;0;1;0;1_";
        assert_eq!(to_legacy(f1), f1, "F1 is not in the table");
    }

    #[test]
    fn repeat_count_repeats_the_char() {
        assert_eq!(to_legacy(b"\x1b[65;30;97;1;0;3_"), b"aaa", "repeat 3");
        assert_eq!(
            to_legacy(b"\x1b[65;30;97;1;0;0_"),
            b"a",
            "repeat 0 counts as 1"
        );
    }

    #[test]
    fn surrogate_pair_joins_into_one_char() {
        // U+1F600 is D83D DE00 in UTF-16
        let pair = b"\x1b[0;0;55357;1;0;1_\x1b[0;0;56832;1;0;1_";
        assert_eq!(to_legacy(pair), "\u{1F600}".as_bytes(), "one emoji");
    }

    #[test]
    fn lone_high_surrogate_becomes_replacement() {
        assert_eq!(
            to_legacy(b"\x1b[0;0;55357;1;0;1_"),
            "\u{FFFD}".as_bytes(),
            "high half with no low half"
        );
    }

    #[test]
    fn partial_sequence_passes_through() {
        let cut = b"\x1b[65;30;97;1;0";
        assert_eq!(to_legacy(cut), cut, "no closing _ yet");
        let cut = b"x\x1b[65;30;97;1;";
        assert_eq!(to_legacy(cut), cut, "cut after a plain byte");
    }

    #[test]
    fn plain_bytes_pass_through_with_reports_between() {
        assert_eq!(
            to_legacy(b"x\x1b[65;30;97;1;0;1_y"),
            b"xay",
            "a report among plain bytes"
        );
        assert_eq!(to_legacy(b"hello"), b"hello", "plain text");
        assert_eq!(
            to_legacy(b"\x1b[A"),
            b"\x1b[A",
            "legacy up arrow is not a report"
        );
    }

    #[test]
    fn erasing_what_was_typed_clears_the_tracker() {
        // a, b, Backspace, Backspace, each with its key-up, as the terminal sends them
        let erased =
            b"\x1b[65;30;97;1;0;1_\x1b[65;30;97;0;0;1_\x1b[66;48;98;1;0;1_\x1b[66;48;98;0;0;1_\
            \x1b[8;14;8;1;0;1_\x1b[8;14;8;0;0;1_\x1b[8;14;8;1;0;1_\x1b[8;14;8;0;0;1_";
        assert!(
            !typed(erased).pending(),
            "a b Backspace Backspace leaves nothing unsent"
        );
    }

    #[test]
    fn typed_letters_are_pending() {
        let ab =
            b"\x1b[65;30;97;1;0;1_\x1b[65;30;97;0;0;1_\x1b[66;48;98;1;0;1_\x1b[66;48;98;0;0;1_";
        assert!(typed(ab).pending(), "a b is unsent text");
    }
}
