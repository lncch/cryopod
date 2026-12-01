//! Go's `time.Time` JSON form (RFC 3339 with nanoseconds). The zero time means unset.

use std::fmt::Write as _;

use serde::{Deserialize, Deserializer, Serializer};
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

/// What Go writes for an unset `time.Time`.
const ZERO: &str = "0001-01-01T00:00:00Z";
/// Unix seconds of Go's zero time, 0001-01-01T00:00:00Z.
const ZERO_UNIX: i64 = -62_135_596_800;

pub(crate) fn parse(s: &str) -> Result<OffsetDateTime, time::error::Parse> {
    OffsetDateTime::parse(s, &Rfc3339)
}

/// Go's `RFC3339Nano`: the fraction has no trailing zeros and is left out when zero, and a zero
/// offset is `Z`.
pub(crate) fn format(t: OffsetDateTime) -> String {
    let mut s = format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        t.year(),
        u8::from(t.month()),
        t.day(),
        t.hour(),
        t.minute(),
        t.second()
    );
    let frac = format!("{:09}", t.nanosecond());
    let frac = frac.trim_end_matches('0');
    if !frac.is_empty() {
        s.push('.');
        s.push_str(frac);
    }
    let off = t.offset();
    if off.is_utc() {
        s.push('Z');
    } else {
        let sign = if off.is_negative() { '-' } else { '+' };
        let _ = write!(
            s,
            "{sign}{:02}:{:02}",
            off.whole_hours().unsigned_abs(),
            off.minutes_past_hour().unsigned_abs()
        );
    }
    s
}

#[expect(clippy::ref_option, reason = "the signature serde's `with` requires")]
pub(crate) fn serialize<S: Serializer>(
    t: &Option<OffsetDateTime>,
    s: S,
) -> Result<S::Ok, S::Error> {
    match t {
        Some(t) => s.serialize_str(&format(*t)),
        None => s.serialize_str(ZERO),
    }
}

pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<Option<OffsetDateTime>, D::Error> {
    let Some(s) = Option::<String>::deserialize(d)? else {
        return Ok(None);
    };
    let t = parse(&s).map_err(serde::de::Error::custom)?;
    // Go's IsZero compares the instant, so the zero time in any offset is unset too.
    Ok((t.unix_timestamp() != ZERO_UNIX || t.nanosecond() != 0).then_some(t))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn go_forms_round_trip() {
        for s in [
            "2026-12-01T01:59:24.562094+03:00",
            "2026-12-01T01:59:24.950945318+03:00",
            "2026-12-01T01:59:24Z",
            "2026-12-01T01:59:24.5Z",
            "2026-12-01T01:59:24-05:30",
        ] {
            let t = parse(s).expect(s);
            assert_eq!(format(t), s);
        }
    }

    #[test]
    fn trailing_zeros_trimmed_and_zero_offset_is_z() {
        assert_eq!(
            format(parse("2026-12-01T01:59:24.100000000+00:00").expect("parse")),
            "2026-12-01T01:59:24.1Z"
        );
        assert_eq!(
            format(parse("2026-12-01T01:59:24.000000000Z").expect("parse")),
            "2026-12-01T01:59:24Z"
        );
    }

    #[derive(serde::Serialize, serde::Deserialize, Debug, PartialEq, Default)]
    #[serde(default)]
    struct W {
        #[serde(with = "super")]
        t: Option<time::OffsetDateTime>,
    }

    #[test]
    fn zero_time_is_unset() {
        let w: W = serde_json::from_str(r#"{"t":"0001-01-01T00:00:00Z"}"#).expect("parse");
        assert_eq!(w.t, None);
        assert_eq!(
            serde_json::to_string(&w).expect("json"),
            r#"{"t":"0001-01-01T00:00:00Z"}"#
        );
        // the same instant in another offset is also zero (Go's IsZero compares the instant)
        let w: W = serde_json::from_str(r#"{"t":"0001-01-01T03:00:00+03:00"}"#).expect("parse");
        assert_eq!(w.t, None);
    }

    #[test]
    fn null_and_missing_are_unset_and_bad_text_is_an_error() {
        assert_eq!(
            serde_json::from_str::<W>(r#"{"t":null}"#).expect("null").t,
            None
        );
        assert_eq!(serde_json::from_str::<W>("{}").expect("missing").t, None);
        assert!(serde_json::from_str::<W>(r#"{"t":"yesterday"}"#).is_err());
        assert!(serde_json::from_str::<W>(r#"{"t":1764500000.5}"#).is_err());
    }

    #[test]
    fn set_time_serializes_go_style() {
        let w = W {
            t: Some(parse("2026-12-01T01:59:24.950945318+03:00").expect("parse")),
        };
        assert_eq!(
            serde_json::to_string(&w).expect("json"),
            r#"{"t":"2026-12-01T01:59:24.950945318+03:00"}"#
        );
    }
}
