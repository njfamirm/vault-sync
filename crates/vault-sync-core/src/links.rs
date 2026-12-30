use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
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

/// Inline Markdown link or image: `[label](target)`, `![alt](target)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkdownLink {
    pub label: String,
    pub target: String,
    pub is_image: bool,
}

fn fence_marker(trimmed_start: &str) -> Option<char> {
    if trimmed_start.starts_with("```") {
        Some('`')
    } else if trimmed_start.starts_with("~~~") {
        Some('~')
    } else {
        None
    }
}

fn scan_markdown_links(line: &str) -> Vec<MarkdownLink> {
    let mut links = Vec::new();
    let mut i = 0usize;
    while i < line.len() {
        if line[i..].starts_with("](")
            && let Some(close_rel) = line[i + 2..].find(')')
        {
            let close = i + 2 + close_rel;
            if let Some(open) = line[..i].rfind('[') {
                let is_image = open > 0 && line.as_bytes()[open - 1] == b'!';
                let label = line[open + 1..i].to_string();
                let inner = line[i + 2..close].trim();
                if !inner.is_empty() {
                    let target = if let Some(rest) = inner.strip_prefix('<') {
                        rest.find('>')
                            .map(|gt| rest[..gt].to_string())
                            .unwrap_or_else(|| rest.to_string())
                    } else {
                        inner.split_whitespace().next().unwrap_or("").to_string()
                    };
                    if !target.is_empty() {
                        links.push(MarkdownLink {
                            label,
                            target,
                            is_image,
                        });
                    }
                }
                i = close + 1;
                continue;
            }
        }
        let ch = line[i..].chars().next().expect("char boundary");
        i += ch.len_utf8();
    }
    links
}

