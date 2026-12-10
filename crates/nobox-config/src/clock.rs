use std::{fmt::Write as _, time::Duration};

use jiff::{Timestamp, ZonedDateTime, fmt::strtime, tz::TimeZone};

use crate::{ConfigError, PanelConfig, PanelItem};

impl PanelConfig {
    pub(crate) fn validate_clock_format(&self) -> Result<(), ConfigError> {
        let epoch = Timestamp::UNIX_EPOCH.to_zoned_datetime(TimeZone::UTC);
        format_at(&self.clock_format, &epoch).map(|_| ())
    }

    /// Formats the local clock with the directives accepted in panel configuration.
    pub fn clock_text(&self) -> Result<String, ConfigError> {
        format_at(&self.clock_format, &ZonedDateTime::now())
    }

    /// Returns whether the configured clock format displays seconds or
    /// sub-second fields.
    #[must_use]
    pub fn clock_uses_seconds(&self) -> bool {
        clock_format_uses_seconds(&self.clock_format)
    }

    /// Returns the delay until the next clock boundary, or `None` when the
    /// clock is hidden.
    #[must_use]
    pub fn next_clock_update_delay(&self) -> Option<Duration> {
        if !self.show_clock || !self.items.contains(&PanelItem::Clock) {
            return None;
        }
        Some(next_clock_update_delay_at(
            &self.clock_format,
            &ZonedDateTime::now(),
        ))
    }
}

fn clock_format_uses_seconds(format: &str) -> bool {
    let mut rest = format;
    while let Some((_, directive)) = rest.split_once('%') {
        rest = directive;
        if let Some(token) = [
            ":::z", "::z", ":z", "#z", ".3f", ".6f", ".9f", ".f", "3f", "6f", "9f",
        ]
        .into_iter()
        .find(|token| rest.starts_with(token))
        {
            if matches!(token, ".3f" | ".6f" | ".9f" | ".f" | "3f" | "6f" | "9f") {
                return true;
            }
            rest = &rest[token.len()..];
            continue;
        }
        let mut chars = rest.chars();
        let Some(mut code) = chars.next() else {
            break;
        };
        if matches!(code, '-' | '_' | '0') {
            let Some(next) = chars.next() else {
                break;
            };
            code = next;
        }
        rest = chars.as_str();
        if matches!(code, 'f' | 's' | 'S' | 'T' | 'c' | 'r' | 'X' | '+') {
            return true;
        }
    }
    false
}

fn next_clock_update_delay_at(format: &str, time: &ZonedDateTime) -> Duration {
    const BOUNDARY_MARGIN_NS: u64 = 5_000_000;
    let nanos = u64::from(time.subsec_nanosecond().unsigned_abs().min(999_999_999));
    let remaining_ns = if clock_format_uses_seconds(format) {
        1_000_000_000_u64.saturating_sub(nanos)
    } else {
        let second = u64::try_from(time.second().clamp(0, 59)).unwrap_or(0);
        (60_u64.saturating_sub(second))
            .saturating_mul(1_000_000_000)
            .saturating_sub(nanos)
    };
    Duration::from_nanos(remaining_ns.saturating_add(BOUNDARY_MARGIN_NS))
}

fn fraction_format(nanos: u32) -> &'static str {
    if nanos == 0 {
        ""
    } else if nanos.is_multiple_of(1_000_000) {
        "%.3f"
    } else if nanos.is_multiple_of(1_000) {
        "%.6f"
    } else {
        "%.9f"
    }
}

fn minute_offset(output: &mut String, seconds: i32, separator: &str) {
    let sign = if seconds < 0 { '-' } else { '+' };
    let minutes = (seconds.unsigned_abs() + 30) / 60;
    write!(
        output,
        "{sign}{:02}{separator}{:02}",
        minutes / 60,
        minutes % 60
    )
    .unwrap();
}

