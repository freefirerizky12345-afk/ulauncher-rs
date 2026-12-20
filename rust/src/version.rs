//! Ulauncher API version compatibility checking, mirroring
//! `ulauncher/utils/version.py`.

type VersionRepr = (u64, Option<u64>);

fn parse_version(version_string: &str) -> Result<VersionRepr, ()> {
    let sanitized: String = version_string
        .chars()
        .filter(|ch| !matches!(ch, '^' | '~' | 'x'))
        .collect();
    let mut parts: Vec<Option<u64>> = Vec::new();
    for part in sanitized.split('.') {
        if part.is_empty() {
            parts.push(None);
        } else {
            parts.push(Some(part.parse::<u64>().map_err(|_| ())?));
        }
    }
    parts.push(None);
    let major = parts.first().copied().flatten().unwrap_or(0);
    let minor = parts.get(1).copied().flatten();
    Ok((major, minor))
}

fn unpack_range(range_str: &str) -> Result<(VersionRepr, VersionRepr), ()> {
    if range_str.contains(" - ") {
        let mut pieces = range_str.split(" - ");
        let min = pieces.next().ok_or(())?;
        let max = pieces.next().ok_or(())?;
        if pieces.next().is_some() {
            return Err(());
        }
        Ok((parse_version(min)?, parse_version(max)?))
    } else {
        let min = parse_version(range_str)?;
        let max = parse_version(&min.0.to_string())?;
        Ok((min, max))
    }
}

pub fn valid_range(range_str: &str) -> bool {
    let Ok((min_version, max_version)) = unpack_range(range_str) else {
        return false;
    };
    if min_version.1.is_none() || max_version.1.is_none() {
        return min_version.0 <= max_version.0;
    }
    min_version <= max_version
}

pub fn get_version(version_string: &str) -> (u64, u64) {
    let (major, minor) = parse_version(version_string).unwrap_or((0, None));
    (major, minor.unwrap_or(0))
}

pub fn satisfies(version_string: &str, expected_range: &str) -> bool {
    if !valid_range(expected_range) {
        return false;
    }
    let version = get_version(version_string);
    let (mut min_version, mut max_version) = match unpack_range(expected_range) {
        Ok(value) => value,
        Err(()) => return false,
    };
    if min_version.1.is_none() {
        min_version.1 = Some(0);
    }
    if max_version.1.is_none() {
        max_version.1 = Some(usize::MAX as u64);
    }
    let min = (min_version.0, min_version.1.unwrap_or(0));
    let max = (max_version.0, max_version.1.unwrap_or(u64::MAX));
    min <= version && version <= max
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_range_matches_python_tests() {
        assert!(valid_range("1.0"));
        assert!(valid_range("1.x"));
        assert!(valid_range("~1.x"));
        assert!(valid_range("^1.x"));
        assert!(valid_range("1.x.0"));
        assert!(valid_range("1.2.x"));
        assert!(!valid_range(">=1.2.x"));
        assert!(valid_range("1 - 2"));
        assert!(valid_range("1.3 - 2"));
        assert!(!valid_range("2 - 1"));
        assert!(!valid_range("1-2"));
        assert!(!valid_range("1||2"));
    }

    #[test]
    fn satisfies_matches_python_tests() {
        assert!(satisfies("1.5", "1"));
        assert!(satisfies("1.5", "1.x"));
        assert!(satisfies("1.5", "1.0"));
        assert!(satisfies("1.5", "1.5"));
        assert!(!satisfies("1.5", "1.6"));
        assert!(satisfies("1.5", "1.5 - 1.5"));
        assert!(satisfies("1.5", "1 - 1.5"));
        assert!(!satisfies("1.5", "1 - 1.4"));
        assert!(satisfies("1.5", "1.0 - 2"));
        assert!(satisfies("2.3", "2 - 3.0"));
        assert!(satisfies("2.3", "2 - 2.3"));
        assert!(!satisfies("2.3", "2 - 2.2"));
    }

    #[test]
    fn get_version_matches_python_tests() {
        assert_eq!(get_version("3"), (3, 0));
        assert_eq!(get_version("3.2"), (3, 2));
        assert_eq!(get_version("3.x"), (3, 0));
        assert!(get_version("3.10") > get_version("3.2"));
    }
}
