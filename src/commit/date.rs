//! Absolute dates in the spellings Git reads from its environment and from mail.
use jiff::civil;
use jiff::tz::TimeZone;

use crate::ZoneOffset;

/// Seconds from which Git reads a bare number as a timestamp, through the end of 2099.
const BARE_SECONDS: std::ops::RangeInclusive<i64> = 100_000_000..=LAST_SECOND;

/// 2099-12-31T23:59:59Z. Git refuses later calendar dates.
const LAST_SECOND: i64 = 4_102_444_799;

/// An instant and the zone offset it was written with.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Moment {
    pub(crate) seconds: i64,
    pub(crate) offset: ZoneOffset,
}

/// Why a date was refused.
#[derive(Debug)]
pub(crate) enum DateError {
    /// The spelling is unsupported, or Git would have to guess what it means.
    Syntax,
    /// The fields name no calendar date or time.
    Calendar(jiff::Error),
}

/// Reads Unix seconds, ISO 8601, mail and `git log` dates without consulting the clock.
///
/// A date without a zone is read in `local`, or refused when that is `None`.
pub(crate) fn parse(text: &str, local: Option<&TimeZone>) -> Result<Moment, DateError> {
    if !text.is_ascii() {
        return Err(DateError::Syntax);
    }
    if let Some(moment) = raw(text) {
        return Ok(moment);
    }
    let text = text.trim_matches(' ');
    if let Some(seconds) = text.strip_prefix('@') {
        return timestamp(seconds, local);
    }
    let first = text.split(' ').next().unwrap_or_default();
    if is_digits(first) && first.len() > 8 {
        return timestamp(text, local);
    }

    let written = Written::parse(text)?;
    let date = written.civil()?;
    let moment = match written.zone {
        Some(zone) => {
            let offset = offset(zone)?;
            let utc = instant(date, &TimeZone::UTC)?;
            Moment {
                seconds: utc.seconds - i64::from(offset.minutes()) * 60,
                offset,
            }
        }
        None => instant(date, local.ok_or(DateError::Syntax)?)?,
    };
    if !(0..=LAST_SECOND).contains(&moment.seconds) {
        return Err(DateError::Syntax);
    }
    Ok(moment)
}

/// Reads exactly `@SECONDS ±HHMM`, in which Git checks the range of neither number.
fn raw(text: &str) -> Option<Moment> {
    let (seconds, zone) = text.strip_prefix('@')?.split_once(' ')?;
    let (sign, digits) = signed(zone).ok()?;
    if digits.len() != 4 {
        return None;
    }
    let hhmm: i32 = number(digits).ok()?;
    Some(Moment {
        seconds: number(seconds).ok()?,
        offset: ZoneOffset::from_hhmm(sign * hhmm)?,
    })
}

/// Reads `SECONDS [±HHMM]`.
fn timestamp(text: &str, local: Option<&TimeZone>) -> Result<Moment, DateError> {
    let fields: Vec<_> = text.split(' ').filter(|field| !field.is_empty()).collect();
    let (seconds, zone) = match fields[..] {
        [seconds] => (seconds, None),
        [seconds, zone] => (seconds, Some(zone)),
        _ => return Err(DateError::Syntax),
    };
    let seconds = number(seconds)?;
    if !BARE_SECONDS.contains(&seconds) {
        return Err(DateError::Syntax);
    }

    let offset = match zone {
        Some(zone) => offset(zone)?,
        None => {
            let instant = jiff::Timestamp::from_second(seconds).map_err(DateError::Calendar)?;
            ZoneOffset::from_jiff(local.ok_or(DateError::Syntax)?.to_offset(instant))
        }
    };
    Ok(Moment { seconds, offset })
}

/// The fields of a calendar date as written.
struct Written<'a> {
    year: &'a str,
    month: i8,
    day: &'a str,
    time: &'a str,
    zone: Option<&'a str>,
}

