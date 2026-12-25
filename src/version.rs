use std::cmp::Ordering;

/// Follows the ordering winget uses, where a suffix marks a pre-release: `1.0-beta < 1.0`.
pub fn compare(left: &str, right: &str) -> Ordering {
    let (left, right) = (parts(left), parts(right));
    let empty = Part::default();
    (0..left.len().max(right.len()))
        .map(|index| left.get(index).unwrap_or(&empty).cmp(right.get(index).unwrap_or(&empty)))
        .find(|ordering| ordering.is_ne())
        .unwrap_or(Ordering::Equal)
}

#[derive(Default, PartialEq, Eq)]
struct Part {
    number: u64,
    suffix: String,
}

impl Ord for Part {
    fn cmp(&self, other: &Self) -> Ordering {
        self.number.cmp(&other.number).then_with(|| {
            match (self.suffix.is_empty(), other.suffix.is_empty()) {
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                _ => self.suffix.cmp(&other.suffix),
            }
        })
    }
}

impl PartialOrd for Part {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn parts(version: &str) -> Vec<Part> {
    let version = version.trim();
    let without_prefix = match version.find(|character: char| character.is_ascii_digit()) {
        Some(start) if !version[..start].contains('.') => &version[start..],
        _ => version,
    };
    without_prefix.split('.').map(parse_part).collect()
}

fn parse_part(text: &str) -> Part {
    let text = text.trim();
    let digits = text.find(|character: char| !character.is_ascii_digit()).unwrap_or(text.len());
    match text[..digits].parse() {
        Ok(number) => Part { number, suffix: text[digits..].trim().to_lowercase() },
        Err(_) => Part { number: 0, suffix: text.to_lowercase() },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orders_versions_like_winget() {
        for (older, newer) in [
            ("9.9.6", "9.10.0"),
            ("26.05", "26.06"),
            ("1.0-beta", "1.0"),
            ("1.0-alpha", "1.0-beta"),
            ("v1.9", "V1.10"),
            ("18.1.5.2", "18.1.5.3"),
            ("3.0", "3.0.1"),
            ("158.0.1.2", "159.0"),
        ] {
            assert_eq!(compare(older, newer), Ordering::Less, "{older} < {newer}");
            assert_eq!(compare(newer, older), Ordering::Greater, "{newer} > {older}");
        }
    }

    #[test]
    fn treats_equivalent_versions_as_equal() {
        for (left, right) in [("7.30", "7.30.0.0"), ("v2.0", "2"), ("1.0-RC", "1.0-rc"), ("", "0")]
        {
            assert_eq!(compare(left, right), Ordering::Equal, "{left} = {right}");
        }
    }

    #[test]
    fn survives_numbers_that_do_not_fit() {
        let huge = "9".repeat(60);
        assert_eq!(compare(&huge, &huge), Ordering::Equal);
    }
}
