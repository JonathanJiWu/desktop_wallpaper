//! Wording shared by the command line and the window.

use crate::Error;
use crate::sync::Report;

pub fn interval(minutes: u32) -> String {
    let (number, unit) = match minutes {
        0 => (0, "minute"),
        n if n.is_multiple_of(1440) => (n / 1440, "day"),
        n if n.is_multiple_of(60) => (n / 60, "hour"),
        n => (n, "minute"),
    };
    count(number as usize, unit)
}

/// "every minute", "every 30 minutes".
pub fn every(minutes: u32) -> String {
    let text = interval(minutes);
    format!("every {}", text.strip_prefix("1 ").unwrap_or(&text))
}

pub fn size(bytes: u64) -> String {
    const MB: u64 = 1 << 20;
    const GB: u64 = 1 << 30;
    match bytes {
        0..MB => format!("{} KB", bytes.div_ceil(1024)),
        MB..GB => format!("{} MB", (bytes + MB / 2) / MB),
        _ => {
            let tenths = (bytes * 10 + GB / 2) / GB;
            if tenths.is_multiple_of(10) {
                format!("{} GB", tenths / 10)
            } else {
                format!("{}.{} GB", tenths / 10, tenths % 10)
            }
        }
    }
}

/// What there is to say while GitHub wants a break.
pub fn a_break(minutes: u64) -> String {
    format!("GitHub wants a break of {}. After that, it goes on.", count(minutes as usize, "minute"))
}

/// "1 wallpaper", "1,234 wallpapers".
pub fn count(number: usize, thing: &str) -> String {
    format!("{} {thing}{}", grouped(number as u64), if number == 1 { "" } else { "s" })
}

pub fn grouped(number: u64) -> String {
    let digits = number.to_string();
    let mut text = String::new();
    for (index, digit) in digits.char_indices() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit);
    }
    text
}

/// What a download or refresh achieved, in a sentence or two.
pub fn report(report: &Report, limit_mb: Option<u32>) -> String {
    let unchanged = report.downloaded + report.removed + report.failed + report.skipped == 0 && !report.cancelled;
    let mut sentences = vec![if unchanged {
        format!("Everything is up to date: {}.", count(report.total - report.left_out, "wallpaper"))
    } else {
        format!("Downloaded {}.", count(report.downloaded, "wallpaper"))
    }];
    if report.removed > 0 {
        sentences.push(format!("Removed {}.", count(report.removed, "wallpaper")));
    }
    if report.left_out > 0 {
        let limit = size(u64::from(limit_mb.unwrap_or_default()) << 20);
        let were = if report.left_out == 1 { "was" } else { "were" };
        sentences.push(format!(
            "{} more {were} left out to stay within the limit of {limit}.",
            grouped(report.left_out as u64)
        ));
    }
    match report.skipped {
        0 => {}
        1 => sentences.push("Skipped 1 file that isn't an image, whatever its name says.".into()),
        n => {
            sentences.push(format!("Skipped {} files that aren't images, whatever their names say.", grouped(n as u64)))
        }
    }
    match &report.error {
        Some(error @ Error::Other(_)) => sentences.push(format!("{} failed: {error}", grouped(report.failed as u64))),
        Some(error) => sentences.push(format!("Stopped: {error} Refresh to continue.")),
        None if report.cancelled => sentences.push("Stopped. Refresh to continue.".into()),
        None => {}
    }
    sentences.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error;

    #[test]
    fn intervals_read_naturally() {
        for (minutes, text) in [
            (1, "1 minute"),
            (30, "30 minutes"),
            (60, "1 hour"),
            (90, "90 minutes"),
            (120, "2 hours"),
            (1440, "1 day"),
            (2880, "2 days"),
            (1500, "25 hours"),
        ] {
            assert_eq!(interval(minutes), text);
        }
        assert_eq!(
            (every(1), every(60), every(30)),
            ("every minute".into(), "every hour".into(), "every 30 minutes".into())
        );
    }

    #[test]
    fn sizes_read_naturally() {
        for (bytes, text) in [
            (0, "0 KB"),
            (1, "1 KB"),
            (900 << 10, "900 KB"),
            (5 << 20, "5 MB"),
            (1536 << 20, "1.5 GB"),
            (2048 << 20, "2 GB"),
            (150 << 30, "150 GB"),
        ] {
            assert_eq!(size(bytes), text);
        }
    }

    #[test]
    fn counts_have_plurals_and_separators() {
        assert_eq!(count(0, "wallpaper"), "0 wallpapers");
        assert_eq!(count(1, "wallpaper"), "1 wallpaper");
        assert_eq!(count(1234567, "wallpaper"), "1,234,567 wallpapers");
    }

    #[test]
    fn reports_say_what_happened() {
        let all = Report { total: 12, ..Report::default() };
        assert_eq!(report(&all, Some(2048)), "Everything is up to date: 12 wallpapers.");
        let some = Report { total: 12, downloaded: 3, removed: 1, ..Report::default() };
        assert_eq!(report(&some, Some(2048)), "Downloaded 3 wallpapers. Removed 1 wallpaper.");
        let limited = Report { total: 12, downloaded: 3, left_out: 9, ..Report::default() };
        assert_eq!(
            report(&limited, Some(2048)),
            "Downloaded 3 wallpapers. 9 more were left out to stay within the limit of 2 GB."
        );
        let skipped = Report { total: 3, downloaded: 3, skipped: 1, ..Report::default() };
        assert_eq!(
            report(&skipped, None),
            "Downloaded 3 wallpapers. Skipped 1 file that isn't an image, whatever its name says."
        );
        let skipped = Report { skipped: 2, ..skipped };
        assert!(report(&skipped, None).ends_with("Skipped 2 files that aren't images, whatever their names say."));
        let failed = Report {
            total: 12,
            downloaded: 10,
            failed: 2,
            error: Some(Error::new("a.png: oops.")),
            ..Report::default()
        };
        assert_eq!(report(&failed, None), "Downloaded 10 wallpapers. 2 failed: a.png: oops.");
        let offline = Report { total: 12, failed: 1, error: Some(Error::DiskFull), ..Report::default() };
        assert_eq!(report(&offline, None), "Downloaded 0 wallpapers. Stopped: The disk is full. Refresh to continue.");
        let cancelled = Report { total: 12, downloaded: 4, cancelled: true, ..Report::default() };
        assert_eq!(report(&cancelled, None), "Downloaded 4 wallpapers. Stopped. Refresh to continue.");
    }
}