fn format_at(format: &str, time: &ZonedDateTime) -> Result<String, ConfigError> {
    let invalid = || ConfigError::InvalidPanelClockFormat;
    if format.is_empty() || format.len() > 128 || format.contains(['\0', '\n', '\r']) {
        return Err(invalid());
    }
    // Preserve the clock directives and output used by existing configuration.
    let mut translated = String::with_capacity(format.len());
    let mut rest = format;
    let nanos = time.subsec_nanosecond().unsigned_abs();
    while let Some((literal, directive)) = rest.split_once('%') {
        translated.push_str(literal);
        rest = directive;
        if let Some(token) = [
            ":::z", "::z", ":z", "#z", ".3f", ".6f", ".9f", ".f", "3f", "6f", "9f",
        ]
        .into_iter()
        .find(|token| rest.starts_with(token))
        {
            rest = &rest[token.len()..];
            match token {
                ":::z" => {
                    let seconds = time.offset().seconds();
                    let sign = if seconds < 0 { '-' } else { '+' };
                    write!(translated, "{sign}{:02}", seconds.unsigned_abs() / 3600).unwrap();
                }
                "#z" => minute_offset(&mut translated, time.offset().seconds(), ""),
                ":z" => minute_offset(&mut translated, time.offset().seconds(), ":"),
                ".f" => translated.push_str(fraction_format(nanos)),
                _ => {
                    translated.push('%');
                    translated.push_str(token);
                }
            }
            continue;
        }
        let mut chars = rest.chars();
        let mut code = chars.next().ok_or_else(invalid)?;
        let padding = matches!(code, '-' | '_' | '0').then_some(code);
        if padding.is_some() {
            code = chars.next().ok_or_else(invalid)?;
            if !"CGHIMSUVWYdefgjklmqsuwy".contains(code) {
                return Err(invalid());
            }
        }
        rest = chars.as_str();
        match (code, padding) {
            ('f', Some('-')) => write!(translated, "{nanos}").unwrap(),
            ('f', Some('_')) => write!(translated, "{nanos:9}").unwrap(),
            ('f', _) => translated.push_str("%9f"),
            ('s', pad) => {
                let seconds = time.timestamp().as_nanosecond().div_euclid(1_000_000_000);
                match pad {
                    Some('0') => write!(translated, "{seconds:09}"),
                    Some('_') => write!(translated, "{seconds:9}"),
                    _ => write!(translated, "{seconds}"),
                }
                .unwrap();
            }
            ('z', _) => minute_offset(&mut translated, time.offset().seconds(), ""),
            ('Z', _) => translated.push_str("%:z"),
            ('v', _) => translated.push_str("%e-%b-%Y"),
            ('c', _) => translated.push_str("%a %b %e %T %Y"),
            ('r', _) => translated.push_str("%I:%M:%S %p"),
            ('x', _) => translated.push_str("%m/%d/%y"),
            ('X', _) => translated.push_str("%T"),
            ('+', _) => {
                translated.push_str("%FT%T");
                translated.push_str(fraction_format(nanos));
                minute_offset(&mut translated, time.offset().seconds(), ":");
            }
            _ if "ABCDFGHIMPRSTUVWYabdeghjklmnpqstuwyz%".contains(code) => {
                translated.push('%');
                if let Some(pad) = padding {
                    translated.push(pad);
                }
                translated.push(code);
            }
            _ => return Err(invalid()),
        }
    }
    translated.push_str(rest);
    strtime::format(translated, time).map_err(|_| invalid())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_both_occurrences_of_the_oslo_autumn_hour() {
        for (offset, short) in [("+02:00", "+02"), ("+01:00", "+01")] {
            let time = format!("2026-10-25T02:30:45.120{offset}[Europe/Oslo]")
                .parse()
                .unwrap();
            assert_eq!(
                format_at("%a %H:%M %Z %:::z", &time).unwrap(),
                format!("Sun 02:30 {offset} {short}")
            );
            assert_eq!(
                format_at("%+", &time).unwrap(),
                format!("2026-10-25T02:30:45.120{offset}")
            );
            assert_eq!(
                format_at("%v %x %r %% %.f %3f %f", &time).unwrap(),
                "25-Oct-2026 10/25/26 02:30:45 AM % .120 120 120000000"
            );
        }
    }

    #[test]
    fn formats_fractional_seconds_before_the_unix_epoch() {
        let time = "1969-12-31T23:59:59.999999999Z[UTC]".parse().unwrap();
        assert_eq!(
            format_at("%s %0s %9f", &time).unwrap(),
            "-1 -00000001 999999999"
        );
    }

    #[test]
    fn rejects_unknown_directives_and_incomplete_modifiers() {
        let time = ZonedDateTime::now();
        for bad in ["%", "%Q", "%_A", "%:", "%2f", "%0", "%^B"] {
            assert!(format_at(bad, &time).is_err(), "{bad}");
        }
    }

    #[test]
    fn clock_granularity_distinguishes_minute_and_second_formats() {
        for minute_only in ["%a %H:%M", "%Y-%m-%d %R", "%%S %H:%M %:::z", "%v %x"] {
            assert!(!clock_format_uses_seconds(minute_only), "{minute_only}");
        }
        for with_seconds in [
            "%H:%M:%S", "%T", "%r", "%X", "%c", "%+", "%s", "%0S", "%.3f",
        ] {
            assert!(clock_format_uses_seconds(with_seconds), "{with_seconds}");
        }

        let time: ZonedDateTime = "2026-10-25T14:30:12.250+01:00[Europe/Oslo]"
            .parse()
            .unwrap();
        assert_eq!(
            next_clock_update_delay_at("%H:%M:%S", &time),
            Duration::from_millis(755)
        );
        assert_eq!(
            next_clock_update_delay_at("%a %H:%M", &time),
            Duration::from_millis(47_755)
        );
    }
}
