//! Globs for `BACKUP_PATHS` and `BACKUP_EXCLUDE`: `*`, `?`, and `[...]` within one path segment,
//! and `**` for any number of segments. They match like Go's `path.Match`, segment by segment.

/// A glob that can't match anything, such as one with an unclosed `[`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidGlob;

impl std::fmt::Display for InvalidGlob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("it has an unclosed `[`")
    }
}

impl std::error::Error for InvalidGlob {}

/// Whether the pattern holds a glob character.
pub(crate) fn has_meta(pattern: &str) -> bool {
    pattern.contains(['*', '?', '['])
}

/// Checks that every segment of the pattern is a valid glob.
pub(crate) fn check(pattern: &str) -> Result<(), InvalidGlob> {
    for segment in pattern.split('/') {
        if segment != "**" {
            match_segment(segment.as_bytes(), b"")?;
        }
    }

    Ok(())
}

/// Whether a slash-separated path matches the pattern.
pub(crate) fn matches(pattern: &str, name: &str) -> bool {
    let pattern: Vec<&str> = pattern.trim_matches('/').split('/').collect();
    let name: Vec<&str> = name.trim_matches('/').split('/').collect();

    match_segments(&pattern, &name)
}

fn match_segments(pattern: &[&str], name: &[&str]) -> bool {
    match pattern.split_first() {
        None => name.is_empty(),
        Some((&"**", rest)) => (0..=name.len()).any(|skip| match_segments(rest, &name[skip..])),
        Some((first, rest)) => match name.split_first() {
            Some((segment, names)) => {
                match_segment(first.as_bytes(), segment.as_bytes()).unwrap_or(false) && match_segments(rest, names)
            }
            None => false,
        },
    }
}

/// Matches one segment: `*` matches any run of characters, `?` one character, and `[...]` a
/// class such as `[a-z]` or `[!0-9]`.
fn match_segment(pattern: &[u8], name: &[u8]) -> Result<bool, InvalidGlob> {
    match pattern.split_first() {
        None => Ok(name.is_empty()),
        Some((b'*', rest)) => {
            for skip in 0..=name.len() {
                if match_segment(rest, &name[skip..])? {
                    return Ok(true);
                }
            }
            // Check the rest of the pattern even when nothing matched.
            match_segment(rest, b"").map(|_| false)
        }
        Some((b'?', rest)) => match name.split_first() {
            Some((_, names)) => match_segment(rest, names),
            None => match_segment(rest, b"").map(|_| false),
        },
        Some((b'[', rest)) => {
            let end = rest
                .iter()
                .skip(1)
                .position(|byte| *byte == b']')
                .map(|i| i + 1)
                .ok_or(InvalidGlob)?;
            let (class, after) = (&rest[..end], &rest[end + 1..]);
            let Some((first, names)) = name.split_first() else {
                return match_segment(after, b"").map(|_| false);
            };
            let (negated, class) = match class.split_first() {
                Some((b'!' | b'^', class)) => (true, class),
                _ => (false, class),
            };
            let mut found = false;
            let mut i = 0;
            while i < class.len() {
                if i + 2 < class.len() && class[i + 1] == b'-' {
                    found |= (class[i]..=class[i + 2]).contains(first);
                    i += 3;
                } else {
                    found |= class[i] == *first;
                    i += 1;
                }
            }
            if found == negated {
                return match_segment(after, b"").map(|_| false);
            }
            match_segment(after, names)
        }
        Some((byte, rest)) => match name.split_first() {
            Some((first, names)) if first == byte => match_segment(rest, names),
            _ => match_segment(rest, b"").map(|_| false),
        },
    }
}

/// The directories of the pattern before its first segment with a glob character, where a walk
/// for its matches starts.
pub(crate) fn static_prefix(pattern: &str) -> String {
    let segments: Vec<&str> = pattern.split('/').collect();
    match segments.iter().position(|segment| has_meta(segment)) {
        Some(0) if pattern.starts_with('/') => "/".to_owned(),
        Some(index) => segments[..index].join("/"),
        None => pattern.to_owned(),
    }
}

/// Whether the file or directory at `relative` (to the base path, empty outside it) or
/// `absolute` matches an exclude glob. A glob without a slash matches the name at any depth; one
/// that starts with `/` matches the absolute path; others match the relative path.
pub(crate) fn excluded(patterns: &[String], relative: &str, absolute: &str) -> bool {
    patterns.iter().any(|pattern| {
        if pattern.starts_with('/') {
            matches(pattern, absolute)
        } else if !pattern.trim_matches('/').contains('/') {
            let name = absolute.rsplit('/').next().unwrap_or(absolute);
            match_segment(pattern.trim_matches('/').as_bytes(), name.as_bytes()).unwrap_or(false)
        } else {
            !relative.is_empty() && matches(pattern, relative)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_like_go() {
        assert!(matches("storage/**/*.pdf", "storage/a/b/c.pdf"));
        assert!(matches("storage/**/*.pdf", "storage/c.pdf"));
        assert!(!matches("storage/*", "storage/a/b"));
        assert!(matches("a/**/b", "a/b"));
        assert!(!matches("a/**/b", "a/x/c"));
        assert!(matches("[a-c]?.txt", "bx.txt"));
        assert!(!matches("[!a-c]?.txt", "bx.txt"));
        assert_eq!(check("a/[b"), Err(InvalidGlob));
        assert_eq!(static_prefix("/var/www/storage/**/*.pdf"), "/var/www/storage");
        assert_eq!(static_prefix("*.log"), "");
    }

    #[test]
    fn excludes() {
        let patterns = ["*.log".to_owned(), "storage/cache".to_owned(), "/x/**/tmp".to_owned()];
        assert!(excluded(&patterns, "storage/logs/a.log", "/x/storage/logs/a.log"));
        assert!(excluded(&patterns, "storage/cache", "/x/storage/cache"));
        assert!(!excluded(&patterns, "storage/app", "/x/storage/app"));
        assert!(excluded(&patterns, "", "/x/a/tmp"));
    }
}
