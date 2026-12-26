//! The offset from UTC recorded beside a Git timestamp.
use std::fmt;

/// An offset from UTC in whole minutes, positive east of Greenwich.
///
/// Git writes offsets as `±HHMM`, where `+0130` is 90 minutes. This type keeps the two units apart:
/// build it from the one you have and read back the one you need.
///
/// Any `i16` number of minutes is representable, because existing repositories contain offsets that
/// no time zone uses. Whatever writes an offset checks its own range.
///
/// ```
/// use girt::ZoneOffset;
///
/// let kolkata = ZoneOffset::from_minutes(330);
/// assert_eq!(ZoneOffset::from_hhmm(530), Some(kolkata));
/// assert_eq!(kolkata.to_string(), "+0530");
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ZoneOffset {
    minutes: i16,
}

impl ZoneOffset {
    /// No offset, written `+0000`.
    pub const UTC: Self = Self::from_minutes(0);

    /// Makes an offset from minutes east of UTC.
    #[must_use]
    pub const fn from_minutes(minutes: i16) -> Self {
        Self { minutes }
    }

    /// Makes an offset from the number formed by Git's `±HHMM` digits, such as `-730` for `-0730`.
    ///
    /// Like Git, this accepts minute digits above 59: `90` and `130` are both 90 minutes, and both
    /// are written back as `+0130`. Keep the original digits if you need them unchanged. Returns
    /// `None` when the offset doesn't fit in an `i16` number of minutes.
    #[must_use]
    pub fn from_hhmm(hhmm: i32) -> Option<Self> {
        // Dividing by 100 first leaves room for the multiplication.
        i16::try_from(hhmm / 100 * 60 + hhmm % 100)
            .ok()
            .map(Self::from_minutes)
    }

    /// Drops the seconds of an offset such as `-0:44:30`, as Git does.
    pub(crate) fn from_jiff(offset: jiff::tz::Offset) -> Self {
        // jiff's offsets are shorter than 26 hours.
        Self::from_minutes((offset.seconds() / 60) as i16)
    }

    /// Returns the offset in minutes east of UTC.
    #[must_use]
    pub const fn minutes(self) -> i16 {
        self.minutes
    }

    /// Returns the number formed by the `±HHMM` digits, such as `-730` for 450 minutes west.
    #[must_use]
    pub fn hhmm(self) -> i32 {
        let minutes = i32::from(self.minutes);
        minutes / 60 * 100 + minutes % 60
    }
}

/// Writes `±HHMM`, with more digits when the offset is 100 hours or longer.
impl fmt::Display for ZoneOffset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:+05}", self.hhmm())
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::utc(0, 0, "+0000")]
    #[case::east(330, 530, "+0530")]
    #[case::west(-210, -330, "-0330")]
    #[case::west_under_an_hour(-1, -1, "-0001")]
    #[case::last_minute_of_the_day(1439, 2359, "+2359")]
    #[case::longest(i16::MAX, 54607, "+54607")]
    #[case::longest_west(i16::MIN, -54608, "-54608")]
    fn minutes_and_digits_convert_both_ways(
        #[case] minutes: i16,
        #[case] hhmm: i32,
        #[case] text: &str,
    ) {
        let offset = ZoneOffset::from_minutes(minutes);

        assert_eq!(offset.hhmm(), hhmm);
        assert_eq!(offset.to_string(), text);
        assert_eq!(ZoneOffset::from_hhmm(hhmm), Some(offset));
    }

    #[rstest]
    #[case::minutes_above_59(90, 90)]
    #[case::west_minutes_above_59(-199, -159)]
    #[case::hours_above_23(9999, 6039)]
    fn unusual_digits_are_counted_like_git(#[case] hhmm: i32, #[case] minutes: i16) {
        let offset = ZoneOffset::from_hhmm(hhmm).unwrap();

        assert_eq!(offset.minutes(), minutes);
    }

    #[rstest]
    #[case::just_too_far_east(54608)]
    #[case::just_too_far_west(-54609)]
    #[case::largest(i32::MAX)]
    #[case::smallest(i32::MIN)]
    fn offsets_that_do_not_fit_are_refused(#[case] hhmm: i32) {
        assert_eq!(ZoneOffset::from_hhmm(hhmm), None);
    }
}
