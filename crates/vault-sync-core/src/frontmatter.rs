//! Minimal, explicit Obsidian-style YAML frontmatter helpers.
//!
//! This is deliberately not a general YAML parser. It recognizes the common
//! top-level scalar fields (`key: value`), inline tag lists (`tags: [a, b]`),
//! and block tag lists (`tags:` followed by `- tag` lines). Anything nested or
//! unsupported is ignored, never guessed. The same pure code is exported to
//! the Obsidian plugin through WASM.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrontmatterInfo {
    pub present: bool,
    pub fields: BTreeMap<String, String>,
    pub title: Option<String>,
    pub tags: Vec<String>,
}

fn next_line(text: &str) -> (&str, &str) {
    match text.find('\n') {
        Some(index) => {
            let line = &text[..index];
            let line = line.strip_suffix('\r').unwrap_or(line);
            (line, &text[index + 1..])
        }
        None => (text.strip_suffix('\r').unwrap_or(text), ""),
    }
}

/// Split a leading frontmatter block from the Markdown body.
///
/// Requires an opening line that is exactly `---` and a closing line that is
/// exactly `---` or `...`. Returns the inner frontmatter text (line endings
/// preserved) and the body after the closing line's newline.
pub fn split_frontmatter(text: &str) -> Option<(&str, &str)> {
    if text.is_empty() {
        return None;
    }
    let (first, rest) = next_line(text);
    if first != "---" {
        return None;
    }
    let mut cursor = rest;
    let mut consumed = 0usize;
    loop {
        if cursor.is_empty() {
            return None;
        }
        let (line, after) = next_line(cursor);
        if line == "---" || line == "..." {
            return Some((&rest[..consumed], after));
        }
        consumed += cursor.len() - after.len();
        cursor = after;
    }
}

fn unquote(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.len() >= 2 {
        let bytes = trimmed.as_bytes();
        let first = bytes[0];
        let last = bytes[bytes.len() - 1];
        if (first == b'"' && last == b'"') || (first == b'\'' && last == b'\'') {
            return trimmed[1..trimmed.len() - 1].to_string();
        }
    }
    trimmed.to_string()
}

fn parse_inline_tags(value: &str) -> Vec<String> {
    let trimmed = value.trim();
    let inner = trimmed
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(trimmed);
    if inner.trim().is_empty() {
        return Vec::new();
    }
    let mut tags = Vec::new();
    for part in inner.split(',') {
        let tag = unquote(part).trim_start_matches('#').to_string();
        let tag = tag.trim().to_string();
        if !tag.is_empty() && !tags.contains(&tag) {
            tags.push(tag);
        }
    }
    tags
}

/// Parse the supported subset of frontmatter into explicit fields.
pub fn parse_frontmatter(text: &str) -> FrontmatterInfo {
    let Some((raw, _)) = split_frontmatter(text) else {
        return FrontmatterInfo::default();
    };
    let mut fields = BTreeMap::new();
    let mut tags: Vec<String> = Vec::new();
    let mut collecting_tags = false;

    for raw_line in raw.lines() {
        let line = raw_line.trim_end_matches('\r');
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indented = line.starts_with(' ') || line.starts_with('\t');
        if indented {
            if collecting_tags && let Some(item) = trimmed.strip_prefix("- ") {
                let tag = unquote(item).trim_start_matches('#').trim().to_string();
                if !tag.is_empty() && !tags.contains(&tag) {
                    tags.push(tag);
                }
            }
            continue;
        }
        collecting_tags = false;
        let Some((key, value)) = trimmed.split_once(':') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() || key.contains(char::is_whitespace) {
            continue;
        }
        let value = value.trim();
        let key_lower = key.to_ascii_lowercase();
        if key_lower == "tags" || key_lower == "tag" {
            if value.is_empty() {
                collecting_tags = true;
            } else {
                for tag in parse_inline_tags(value) {
                    if !tags.contains(&tag) {
                        tags.push(tag);
                    }
                }
            }
            continue;
        }
        if value.is_empty() {
            continue;
        }
        fields.insert(key.to_string(), unquote(value));
    }

    let title = fields
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case("title"))
        .map(|(_, value)| value.clone())
        .filter(|value| !value.is_empty());

    FrontmatterInfo {
        present: true,
        fields,
        title,
        tags,
    }
}

fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .chars()
            .all(|c| !c.is_whitespace() && c != ':' && !c.is_control())
}