/// Extract inline Markdown links/images outside fenced code blocks. External
/// URLs are returned as-is; resolution filters them explicitly.
pub fn extract_markdown_links(text: &str) -> Vec<MarkdownLink> {
    let mut links = Vec::new();
    let mut in_fence = false;
    let mut fence: Option<char> = None;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if let Some(marker) = fence_marker(trimmed) {
            if in_fence {
                if fence == Some(marker) {
                    in_fence = false;
                    fence = None;
                }
            } else {
                in_fence = true;
                fence = Some(marker);
            }
            continue;
        }
        if in_fence {
            continue;
        }
        links.extend(scan_markdown_links(line));
    }
    links
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(high), Some(low)) = (hex_value(bytes[i + 1]), hex_value(bytes[i + 2]))
        {
            out.push((high << 4) | low);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| input.to_string())
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn has_uri_scheme(path: &str) -> bool {
    let Some(colon) = path.find(':') else {
        return false;
    };
    let scheme = &path[..colon];
    !scheme.is_empty()
        && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

fn dir_of(path: &str) -> &str {
    path.rsplit_once('/').map(|(dir, _)| dir).unwrap_or("")
}

fn normalize_join(base_dir: &str, relative: &str) -> Option<String> {
    let mut parts: Vec<&str> = if base_dir.is_empty() {
        Vec::new()
    } else {
        base_dir.split('/').collect()
    };
    for component in relative.split('/') {
        match component {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        return None;
    }
    let joined = parts.join("/");
    Some(joined.nfc().collect())
}

fn split_fragment(target: &str) -> (&str, Option<&str>) {
    match target.find('#') {
        Some(index) => (&target[..index], Some(&target[index + 1..])),
        None => (target, None),
    }
}

/// Resolve an inline Markdown link target against live vault paths.
///
/// Explicit rules only:
/// * pure `#fragment` and external URI schemes (`https:`, `mailto:`, ...) do
///   not resolve to vault files;
/// * `/path` is vault-root relative; `./path` and `../path` are relative to
///   the linking note's directory;
/// * any other `path` is checked as vault-root-relative and as relative to the
///   linking note; it resolves only if exactly one of those candidates exists
///   (two different existing candidates are ambiguous and stay unresolved).
///
/// Targets must include the real file extension (no implicit `.md` guessing).
pub fn resolve_markdown_link(
    target: &str,
    from_path: &str,
    live_paths: &BTreeSet<String>,
) -> Option<String> {
    let raw = target.trim();
    if raw.is_empty() {
        return None;
    }
    let (path_part_raw, _) = split_fragment(raw);
    if path_part_raw.is_empty() {
        return None;
    }
    let decoded = percent_decode(path_part_raw);
    let path_clean: String = decoded.nfc().collect();
    if has_uri_scheme(&path_clean) || path_clean.starts_with("//") {
        return None;
    }
    if let Some(rest) = path_clean.strip_prefix('/') {
        return normalize_join("", rest).filter(|candidate| live_paths.contains(candidate));
    }
    if path_clean.starts_with("./") || path_clean.starts_with("../") {
        return normalize_join(dir_of(from_path), &path_clean)
            .filter(|candidate| live_paths.contains(candidate));
    }
    let root = normalize_join("", &path_clean);
    let relative = normalize_join(dir_of(from_path), &path_clean);
    let mut existing: Vec<String> = Vec::new();
    for candidate in root.into_iter().chain(relative) {
        if live_paths.contains(&candidate) && !existing.contains(&candidate) {
            existing.push(candidate);
        }
    }
    if existing.len() == 1 {
        existing.into_iter().next()
    } else {
        None
    }
}

fn encode_markdown_path(path: &str) -> String {
    path.replace(' ', "%20")
}

fn relative_path(from_dir: &str, to_path: &str) -> String {
    let from: Vec<&str> = if from_dir.is_empty() {
        Vec::new()
    } else {
        from_dir.split('/').collect()
    };
    let to: Vec<&str> = to_path.split('/').collect();
    let mut common = 0usize;
    while common < from.len() && common < to.len() && from[common] == to[common] {
        common += 1;
    }
    let mut parts: Vec<String> = Vec::new();
    for _ in common..from.len() {
        parts.push("..".to_string());
    }
    for part in &to[common..] {
        parts.push((*part).to_string());
    }
    if parts.is_empty() {
        to_path.to_string()
    } else {
        parts.join("/")
    }
}

fn rewrite_wikilink_inner(
    inner: &str,
    old_path: &str,
    new_path: &str,
    live_before: &BTreeSet<String>,
) -> String {
    let (target_and_heading, alias) = match inner.find('|') {
        Some(index) => (&inner[..index], Some(&inner[index + 1..])),
        None => (inner, None),
    };
    let (target_part, heading) = match target_and_heading.find('#') {
        Some(index) => (
            &target_and_heading[..index],
            Some(&target_and_heading[index + 1..]),
        ),
        None => (target_and_heading, None),
    };
    let target_trimmed = target_part.trim();
    if resolve_link_target(target_trimmed, live_before).as_deref() != Some(old_path) {
        return inner.to_string();
    }
    let leading: String = target_part
        .chars()
        .take_while(|c| c.is_whitespace())
        .collect();
    let new_target = new_path.strip_suffix(".md").unwrap_or(new_path);
    let mut out = String::new();
    out.push_str(&leading);
    out.push_str(new_target);
    if let Some(heading) = heading {
        out.push('#');
        out.push_str(heading);
    }
    if let Some(alias) = alias {
        out.push('|');
        out.push_str(alias);
    }
    out
}

fn rewrite_markdown_destination(
    inner: &str,
    from_path: &str,
    old_path: &str,
    new_path: &str,
    live_before: &BTreeSet<String>,
) -> String {
    let trimmed_start = inner.trim_start();
    let leading = &inner[..inner.len() - trimmed_start.len()];
    let trimmed = trimmed_start.trim_end();
    let trailing = &trimmed_start[trimmed.len()..];
    if trimmed.is_empty() {
        return inner.to_string();
    }
    let (angle, target_start, target_end, suffix_start, inner_text) =
        if let Some(rest) = trimmed.strip_prefix('<') {
            let Some(gt) = rest.find('>') else {
                return inner.to_string();
            };
            (true, 1usize, 1 + gt, 1 + gt + 1, trimmed)
        } else {
            let split = trimmed.find(char::is_whitespace).unwrap_or(trimmed.len());
            (false, 0usize, split, split, trimmed)
        };
    let target_token = &inner_text[target_start..target_end];
    let suffix = &inner_text[suffix_start..];
    if resolve_markdown_link(target_token, from_path, live_before).as_deref() != Some(old_path) {
        return inner.to_string();
    }
    let (path_part, fragment) = split_fragment(target_token);
    let decoded_path = percent_decode(path_part);
    let mut new_path_part = if decoded_path.starts_with("./") || decoded_path.starts_with("../") {
        let relative = relative_path(dir_of(from_path), new_path);
        if decoded_path.starts_with("./") && !relative.starts_with('.') {
            format!("./{relative}")
        } else {
            relative
        }
    } else if decoded_path.starts_with('/') {
        format!("/{new_path}")
    } else {
        new_path.to_string()
    };
    if !angle {
        new_path_part = encode_markdown_path(&new_path_part);
    }
    let mut new_target = new_path_part;
    if let Some(fragment) = fragment {
        new_target.push('#');
        new_target.push_str(fragment);
    }
    let wrapped = if angle {
        format!("<{new_target}>")
    } else {
        new_target
    };
    format!("{leading}{wrapped}{suffix}{trailing}")
}

fn rewrite_line_links(
    line: &str,
    from_path: &str,
    old_path: &str,
    new_path: &str,
    live_before: &BTreeSet<String>,
) -> String {
    let mut out = String::with_capacity(line.len());
    let mut i = 0usize;
    while i < line.len() {
        if line[i..].starts_with("[[")
            && let Some(rel_end) = line[i + 2..].find("]]")
        {
            let end = i + 2 + rel_end;
            let inner = &line[i + 2..end];
            out.push_str("[[");
            out.push_str(&rewrite_wikilink_inner(
                inner,
                old_path,
                new_path,
                live_before,
            ));
            out.push_str("]]");
            i = end + 2;
            continue;
        }
        if line[i..].starts_with("](")
            && let Some(close_rel) = line[i + 2..].find(')')
            && line[..i].rfind('[').is_some()
        {
            let close = i + 2 + close_rel;
            let inner = &line[i + 2..close];
            out.push_str("](");
            out.push_str(&rewrite_markdown_destination(
                inner,
                from_path,
                old_path,
                new_path,
                live_before,
            ));
            out.push(')');
            i = close + 1;
            continue;
        }
        let ch = line[i..].chars().next().expect("char boundary");
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Rewrite wikilinks and inline Markdown links that resolve to `old_path` so
/// they point at `new_path`, preserving aliases, headings, fragments, titles,
/// angle-bracket destinations, relative-link style, and line endings. Fenced
/// code blocks are left untouched. `live_paths_before` is the live path set
/// before the rename (including `old_path`), so resolution is unambiguous.
pub fn rewrite_links(
    text: &str,
    from_path: &str,
    old_path: &str,
    new_path: &str,
    live_paths_before: &BTreeSet<String>,
) -> String {
    if old_path == new_path {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut in_fence = false;
    let mut fence: Option<char> = None;
    for line in text.split_inclusive('\n') {
        let (content, ending) = if let Some(stripped) = line.strip_suffix('\n') {
            if let Some(stripped) = stripped.strip_suffix('\r') {
                (stripped, "\r\n")
            } else {
                (stripped, "\n")
            }
        } else if let Some(stripped) = line.strip_suffix('\r') {
            (stripped, "\r")
        } else {
            (line, "")
        };
        let trimmed = content.trim_start();
        if let Some(marker) = fence_marker(trimmed) {
            if in_fence {
                if fence == Some(marker) {
                    in_fence = false;
                    fence = None;
                }
            } else {
                in_fence = true;
                fence = Some(marker);
            }
            out.push_str(content);
            out.push_str(ending);
            continue;
        }
        if in_fence {
            out.push_str(content);
        } else {
            out.push_str(&rewrite_line_links(
                content,
                from_path,
                old_path,
                new_path,
                live_paths_before,
            ));
        }
        out.push_str(ending);
    }
    out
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

#[cfg(test)]
mod markdown_and_rewrite_tests {
    use super::*;

    fn live(paths: &[&str]) -> BTreeSet<String> {
        paths.iter().map(|p| p.to_string()).collect()
    }

    #[test]
    fn extracts_inline_markdown_links_and_images_outside_fences() {
        let text = "\
See [Alpha](notes/alpha.md) and ![pic](img/pic.png \"title\").
Angle [Beta](<my note.md>) and external [web](https://example.com/a).
```
[ignored](inside.md)
```
[space](notes/space%20note.md#Heading)
";
        let links = extract_markdown_links(text);
        assert_eq!(
            links.iter().map(|l| l.target.as_str()).collect::<Vec<_>>(),
            vec![
                "notes/alpha.md",
                "img/pic.png",
                "my note.md",
                "https://example.com/a",
                "notes/space%20note.md#Heading"
            ]
        );
        assert_eq!(links[0].label, "Alpha");
        assert!(links[1].is_image);
        assert!(!links[0].is_image);
    }

    #[test]
    fn resolves_markdown_links_explicitly() {
        let files = live(&["notes/a.md", "notes/b.md", "shared.md", "other/shared.md"]);
        assert_eq!(
            resolve_markdown_link("notes/a.md", "index.md", &files).as_deref(),
            Some("notes/a.md")
        );
        assert_eq!(
            resolve_markdown_link("a.md", "notes/b.md", &files).as_deref(),
            Some("notes/a.md")
        );
        assert_eq!(
            resolve_markdown_link("./a.md#H", "notes/b.md", &files).as_deref(),
            Some("notes/a.md")
        );
        assert_eq!(
            resolve_markdown_link("../shared.md", "notes/b.md", &files).as_deref(),
            Some("shared.md")
        );
        assert_eq!(
            resolve_markdown_link("/notes/b.md", "index.md", &files).as_deref(),
            Some("notes/b.md")
        );
        assert_eq!(
            resolve_markdown_link(
                "notes/space%20note.md",
                "index.md",
                &live(&["notes/space note.md"])
            )
            .as_deref(),
            Some("notes/space note.md")
        );
        // Ambiguous: root and relative candidates both exist and differ.
        assert_eq!(
            resolve_markdown_link("shared.md", "other/a.md", &files),
            None
        );
        // External, anchor-only, missing and path-escape targets do not resolve.
        assert_eq!(
            resolve_markdown_link("https://example.com", "index.md", &files),
            None
        );
        assert_eq!(resolve_markdown_link("#heading", "index.md", &files), None);
        assert_eq!(
            resolve_markdown_link("../../escape.md", "notes/a.md", &files),
            None
        );
        assert_eq!(
            resolve_markdown_link("missing.md", "index.md", &files),
            None
        );
    }

    #[test]
    fn rewrites_wikilinks_and_markdown_links_on_rename() {
        let files = live(&["Alpha.md", "notes/other.md", "index.md", "archive/Alpha.md"]);
        let text = "\
Wikilinks: [[Alpha]], [[Alpha#Heading|Alias]], [[Alpha.md]], [[missing]].
Markdown: [root](Alpha.md \"title\"), [rel](./Alpha.md#Part), [angle](<Alpha.md>).
Other note: [[notes/other]] [other](notes/other.md)
```
[[Alpha]] and [code](Alpha.md)
```
[[Alpha]]
";
        let rewritten = rewrite_links(text, "index.md", "Alpha.md", "archive/Alpha.md", &files);
        assert!(rewritten.contains("Wikilinks: [[archive/Alpha]], [[archive/Alpha#Heading|Alias]], [[archive/Alpha]], [[missing]]."), "{rewritten}");
        assert!(rewritten.contains("Markdown: [root](archive/Alpha.md \"title\"), [rel](./archive/Alpha.md#Part), [angle](<archive/Alpha.md>)."), "{rewritten}");
        assert!(
            rewritten.contains("Other note: [[notes/other]] [other](notes/other.md)"),
            "{rewritten}"
        );
        // Fenced code stays byte-identical.
        assert!(
            rewritten.contains("```\n[[Alpha]] and [code](Alpha.md)\n```"),
            "{rewritten}"
        );

        // A note in a subfolder gets a relative markdown link when the original was relative.
        let from_notes = "[up](../Alpha.md) and [[../Alpha]] and [root](Alpha.md)";
        let live_files = live(&["Alpha.md", "notes/other.md", "archive/Alpha.md"]);
        let rewritten = rewrite_links(
            from_notes,
            "notes/other.md",
            "Alpha.md",
            "archive/Alpha.md",
            &live_files,
        );
        assert!(
            rewritten.contains("[up](../archive/Alpha.md)"),
            "{rewritten}"
        );
        assert!(
            rewritten.contains("[root](archive/Alpha.md)"),
            "{rewritten}"
        );
    }

    #[test]
    fn rewrite_leaves_ambiguous_or_external_links_alone() {
        let files = live(&["a/dup.md", "b/dup.md", "target.md"]);
        let text = "[[dup]] [x](https://example.com) [y](dup.md)";
        assert_eq!(
            rewrite_links(text, "index.md", "a/dup.md", "c/dup.md", &files),
            text
        );
    }

    #[test]
    fn rewrite_percent_encodes_spaces_and_preserves_line_endings() {
        let files = live(&["old name.md", "new name.md"]);
        let text = "line1 [x](old%20name.md)\r\nline2 [[old name]]\r\n";
        let rewritten = rewrite_links(text, "index.md", "old name.md", "new name.md", &files);
        assert_eq!(
            rewritten,
            "line1 [x](new%20name.md)\r\nline2 [[new name]]\r\n"
        );
    }
}
