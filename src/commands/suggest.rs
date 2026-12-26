use std::collections::HashSet;

/// Case-insensitive Unicode Levenshtein edit distance.
pub(crate) fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.to_lowercase().chars().collect();
    let b: Vec<char> = b.to_lowercase().chars().collect();
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }

    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0usize; b.len() + 1];

    for (i, ca) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }

    prev[b.len()]
}

/// Returns up to `limit` unique candidate names similar to `query`, sorted by
/// edit distance and then lexicographically.
pub(crate) fn suggest_similar<'a>(
    query: &str,
    candidates: impl IntoIterator<Item = &'a str>,
    limit: usize,
) -> Vec<String> {
    let trimmed = query.trim();
    if trimmed.is_empty() || limit == 0 {
        return Vec::new();
    }
    let query_lower = trimmed.to_lowercase();
    let max_distance = (query_lower.chars().count() / 3).clamp(1, 3);

    let mut seen = HashSet::new();
    let mut scored: Vec<(usize, String)> = Vec::new();

    for candidate in candidates {
        if candidate.is_empty() || !seen.insert(candidate) {
            continue;
        }
        let cand_lower = candidate.to_lowercase();
        if cand_lower == query_lower {
            continue;
        }
        let dist = levenshtein(&query_lower, &cand_lower);
        let is_prefix = cand_lower.starts_with(&query_lower) && query_lower.len() >= 2;
        if dist <= max_distance || is_prefix {
            let rank = if is_prefix { dist.min(1) } else { dist };
            scored.push((rank, candidate.to_string()));
        }
    }

    scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    scored.truncate(limit);
    scored.into_iter().map(|(_, name)| name).collect()
}

/// Formats a `"Did you mean: ...?"` hint line, or `None` if empty.
pub(crate) fn format_suggestions(suggestions: &[String]) -> Option<String> {
    if suggestions.is_empty() {
        return None;
    }
    Some(format!("Did you mean: {}?", suggestions.join(", ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_case_insensitive_levenshtein_distance() {
        assert_eq!(levenshtein("ripgrep", "ripgrep"), 0);
        assert_eq!(levenshtein("RipGrep", "ripgrep"), 0);
        assert_eq!(levenshtein("ripgrpe", "ripgrep"), 2);
        assert_eq!(levenshtein("", "abc"), 3);
        assert_eq!(levenshtein("kitten", "sitting"), 3);
    }

    #[test]
    fn suggests_closest_unique_candidates() {
        let pool = [
            "ripgrep",
            "ripgrep",
            "ripgrep-bash-completion",
            "grep",
            "git",
            "curl",
        ];
        let suggestions = suggest_similar("ripgrpe", pool, 3);
        assert_eq!(suggestions, vec!["ripgrep"]);

        let prefix = suggest_similar("ripg", pool, 3);
        assert_eq!(prefix, vec!["ripgrep", "ripgrep-bash-completion"]);
    }

    #[test]
    fn formats_suggestions_or_returns_none() {
        assert_eq!(format_suggestions(&[]), None);
        assert_eq!(
            format_suggestions(&["ripgrep".to_string(), "grep".to_string()]).as_deref(),
            Some("Did you mean: ripgrep, grep?")
        );
    }
}
