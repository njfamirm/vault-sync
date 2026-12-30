use std::collections::BTreeSet;

use unicode_normalization::UnicodeNormalization;

/// Extract raw wikilink targets (`[[target]]`, `[[target|alias]]`,
/// `[[target#heading]]`) from Markdown text.
///
/// Lines inside fenced code blocks (``` or ~~~) are ignored. Inline code spans
/// are not parsed specially; this is intentionally a small, predictable parser.
/// Returned targets are NFC-normalized, trimmed, de-duplicated, and in order
/// of first appearance.
pub fn extract_wikilink_targets(text: &str) -> Vec<String> {
    let mut targets = Vec::new();
    let mut seen = BTreeSet::new();
    let mut in_fence = false;
    let mut fence_marker: Option<char> = None;

    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            let marker = trimmed.chars().next().unwrap_or('`');
            if in_fence {
                if fence_marker == Some(marker) {
                    in_fence = false;
                    fence_marker = None;
                }
            } else {
                in_fence = true;
                fence_marker = Some(marker);
            }
            continue;
        }
        if in_fence {
            continue;
        }
        let mut rest = line;
        while let Some(start) = rest.find("[[") {
            let after_start = &rest[start + 2..];
            let Some(end) = after_start.find("]]") else {
                break;
            };
            let inner = &after_start[..end];
            let without_alias = inner.split('|').next().unwrap_or(inner);
            let target = without_alias
                .split('#')
                .next()
                .unwrap_or(without_alias)
                .trim();
            if !target.is_empty() {
                let normalized: String = target.nfc().collect();
                if seen.insert(normalized.clone()) {
                    targets.push(normalized);
                }
            }
            rest = &after_start[end + 2..];
        }
    }
    targets
}

/// Resolve one wikilink target against the set of live vault file paths.
///
/// Explicit rules only (no fuzzy or heuristics):
/// 1. exact vault-relative path match
/// 2. target + ".md"
/// 3. a live `.md` path whose path without `.md` equals the target
/// 4. if the target has no `/`: a `.md` file whose file stem equals the target,
///    but only when exactly one such file exists. Multiple candidates are
///    ambiguous and resolve to `None`.
pub fn resolve_link_target(target: &str, live_paths: &BTreeSet<String>) -> Option<String> {
    let target: String = target.nfc().collect();
    if target.is_empty() {
        return None;
    }
    if live_paths.contains(&target) {
        return Some(target);
    }
    let with_md = format!("{target}.md");
    if live_paths.contains(&with_md) {
        return Some(with_md);
    }
    if let Some(exact) = live_paths.iter().find(|path| {
        path.strip_suffix(".md")
            .is_some_and(|stem_path| stem_path == target)
    }) {
        return Some(exact.clone());
    }
    if !target.contains('/') {
        let matches: Vec<&String> = live_paths
            .iter()
            .filter(|path| {
                path.ends_with(".md")
                    && std::path::Path::new(path.as_str())
                        .file_stem()
                        .is_some_and(|stem| stem.to_string_lossy() == target)
            })
            .collect();
        if matches.len() == 1 {
            return Some(matches[0].clone());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn live(paths: &[&str]) -> BTreeSet<String> {
        paths.iter().map(|p| p.to_string()).collect()
    }

    #[test]
    fn parses_wikilinks_aliases_headings_and_skips_code_fences() {
        let text = "\
Intro [[Alpha]] and [[dir/beta|Beta]] and [[gamma#Heading|G]].
Dup [[Alpha]].
Inline `[[ignored?]]` is still found by this simple parser.
```
[[inside-fence]]
```
[[delta]]
";
        assert_eq!(
            extract_wikilink_targets(text),
            vec!["Alpha", "dir/beta", "gamma", "ignored?", "delta"]
        );
    }

    #[test]
    fn resolves_only_by_explicit_rules() {
        let files = live(&[
            "Alpha.md",
            "dir/beta.md",
            "x/dup.md",
            "y/dup.md",
            "image.png",
        ]);
        assert_eq!(
            resolve_link_target("Alpha.md", &files).as_deref(),
            Some("Alpha.md")
        );
        assert_eq!(
            resolve_link_target("Alpha", &files).as_deref(),
            Some("Alpha.md")
        );
        assert_eq!(
            resolve_link_target("dir/beta", &files).as_deref(),
            Some("dir/beta.md")
        );
        assert_eq!(
            resolve_link_target("dir/beta.md", &files).as_deref(),
            Some("dir/beta.md")
        );
        assert_eq!(
            resolve_link_target("beta", &files).as_deref(),
            Some("dir/beta.md")
        );
        assert_eq!(
            resolve_link_target("image.png", &files).as_deref(),
            Some("image.png")
        );
        // Ambiguous basename is not guessed.
        assert_eq!(resolve_link_target("dup", &files), None);
        assert_eq!(
            resolve_link_target("x/dup", &files).as_deref(),
            Some("x/dup.md")
        );
        assert_eq!(resolve_link_target("missing", &files), None);
    }
}
