//! RPM-style version comparison for `versioncmp`.

use std::cmp::Ordering;

struct Edition<'a> {
    epoch: &'a [u8],
    version: &'a str,
    release: Option<&'a str>,
}

fn parse(value: &str) -> Edition<'_> {
    let (epoch, rest) = match value.split_once(':') {
        Some((epoch, rest)) if !epoch.is_empty() && epoch.bytes().all(|b| b.is_ascii_digit()) => {
            (trim_zeros(epoch.as_bytes()), rest)
        }
        _ => (&b""[..], value),
    };
    let (version, release) = match rest.rsplit_once('-') {
        Some((version, release)) if !version.is_empty() && !release.is_empty() => {
            (version, Some(release))
        }
        _ => (rest, None),
    };
    Edition {
        epoch,
        version,
        release,
    }
}

/// Compare two package version strings like `zypper versioncmp`.
///
/// With `match_release`, a missing release matches any release on the other
/// side (the `-m` option of `versioncmp`).
pub fn compare(lhs: &str, rhs: &str, match_release: bool) -> Ordering {
    let lhs = parse(lhs);
    let rhs = parse(rhs);
    match lhs
        .epoch
        .len()
        .cmp(&rhs.epoch.len())
        .then_with(|| lhs.epoch.cmp(rhs.epoch))
    {
        Ordering::Equal => {}
        order => return order,
    }
    match rpmvercmp(lhs.version, rhs.version) {
        Ordering::Equal => {}
        order => return order,
    }
    if match_release && lhs.release.is_none() != rhs.release.is_none() {
        return Ordering::Equal;
    }
    rpmvercmp(lhs.release.unwrap_or(""), rhs.release.unwrap_or(""))
}

fn is_separator(byte: u8) -> bool {
    !byte.is_ascii_alphanumeric() && byte != b'~' && byte != b'^'
}

fn rpmvercmp(lhs: &str, rhs: &str) -> Ordering {
    let lhs = lhs.as_bytes();
    let rhs = rhs.as_bytes();
    let (mut i, mut j) = (0, 0);

    loop {
        while i < lhs.len() && is_separator(lhs[i]) {
            i += 1;
        }
        while j < rhs.len() && is_separator(rhs[j]) {
            j += 1;
        }
        let left = lhs.get(i).copied();
        let right = rhs.get(j).copied();

        if left == Some(b'~') || right == Some(b'~') {
            if left != Some(b'~') {
                return Ordering::Greater;
            }
            if right != Some(b'~') {
                return Ordering::Less;
            }
            i += 1;
            j += 1;
            continue;
        }
        if left == Some(b'^') || right == Some(b'^') {
            match (left, right) {
                (Some(b'^'), Some(b'^')) => {
                    i += 1;
                    j += 1;
                    continue;
                }
                (Some(b'^'), None) => return Ordering::Greater,
                (Some(b'^'), Some(_)) => return Ordering::Less,
                (_, Some(b'^')) => {
                    if left.is_none() {
                        return Ordering::Less;
                    }
                    return Ordering::Greater;
                }
                _ => unreachable!(),
            }
        }

        let (Some(left), Some(right)) = (left, right) else {
            break;
        };
        let left_digit = left.is_ascii_digit();
        let right_digit = right.is_ascii_digit();
        if left_digit != right_digit {
            return if left_digit {
                Ordering::Greater
            } else {
                Ordering::Less
            };
        }

        let start_i = i;
        let start_j = j;
        if left_digit {
            while i < lhs.len() && lhs[i].is_ascii_digit() {
                i += 1;
            }
            while j < rhs.len() && rhs[j].is_ascii_digit() {
                j += 1;
            }
            let left = trim_zeros(&lhs[start_i..i]);
            let right = trim_zeros(&rhs[start_j..j]);
            match left.len().cmp(&right.len()).then_with(|| left.cmp(right)) {
                Ordering::Equal => {}
                order => return order,
            }
        } else {
            while i < lhs.len() && lhs[i].is_ascii_alphabetic() {
                i += 1;
            }
            while j < rhs.len() && rhs[j].is_ascii_alphabetic() {
                j += 1;
            }
            match lhs[start_i..i].cmp(&rhs[start_j..j]) {
                Ordering::Equal => {}
                order => return order,
            }
        }
    }

    if i >= lhs.len() && j >= rhs.len() {
        Ordering::Equal
    } else if i >= lhs.len() {
        Ordering::Less
    } else {
        Ordering::Greater
    }
}

fn trim_zeros(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|byte| *byte != b'0')
        .unwrap_or(bytes.len());
    &bytes[start..]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions_like_zypper() {
        assert_eq!(compare("1.0", "1.0", false), Ordering::Equal);
        assert_eq!(compare("1.0", "1.0-1", false), Ordering::Less);
        assert_eq!(compare("1.0-2", "1.0-1", false), Ordering::Greater);
        assert_eq!(compare("1:1.0", "2.0", false), Ordering::Greater);
        assert_eq!(compare("2.0", "1:1.0", false), Ordering::Less);
        assert_eq!(compare("1.0~rc1", "1.0", false), Ordering::Less);
        assert_eq!(compare("1.0^git1", "1.0", false), Ordering::Greater);
        assert_eq!(compare("1.0^git1", "1.0.1", false), Ordering::Less);
        assert_eq!(compare("1.0a", "1.0", false), Ordering::Greater);
        assert_eq!(compare("001.02", "1.2", false), Ordering::Equal);
        assert_eq!(compare("20261216", "20261215", false), Ordering::Greater);
    }

    #[test]
    fn match_release_ignores_one_missing_release() {
        assert_eq!(compare("1.0", "1.0-1", true), Ordering::Equal);
        assert_eq!(compare("1.0", "1.0-2", true), Ordering::Equal);
        assert_eq!(compare("1.0-1", "1.0-2", true), Ordering::Less);
        assert_eq!(compare("1.0", "1.1-2", true), Ordering::Less);
    }
}
