//! Days as people write them, `2027-03-31`, for tokens' last days. All in UTC.

/// The day's number since 1970, if there is such a day.
pub fn read(text: &str) -> Option<u64> {
    let parts: Vec<&str> = text.split('-').collect();
    let [year, month, day] = parts[..] else { return None };
    if (year.len(), month.len(), day.len()) != (4, 2, 2) || !parts.concat().bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (year, month, day): (u64, u64, u64) = (year.parse().ok()?, month.parse().ok()?, day.parse().ok()?);
    if year < 1970 || !(1..=12).contains(&month) {
        return None;
    }
    // Counted from a March, so that a leap day is a year's last: https://howardhinnant.github.io/date_algorithms.html
    let (year, month) = if month > 2 { (year, month - 3) } else { (year - 1, month + 9) };
    let number = year * 365 + year / 4 - year / 100 + year / 400 + (153 * month + 2) / 5 + day;
    let number = number.checked_sub(BEFORE_1970)?;
    // 31 June would be 1 July.
    (write(number) == text).then_some(number)
}

/// Days from 1 March of the year 0 to 1970, and one, because days of a month count from 1.
const BEFORE_1970: u64 = 719_469;

pub fn write(number: u64) -> String {
    let days = number + BEFORE_1970 - 1;
    let (era, of_era) = (days / 146_097, days % 146_097);
    let year_of_era = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month = (5 * of_year + 2) / 153;
    let day = of_year - (153 * month + 2) / 5 + 1;
    let (year, month) = if month < 10 { (0, month + 3) } else { (1, month - 9) };
    format!("{:04}-{month:02}-{day:02}", era * 400 + year_of_era + year)
}

/// The day that `seconds` since 1970 are in.
pub fn of(seconds: u64) -> u64 {
    seconds / (24 * 3600)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_and_their_numbers() {
        for (text, number) in
            [("1970-01-01", 0), ("1970-03-01", 59), ("2000-02-29", 11_016), ("2026-12-29", 20_816), ("2100-03-01", 47_541)]
        {
            assert_eq!((read(text), write(number).as_str()), (Some(number), text));
        }
        for number in 0..200_000 {
            assert_eq!(read(&write(number)), Some(number));
        }
    }

    #[test]
    fn what_is_no_day() {
        for bad in ["", "2027", "2027-13-01", "2027-00-01", "2027-06-31", "2027-02-29", "2100-02-29", "2027-1-1", "27-01-01", "+027-01-01"]
        {
            assert_eq!(read(bad), None, "{bad}");
        }
    }
}