impl<'a> Written<'a> {
    fn parse(text: &'a str) -> Result<Self, DateError> {
        let text = without_comment(text)?;
        let fields: Vec<_> = text.split(' ').filter(|field| !field.is_empty()).collect();
        let fields = match &fields[..] {
            [first, rest @ ..] if is_weekday(first) => rest,
            all => all,
        };

        match *fields {
            [date, ref rest @ ..] if date.contains('-') || is_compact(date) => {
                Self::iso(date, rest)
            }
            [day, month, year, time, ref zone @ ..] if is_digits(day) => Ok(Self {
                year,
                month: month_number(month)?,
                day,
                time,
                zone: at_most_one(zone)?,
            }),
            [month, day, time, year, ref zone @ ..] => Ok(Self {
                year,
                month: month_number(month)?,
                day,
                time,
                zone: at_most_one(zone)?,
            }),
            _ => Err(DateError::Syntax),
        }
    }

    /// Reads `YYYY-MM-DD`, then a time joined by `T` or a space, then a joined or separate zone.
    /// The compact `YYYYMMDDTHHMMSS` is read too.
    fn iso(first: &'a str, rest: &[&'a str]) -> Result<Self, DateError> {
        let (date, time, rest) = match (first.split_once(['T', 't']), rest) {
            (Some((date, time)), rest) => (date, time, rest),
            (None, [time, rest @ ..]) => (first, *time, rest),
            (None, []) => return Err(DateError::Syntax),
        };
        let (time, zone) = match (time.find(['+', '-', 'Z', 'z']), rest) {
            (Some(at), []) => (&time[..at], Some(&time[at..])),
            (Some(_), _) => return Err(DateError::Syntax),
            (None, rest) => (time, at_most_one(rest)?),
        };
        let time = without_fraction(time)?;

        if is_compact(first) {
            return Ok(Self {
                year: &date[..4],
                month: number(&date[4..6])?,
                day: &date[6..],
                time,
                zone,
            });
        }
        let mut parts = date.split('-');
        let (Some(year), Some(month), Some(day), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(DateError::Syntax);
        };
        if month.len() != 2 || day.len() != 2 {
            return Err(DateError::Syntax);
        }
        Ok(Self {
            year,
            month: number(month)?,
            day,
            time,
            zone,
        })
    }

    fn civil(&self) -> Result<civil::DateTime, DateError> {
        let (hour, minute, second) = clock(self.time)?;
        if self.year.len() != 4
            || !(1..=2).contains(&self.day.len())
            || [hour, minute, second].iter().any(|part| part.len() != 2)
        {
            return Err(DateError::Syntax);
        }

        let year: i16 = number(self.year)?;
        if !(1970..=2099).contains(&year) {
            return Err(DateError::Syntax);
        }
        let second: i8 = number(second)?;
        if second > 59 {
            return Err(DateError::Syntax);
        }
        let date =
            civil::Date::new(year, self.month, number(self.day)?).map_err(DateError::Calendar)?;
        let time = civil::Time::new(number(hour)?, number(minute)?, second, 0)
            .map_err(DateError::Calendar)?;
        Ok(date.to_datetime(time))
    }
}

/// Splits `HH:MM`, `HH:MM:SS` or `HHMMSS`.
fn clock(time: &str) -> Result<(&str, &str, &str), DateError> {
    if time.len() == 6 && is_digits(time) {
        return Ok((&time[..2], &time[2..4], &time[4..]));
    }
    let mut parts = time.split(':');
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(hour), Some(minute), second, None) => Ok((hour, minute, second.unwrap_or("00"))),
        _ => Err(DateError::Syntax),
    }
}

/// Drops the fraction of a second, which Git ignores.
///
/// After a comma, Git can take four, six or eight digits for a year, an offset, a time or a date.
fn without_fraction(time: &str) -> Result<&str, DateError> {
    let Some(at) = time.find(['.', ',']) else {
        return Ok(time);
    };
    let (whole, fraction) = (&time[..at], &time[at + 1..]);
    let misread = time[at..].starts_with(',') && matches!(fraction.len(), 4 | 6 | 8);
    if whole.len() < 6 || !is_digits(fraction) || misread {
        return Err(DateError::Syntax);
    }
    Ok(whole)
}

