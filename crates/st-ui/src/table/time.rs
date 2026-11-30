//! Moments shown in the time zone of the computer.

use super::*;

/// A moment in a given time zone as people read it: `2026-11-06 1:45 PM`. A one-digit hour gets a figure space (as wide as
/// a digit) in front, so the minutes of a column of times line up.
pub fn format_time_in<Tz: chrono::TimeZone>(text: &str, tz: &Tz) -> Option<String>
where
    Tz::Offset: std::fmt::Display,
{
    Some(format_time(parse_utc(text)?.with_timezone(tz)))
}

pub(super) fn format_time<Tz: chrono::TimeZone>(d: chrono::DateTime<Tz>) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let hour = d.format("%-I").to_string();
    let pad = if hour.len() == 1 { "\u{2007}" } else { "" };
    format!("{} {pad}{hour}{}", d.format("%Y-%m-%d"), d.format(":%M %p"))
}

/// A moment in the time zone of the computer it is shown on; text that is not a moment is shown as it came.
pub fn local_time(text: &str) -> String {
    format_time_in(text, &chrono::Local).unwrap_or_else(|| text.to_string())
}

pub fn local_seconds(at: i64) -> Option<String> {
    Some(format_time(chrono::DateTime::from_timestamp(at, 0)?.with_timezone(&chrono::Local)))
}
