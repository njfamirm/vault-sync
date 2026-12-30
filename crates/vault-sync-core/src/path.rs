use std::path::{Path, PathBuf};

use thiserror::Error;
use unicode_normalization::UnicodeNormalization;

pub const MAX_PATH_LEN: usize = 1024;
pub const MAX_COMPONENT_LEN: usize = 255;

/// Components that are never part of the synced namespace. They are either
/// client-local state, trash, VCS metadata, or OS noise.
pub const RESERVED_COMPONENTS: [&str; 4] = [".vault-sync", ".trash", ".git", ".DS_Store"];

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum PathError {
    #[error("path is empty")]
    Empty,
    #[error("path is too long")]
    TooLong,
    #[error("invalid path component: {0}")]
    InvalidComponent(String),
    #[error("path contains a reserved component: {0}")]
    Reserved(String),
    #[error("path resolves through a symlink: {0}")]
    Symlink(String),
}

/// Normalize a vault-relative path to Unicode NFC and validate its shape.
///
/// This is purely syntactic: it never consults the filesystem. Rules:
/// * non-empty, at most 1024 bytes, each component at most 255 bytes
/// * no NUL/control characters, no backslashes, no leading or trailing `/`
/// * no empty, `.` or `..` components
/// * NFC normalization (so macOS NFD names and Linux NFC names map to one key)
pub fn normalize_rel_path(input: &str) -> Result<String, PathError> {
    let normalized: String = input.nfc().collect();
    if normalized.is_empty() {
        return Err(PathError::Empty);
    }
    if normalized.len() > MAX_PATH_LEN {
        return Err(PathError::TooLong);
    }
    if normalized.chars().any(|c| c == '\0' || c.is_control()) {
        return Err(PathError::InvalidComponent(
            "control characters are not allowed".into(),
        ));
    }
    if normalized.contains('\\') {
        return Err(PathError::InvalidComponent(
            "backslashes are not allowed".into(),
        ));
    }
    if normalized.starts_with('/') || normalized.ends_with('/') {
        return Err(PathError::InvalidComponent(
            "leading or trailing slash".into(),
        ));
    }
    for component in normalized.split('/') {
        if component.is_empty() || component == "." || component == ".." {
            return Err(PathError::InvalidComponent(component.to_string()));
        }
        if component.len() > MAX_COMPONENT_LEN {
            return Err(PathError::TooLong);
        }
    }
    Ok(normalized)
}

/// True when any path component is in `RESERVED_COMPONENTS`.
pub fn is_reserved_path(normalized: &str) -> bool {
    normalized
        .split('/')
        .any(|component| RESERVED_COMPONENTS.contains(&component))
}

/// Normalize and reject reserved/internal components. Use this at every API
/// boundary that accepts a user-supplied vault path.
pub fn validate_user_path(input: &str) -> Result<String, PathError> {
    let normalized = normalize_rel_path(input)?;
    if is_reserved_path(&normalized) {
        return Err(PathError::Reserved(normalized));
    }
    Ok(normalized)
}

/// Vault identifiers are short slugs so they are safe in URLs and paths:
/// 1-32 chars, lowercase ASCII letters/digits/`_`/`-`, starting alphanumeric.
pub fn is_valid_vault_id(id: &str) -> bool {
    let mut chars = id.chars();
    match chars.next() {
        Some(c) if c.is_ascii_lowercase() || c.is_ascii_digit() => {}
        _ => return false,
    }
    id.len() <= 32
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// True for directory/file names that local scanning must skip.
pub fn is_ignored_component(name: &str) -> bool {
    RESERVED_COMPONENTS.contains(&name)
}

/// Join a validated vault-relative path onto `root`, refusing to traverse or
/// write through symlinks. Existing components are checked with
/// `symlink_metadata`; non-existent components are allowed (for new files).
pub fn safe_join(root: &Path, rel: &str) -> Result<PathBuf, PathError> {
    let normalized = validate_user_path(rel)?;
    let mut current = root.to_path_buf();
    for component in normalized.split('/') {
        current.push(component);
        if let Ok(meta) = std::fs::symlink_metadata(&current)
            && meta.file_type().is_symlink()
        {
            return Err(PathError::Symlink(normalized));
        }
    }
    Ok(current)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_normal_paths_and_nfc_normalizes() {
        assert_eq!(
            normalize_rel_path("notes/daily.md").unwrap(),
            "notes/daily.md"
        );
        assert_eq!(
            validate_user_path("a b/c-d_e.txt").unwrap(),
            "a b/c-d_e.txt"
        );
        // "e" + combining acute accent (NFD) -> "é" (NFC)
        let nfd = "cafe\u{0301}.md";
        let nfc = "caf\u{00e9}.md";
        assert_eq!(validate_user_path(nfd).unwrap(), nfc);
    }

    #[test]
    fn rejects_traversal_absolute_and_weird_paths() {
        for bad in [
            "",
            ".",
            "..",
            "../secret",
            "a/../../secret",
            "/etc/passwd",
            "a//b",
            "a/./b",
            "a/",
            "a\\b",
            "a\0b",
            "line\nbreak",
            "a/.vault-sync/state.json",
            ".trash/x",
            "sub/.git/config",
            "dir/.DS_Store",
        ] {
            assert!(
                validate_user_path(bad).is_err(),
                "expected {bad:?} to be rejected"
            );
        }
        assert!(normalize_rel_path("a/b").is_ok());
    }

    #[test]
    fn rejects_long_paths_and_components() {
        let long_component = "a".repeat(MAX_COMPONENT_LEN + 1);
        assert!(normalize_rel_path(&long_component).is_err());
        let long_path = vec!["abcd"; 300].join("/");
        assert!(normalize_rel_path(&long_path).is_err());
    }

    #[test]
    fn safe_join_rejects_symlink_escape() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret.txt"), "x").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(outside.path(), dir.path().join("link")).unwrap();
        let err = safe_join(dir.path(), "link/secret.txt").unwrap_err();
        assert!(matches!(err, PathError::Symlink(_)));
        assert!(safe_join(dir.path(), "fresh/file.md").is_ok());
    }
}