/// Whether `field` starts with `YYYYMMDDT`.
fn is_compact(field: &str) -> bool {
    field
        .split_once(['T', 't'])
        .is_some_and(|(date, _)| date.len() == 8 && is_digits(date))
}

/// Resolves a local time, refusing one that a clock change skips or repeats.
fn instant(date: civil::DateTime, zone: &TimeZone) -> Result<Moment, DateError> {
    let zoned = zone
        .to_ambiguous_zoned(date)
        .unambiguous()
        .map_err(DateError::Calendar)?;
    // Git counts back by the offset it records, even where the zone's own offset has seconds.
    let offset = ZoneOffset::from_jiff(zoned.offset());
    let written = zoned.timestamp().as_second() + i64::from(zoned.offset().seconds());
    Ok(Moment {
        seconds: written - i64::from(offset.minutes()) * 60,
        offset,
    })
}

/// Removes a zone name such as `(PDT)`, which Git ignores after a zone.
///
/// Git still reads a month or `AM`/`PM` inside the comment, so those words are refused.
fn without_comment(text: &str) -> Result<&str, DateError> {
    let Some((date, comment)) = text.split_once('(') else {
        return Ok(text);
    };
    let words = comment.strip_suffix(')').ok_or(DateError::Syntax)?;
    let ignored = words.split(' ').all(|word| {
        word.bytes().all(|byte| byte.is_ascii_alphabetic())
            && month_number(word).is_err()
            && !word.eq_ignore_ascii_case("am")
            && !word.eq_ignore_ascii_case("pm")
    });
    let has_zone = date
        .split(' ')
        .rfind(|field| !field.is_empty())
        .is_some_and(|field| offset(field).is_ok());
    if ignored && has_zone {
        Ok(date)
    } else {
        Err(DateError::Syntax)
    }
}

fn is_weekday(field: &str) -> bool {
    let name = field.strip_suffix(',').unwrap_or(field);
    ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"]
        .iter()
        .any(|day| day.eq_ignore_ascii_case(name))
}

/// Matches a month name or a prefix of at least three letters.
fn month_number(name: &str) -> Result<i8, DateError> {
    const MONTHS: [&str; 12] = [
        "january",
        "february",
        "march",
        "april",
        "may",
        "june",
        "july",
        "august",
        "september",
        "october",
        "november",
        "december",
    ];
    let name = name.to_ascii_lowercase();
    (1..)
        .zip(MONTHS)
        .find(|(_, month)| name.len() >= 3 && month.starts_with(&name))
        .map(|(number, _)| number)
        .ok_or(DateError::Syntax)
}

/// Reads `±HHMM`, `±HH:MM`, `GMT`, `UTC` or `Z`.
fn offset(zone: &str) -> Result<ZoneOffset, DateError> {
    if ["GMT", "UTC", "Z"]
        .iter()
        .any(|name| name.eq_ignore_ascii_case(zone))
    {
        return Ok(ZoneOffset::UTC);
    }
    let (sign, digits) = signed(zone)?;
    let (hours, minutes) = match digits.split_once(':') {
        Some(parts) => parts,
        None => digits.split_at_checked(2).ok_or(DateError::Syntax)?,
    };
    if hours.len() != 2 || minutes.len() != 2 {
        return Err(DateError::Syntax);
    }

    let (hours, minutes): (i32, i32) = (number(hours)?, number(minutes)?);
    // Git ignores a zone outside these bounds and uses the local one.
    if hours > 23 || minutes > 59 {
        return Err(DateError::Syntax);
    }
    ZoneOffset::from_hhmm(sign * (hours * 100 + minutes)).ok_or(DateError::Syntax)
}

