//! The time of day for the log, as the user's clock shows it. `std` has no time zones.

#![allow(unsafe_code)]

use std::time::{SystemTime, UNIX_EPOCH};

/// `HH:MM:SS` of `at` in the local time zone.
pub fn time_of_day(at: SystemTime) -> String {
    let seconds = at.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let Ok(seconds) = libc::time_t::try_from(seconds) else {
        return String::new();
    };
    // SAFETY: `tm` is plain data, valid when zeroed; `localtime_r` only writes into the struct it
    // is given (no shared buffer) and returns null on failure.
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&seconds, &mut tm).is_null() {
            return String::new();
        }
        tm
    };
    format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn it_is_a_time_of_day_and_it_advances() {
        let at = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let text = time_of_day(at);
        assert_eq!(text.len(), 8, "{text}");
        let parts: Vec<u32> = text.split(':').map(|p| p.parse().unwrap()).collect();
        assert!(parts[0] < 24 && parts[1] < 60 && parts[2] < 60);
        // Every time zone is a whole number of minutes away from UTC.
        assert_eq!(parts[2], 0);
        assert_eq!(time_of_day(at + Duration::from_secs(7)).split_off(6), "07");
    }
}
