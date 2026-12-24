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

/// What a user typed for the size of each part, like "700 MB" or "1.5g". A number alone
/// means MB.
pub fn part_size(text: &str) -> Option<u64> {
    let text = text.trim().to_lowercase();
    let at = text.find(|c: char| !c.is_ascii_digit() && c != '.' && c != ',').unwrap_or(text.len());
    let (number, unit) = text.split_at(at);
    let number: f64 = number.replace(',', ".").parse().ok()?;
    let power = match unit.trim() {
        "b" | "bytes" => 0,
        "k" | "kb" => 1,
        "" | "m" | "mb" => 2,
        "g" | "gb" => 3,
        "t" | "tb" => 4,
        _ => return None,
    };
    let bytes = (number * f64::from(1024).powi(power)) as u64;
    // Many USB sticks can hold files that are smaller than 4 GB, but not of that size.
    (bytes > 0).then_some(if bytes == 4 << 30 { bytes - 1 } else { bytes })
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
    fn sizes_can_be_typed_in_many_ways() {
        for (text, want) in [
            ("700 MB", Some(700 << 20)),
            (" 700mb ", Some(700 << 20)),
            ("700", Some(700 << 20)),
            ("1.5 GB", Some(3 << 29)),
            ("1,5g", Some(3 << 29)),
            ("64k", Some(65536)),
            ("100 b", Some(100)),
            ("2T", Some(2 << 40)),
            ("4 GB", Some((4 << 30) - 1)),
            ("4096", Some((4 << 30) - 1)),
            ("", None),
            ("MB", None),
            ("0", None),
            ("0.1 b", None),
            ("-5 MB", None),
            ("5 apples", None),
            ("1.2.3", None),
            ("1e3", None),
            ("∞", None),
        ] {
            assert_eq!(part_size(text), want, "{text}");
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