fn signed(zone: &str) -> Result<(i32, &str), DateError> {
    if let Some(digits) = zone.strip_prefix('+') {
        Ok((1, digits))
    } else if let Some(digits) = zone.strip_prefix('-') {
        Ok((-1, digits))
    } else {
        Err(DateError::Syntax)
    }
}

fn at_most_one<'a>(fields: &[&'a str]) -> Result<Option<&'a str>, DateError> {
    match *fields {
        [] => Ok(None),
        [field] => Ok(Some(field)),
        _ => Err(DateError::Syntax),
    }
}

fn number<T: std::str::FromStr>(digits: &str) -> Result<T, DateError> {
    if !is_digits(digits) {
        return Err(DateError::Syntax);
    }
    digits.parse().map_err(|_| DateError::Syntax)
}

fn is_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::marked("@1700000000 +0130", 1_700_000_000, 90)]
    #[case::marked_small("@1 +0000", 1, 0)]
    #[case::marked_unchecked_offset("@1700000000 -9999", 1_700_000_000, -6039)]
    #[case::marked_after_space("@ 1700000000 +0130", 1_700_000_000, 90)]
    #[case::marked_trailing_space("@1700000000 +0130 ", 1_700_000_000, 90)]
    #[case::marked_colon("@1700000000 +01:30", 1_700_000_000, 90)]
    #[case::marked_leading_zeros(
        "@00000000000000000000000000000000000000000000000000000000000000001 +0000",
        1,
        0
    )]
    #[case::bare("1700000000 +0130", 1_700_000_000, 90)]
    #[case::bare_colon("1700000000 +01:30", 1_700_000_000, 90)]
    #[case::bare_spaces("  1700000000   +0130  ", 1_700_000_000, 90)]
    #[case::bare_shortest("100000000 +0000", 100_000_000, 0)]
    #[case::iso("2023-11-14T22:13:20+01:00", 1_699_996_400, 60)]
    #[case::iso_utc("2023-11-14T22:13:20Z", 1_700_000_000, 0)]
    #[case::iso_compact("20231114T221320Z", 1_700_000_000, 0)]
    #[case::iso_compact_offset("20231114T221320+0100", 1_699_996_400, 60)]
    #[case::iso_spaces("2023-11-14 22:13:20 +0100", 1_699_996_400, 60)]
    #[case::iso_negative_minutes("2023-11-14T22:13:20-00:30", 1_700_001_800, -30)]
    #[case::iso_fraction("2023-11-14T22:13:20.999+01:00", 1_699_996_400, 60)]
    #[case::iso_comma_fraction("2023-11-14T22:13:20,5Z", 1_700_000_000, 0)]
    #[case::iso_comma_milliseconds("2023-11-14T22:13:20,999+01:00", 1_699_996_400, 60)]
    #[case::iso_dot_digits("2023-11-14T22:13:20.2025Z", 1_700_000_000, 0)]
    #[case::iso_no_seconds("2023-11-14T22:13+01:00", 1_699_996_380, 60)]
    #[case::mail("Tue, 14 Nov 2023 22:13:20 +0100", 1_699_996_400, 60)]
    #[case::mail_comment("Tue, 14 Nov 2023 22:13:20 -0700 (PDT)", 1_700_025_200, -420)]
    #[case::mail_long_comment(
        "Tue, 14 Nov 2023 22:13:20 -0800 (Pacific Standard Time)",
        1_700_028_800,
        -480
    )]
    #[case::mail_no_weekday("4 Nov 2023 22:13:20 +0100", 1_699_132_400, 60)]
    #[case::mail_wrong_weekday("Mon, 14 Nov 2023 22:13:20 +0100", 1_699_996_400, 60)]
    #[case::mail_no_seconds("Tue, 14 Nov 2023 22:13 +0100", 1_699_996_380, 60)]
    #[case::mail_gmt("Tue, 14 Nov 2023 22:13:20 GMT", 1_700_000_000, 0)]
    #[case::mail_utc("Tue, 14 Nov 2023 22:13:20 UTC", 1_700_000_000, 0)]
    #[case::largest_offset("Tue, 14 Nov 2023 22:13:20 +2359", 1_699_913_660, 1439)]
    #[case::smallest_offset("Tue, 14 Nov 2023 22:13:20 -2359", 1_700_086_340, -1439)]
    #[case::git_log("Tue Nov 14 22:13:20 2023 +0100", 1_699_996_400, 60)]
    #[case::first_second("1970-01-01 01:00:00 +0100", 0, 60)]
    #[case::last_second("2099-12-31T23:59:59Z", 4_102_444_799, 0)]
    fn zoned_dates_match_git(#[case] text: &str, #[case] seconds: i64, #[case] minutes: i16) {
        let expected = Moment {
            seconds,
            offset: ZoneOffset::from_minutes(minutes),
        };

        assert_eq!(parse(text, None).unwrap(), expected);
        assert_eq!(git_var(text), Some(expected));
    }

    /// The zone changes to daylight time at 2023-03-12 02:00 and back at 2023-11-05 02:00.
    #[cfg(unix)]
    #[rstest]
    #[case::marked("@1688200000", 1_688_200_000, -420)]
    #[case::bare("1700000000", 1_700_000_000, -480)]
    #[case::iso_winter("2023-11-14 22:13:20", 1_700_028_800, -480)]
    #[case::iso_summer("2023-07-01T12:00", 1_688_238_000, -420)]
    #[case::before_spring_change("2023-03-12 01:59:59", 1_678_615_199, -480)]
    #[case::after_spring_change("2023-03-12 03:00:00", 1_678_615_200, -420)]
    #[case::before_autumn_change("2023-11-05 00:59:59", 1_699_171_199, -420)]
    #[case::after_autumn_change("2023-11-05 02:00:00", 1_699_178_400, -480)]
    #[case::mail("Tue, 14 Nov 2023 22:13:20", 1_700_028_800, -480)]
    #[case::git_log("Tue Nov 14 22:13:20 2023", 1_700_028_800, -480)]
    fn dates_without_a_zone_are_local_like_git(
        #[case] text: &str,
        #[case] seconds: i64,
        #[case] minutes: i16,
    ) {
        let expected = Moment {
            seconds,
            offset: ZoneOffset::from_minutes(minutes),
        };
        let local = TimeZone::posix(LOCAL).unwrap();

        assert_eq!(parse(text, Some(&local)).unwrap(), expected);
        assert_eq!(git_var(text), Some(expected));
        assert!(matches!(parse(text, None), Err(DateError::Syntax)));
    }

    /// Liberia was 44 minutes and 30 seconds behind UTC until 1972.
    #[test]
    #[cfg(unix)]
    fn zone_with_seconds_counts_whole_minutes_like_git() {
        let zone = "LMT0:44:30";
        let text = "1970-01-02 00:00:00";
        let expected = Moment {
            seconds: 89_040,
            offset: ZoneOffset::from_minutes(-44),
        };

        let moment = parse(text, Some(&TimeZone::posix(zone).unwrap())).unwrap();

        assert_eq!(moment, expected);
        assert_eq!(git_var_in(zone, text), Some(expected));
    }

    #[rstest]
    #[case::relative("yesterday")]
    #[case::relative_count("2 weeks ago")]
    #[case::now("now")]
    #[case::time_only("noon")]
    #[case::slashes("11/14/2023")]
    #[case::dots("14.11.2023")]
    #[case::date_only("2023-11-14")]
    #[case::two_digit_year("Tue, 14 Nov 23 22:13:20 +0100")]
    #[case::month_out_of_range("2023-13-14T22:13:20Z")]
    #[case::small_marked_with_trailing_space("@1 +0000 ")]
    #[case::short_bare("99999999 +0000")]
    #[case::short_marked_without_offset("@99999999")]
    #[case::long_bare("4102444800 +0000")]
    #[case::before_1970("1969-12-31T23:59:59-01:00")]
    #[case::instant_before_1970("1970-01-01T00:00:00+01:00")]
    #[case::after_2099("2100-01-01T00:00:00+01:00")]
    #[case::instant_after_2099("2099-12-31T23:59:59-01:00")]
    fn dates_git_refuses_are_refused(#[case] text: &str) {
        let local = TimeZone::posix(LOCAL).unwrap();

        assert!(parse(text, Some(&local)).is_err());
        assert_eq!(git_var(text), None);
    }

    /// Git accepts these by ignoring or adjusting part of the text.
    #[rstest]
    #[case::comma_fraction_read_as_year("2023-11-14T22:13:20,2025Z")]
    #[case::comma_fraction_read_as_offset("2023-11-14T22:13:20,0514Z")]
    #[case::comma_fraction_read_as_time("2023-11-14T22:13:20,104048Z")]
    #[case::ignored_marked_offset("@1700000000 +2400 ")]
    #[case::ignored_iso_offset("2023-11-14T22:13:20+24:00")]
    #[case::ignored_offset("Tue, 14 Nov 2023 22:13:20 +2400")]
    #[case::ignored_zone_name("Tue, 14 Nov 2023 22:13:20 UT")]
    #[case::zone_name("Tue, 14 Nov 2023 22:13:20 PST")]
    #[case::month_in_comment("Tue, 14 Nov 2023 22:13:20 +0100 (MAR)")]
    #[case::half_day_in_comment("Tue, 14 Nov 2023 22:13:20 +0100 (AM)")]
    #[case::offset_in_comment("Tue, 14 Nov 2023 22:13:20 +0100 (+07)")]
    #[case::zone_only_in_comment("Tue, 14 Nov 2023 22:13:20 (PDT)")]
    #[case::day_past_month_end("Thu, 30 Feb 2023 22:13:20 +0100")]
    #[case::leap_second("2023-11-14T22:13:60Z")]
    #[case::hour_24("2023-11-14T24:00:00Z")]
    #[case::day_before_month("2023-14-11T22:13:20Z")]
    #[case::trailing_text("@1700000000 +0130 extra")]
    #[case::skipped_local_time("2023-03-12 02:30:00")]
    #[case::repeated_local_time("2023-11-05 01:30:00")]
    fn dates_git_guesses_are_refused(#[case] text: &str) {
        let local = TimeZone::posix(LOCAL).unwrap();

        assert!(parse(text, Some(&local)).is_err());
        assert!(git_var(text).is_some());
    }

    const LOCAL: &str = "PST8PDT,M3.2.0,M11.1.0";

    /// The author date Git records for `GIT_AUTHOR_DATE`, or `None` when it refuses the text.
    fn git_var(date: &str) -> Option<Moment> {
        git_var_in(LOCAL, date)
    }

    fn git_var_in(zone: &str, date: &str) -> Option<Moment> {
        let directory = tempfile::tempdir().unwrap();
        let output = Command::new("git")
            .current_dir(directory.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", directory.path().join("absent"))
            .env("TZ", zone)
            .env("GIT_AUTHOR_NAME", "A")
            .env("GIT_AUTHOR_EMAIL", "a@example.com")
            .env("GIT_AUTHOR_DATE", date)
            .args(["var", "GIT_AUTHOR_IDENT"])
            .output()
            .unwrap();
        if !output.status.success() {
            return None;
        }

        let identity = String::from_utf8(output.stdout).unwrap();
        let (_, date) = identity.trim_end().split_once("> ").unwrap();
        let (seconds, offset) = date.split_once(' ').unwrap();
        let offset: i32 = offset.parse().unwrap();
        Some(Moment {
            seconds: seconds.parse().unwrap(),
            offset: ZoneOffset::from_minutes(
                (offset / 100 * 60 + offset % 100).try_into().unwrap(),
            ),
        })
    }
}