/// Set or replace one top-level scalar field in frontmatter.
///
/// Returns `None` for an invalid key or a value containing a newline. Existing
/// lines (including unsupported/nested YAML) are preserved untouched. If no
/// frontmatter exists, a block is prepended with `\n` endings.
pub fn set_frontmatter_field(text: &str, key: &str, value: &str) -> Option<String> {
    if !valid_key(key) || value.contains('\n') || value.contains('\r') {
        return None;
    }
    let entry = format!("{key}: {value}");
    if let Some((raw, body)) = split_frontmatter(text) {
        // Reconstruct using the original opening/closing text to preserve the
        // body and any original fence style.
        let opening_len = text.find('\n').map(|idx| idx + 1)?;
        let opening = &text[..opening_len];
        let raw_start = opening_len;
        let raw_end = raw_start + raw.len();
        let closing_and_body = &text[raw_end..];

        let mut replaced = false;
        let mut new_raw = String::new();
        for line in raw.split_inclusive('\n') {
            let content = line.trim_end_matches('\n').trim_end_matches('\r');
            let ending = &line[content.len()..];
            let is_top_level = !content.starts_with(' ') && !content.starts_with('\t');
            let matches_key = is_top_level
                && content
                    .split_once(':')
                    .map(|(existing, _)| existing.trim() == key)
                    .unwrap_or(false);
            if matches_key && !replaced {
                new_raw.push_str(&entry);
                new_raw.push_str(if ending.is_empty() { "\n" } else { ending });
                replaced = true;
            } else {
                new_raw.push_str(line);
            }
        }
        if !replaced {
            if !new_raw.is_empty() && !new_raw.ends_with('\n') {
                new_raw.push('\n');
            }
            new_raw.push_str(&entry);
            new_raw.push('\n');
        }
        let _ = body;
        Some(format!("{opening}{new_raw}{closing_and_body}"))
    } else {
        let body = text.strip_prefix('\u{feff}').unwrap_or(text);
        let bom = if text.starts_with('\u{feff}') {
            "\u{feff}"
        } else {
            ""
        };
        Some(format!("{bom}---\n{entry}\n---\n{body}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_only_well_formed_frontmatter() {
        assert_eq!(
            split_frontmatter("---\ntags: [a]\n---\nbody\n"),
            Some(("tags: [a]\n", "body\n"))
        );
        assert_eq!(
            split_frontmatter("---\r\nkey: v\r\n...\r\nbody"),
            Some(("key: v\r\n", "body"))
        );
        assert_eq!(split_frontmatter("---\n---\n"), Some(("", "")));
        assert_eq!(split_frontmatter("no frontmatter\n---\n"), None);
        assert_eq!(split_frontmatter("---\nunclosed\n"), None);
        assert_eq!(split_frontmatter("---\n"), None);
        assert_eq!(split_frontmatter(""), None);
        // A horizontal rule later in the body is not frontmatter.
        assert_eq!(split_frontmatter("body\n---\ntags: x\n---\n"), None);
    }

    #[test]
    fn parses_title_tags_and_scalar_fields() {
        let text = "---\n\
title: \"My Note\"\n\
tags: [alpha, \"#beta\", alpha]\n\
status: draft\n\
nested:\n\
  child: ignored\n\
---\n\
Body\n";
        let info = parse_frontmatter(text);
        assert!(info.present);
        assert_eq!(info.title.as_deref(), Some("My Note"));
        assert_eq!(info.tags, vec!["alpha", "beta"]);
        assert_eq!(info.fields.get("status").map(String::as_str), Some("draft"));
        assert!(!info.fields.contains_key("nested"));

        let block = "---\ntags:\n  - one\n  - '#two'\ntag: three\n---\n";
        let info = parse_frontmatter(block);
        assert_eq!(info.tags, vec!["one", "two", "three"]);
    }

    #[test]
    fn no_frontmatter_is_not_present() {
        let info = parse_frontmatter("# Just a note\n");
        assert!(!info.present);
        assert!(info.fields.is_empty());
        assert!(info.tags.is_empty());
        assert_eq!(info.title, None);
    }

    #[test]
    fn sets_and_replaces_frontmatter_fields() {
        let updated = set_frontmatter_field("hello\n", "title", "Hello").unwrap();
        assert_eq!(updated, "---\ntitle: Hello\n---\nhello\n");
        let updated = set_frontmatter_field(&updated, "status", "draft").unwrap();
        assert_eq!(updated, "---\ntitle: Hello\nstatus: draft\n---\nhello\n");
        let updated = set_frontmatter_field(&updated, "title", "New").unwrap();
        assert_eq!(updated, "---\ntitle: New\nstatus: draft\n---\nhello\n");
        // Unsupported nested lines are preserved.
        let text = "---\ntitle: A\nnested:\n  child: x\n---\nbody";
        let updated = set_frontmatter_field(text, "title", "B").unwrap();
        assert_eq!(updated, "---\ntitle: B\nnested:\n  child: x\n---\nbody");
        // CRLF opening is preserved for existing frontmatter.
        let text = "---\r\ntitle: A\r\n---\r\nbody";
        let updated = set_frontmatter_field(text, "title", "B").unwrap();
        assert!(updated.starts_with("---\r\ntitle: B\r\n---\r\nbody"));
    }

    #[test]
    fn rejects_invalid_frontmatter_updates() {
        assert_eq!(set_frontmatter_field("x", "", "v"), None);
        assert_eq!(set_frontmatter_field("x", "bad key", "v"), None);
        assert_eq!(set_frontmatter_field("x", "key", "a\nb"), None);
        assert_eq!(set_frontmatter_field("x", "key", "a\rb"), None);
    }
}
