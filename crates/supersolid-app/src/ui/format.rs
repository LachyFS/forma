//! One formatter for counts everywhere in the UI: faces, vertices, samples
//! and objects all read with thousands separators, so the inspector, the
//! node editor, the status bar and the render progress agree digit for
//! digit.

/// `n` with thousands separators: 24,992.
pub(crate) fn count(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// A count and its noun: "1 face", "24,992 faces".
pub(crate) fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{} {}", count(n), if n == 1 { one } else { many })
}

#[cfg(test)]
mod tests {
    use super::{count, plural};

    #[test]
    fn counts_group_thousands_and_pick_their_noun() {
        assert_eq!(count(0), "0");
        assert_eq!(count(999), "999");
        assert_eq!(count(1000), "1,000");
        assert_eq!(count(24_992), "24,992");
        assert_eq!(count(1_234_567), "1,234,567");
        assert_eq!(plural(1, "face", "faces"), "1 face");
        assert_eq!(plural(13_334, "vertex", "vertices"), "13,334 vertices");
    }
}
