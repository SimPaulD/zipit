//! Sizes and numbers in words, the same in the window and on the command line.

/// In units of 1024, as Windows shows them.
pub fn size(bytes: u64) -> String {
    let mut value = bytes as f64;
    let mut unit = "B";
    for larger in ["KB", "MB", "GB", "TB"] {
        // 1023.95 would be rounded to 1024.0.
        if value < 1023.95 {
            break;
        }
        value /= 1024.0;
        unit = larger;
    }
    if unit == "B" { format!("{bytes} B") } else { format!("{value:.1} {unit}") }
}

/// How much smaller `after` is than `before`.
pub fn saving(before: u64, after: u64) -> String {
    if after >= before {
        return "not smaller".to_owned();
    }
    format!("{:.0}% smaller", (before - after) as f64 / before as f64 * 100.0)
}

/// "1 file", "12,418 files".
pub fn count(n: u64, what: &str) -> String {
    let digits = n.to_string();
    let mut number = String::new();
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            number.push(',');
        }
        number.push(digit);
    }
    format!("{number} {what}{}", if n == 1 { "" } else { "s" })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_look_like_in_windows() {
        let cases = [
            (0, "0 B"),
            (1023, "1023 B"),
            (1024, "1.0 KB"),
            (1_048_575, "1.0 MB"),
            (51_754_355_917, "48.2 GB"),
            (u64::MAX, "16777216.0 TB"),
        ];
        for (bytes, want) in cases {
            assert_eq!(size(bytes), want);
        }
    }

    #[test]
    fn savings_are_rounded_and_never_negative() {
        assert_eq!(saving(482, 318), "34% smaller");
        assert_eq!(saving(10, 12), "not smaller");
        assert_eq!(saving(0, 100), "not smaller");
    }

    #[test]
    fn numbers_are_easy_to_read() {
        for (n, want) in [
            (0, "0 files"),
            (1, "1 file"),
            (999, "999 files"),
            (1000, "1,000 files"),
            (12_418, "12,418 files"),
            (1_234_567, "1,234,567 files"),
        ] {
            assert_eq!(count(n, "file"), want);
        }
    }
}
