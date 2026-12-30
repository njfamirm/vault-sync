/// Build a safe FTS5 MATCH expression from arbitrary user input.
///
/// The input is split into alphanumeric terms; every term is wrapped in double
/// quotes with a trailing `*` for prefix matching, and terms are combined with
/// implicit AND. Input punctuation can therefore never be interpreted as FTS5
/// syntax. Returns `None` when there is nothing searchable.
pub fn build_fts_query(raw: &str) -> Option<String> {
    let mut terms: Vec<String> = Vec::new();
    let mut current = String::new();
    for ch in raw.chars() {
        if ch.is_alphanumeric() {
            current.push(ch);
        } else if !current.is_empty() {
            terms.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        terms.push(current);
    }
    if terms.is_empty() {
        return None;
    }
    Some(
        terms
            .iter()
            .map(|term| format!("\"{term}\"*"))
            .collect::<Vec<_>>()
            .join(" "),
    )
}

/// File title used for FTS indexing and display: the file stem of the path.
pub fn title_from_path(path: &str) -> String {
    std::path::Path::new(path)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_every_term_and_strips_syntax() {
        assert_eq!(
            build_fts_query("hello world").as_deref(),
            Some("\"hello\"* \"world\"*")
        );
        assert_eq!(
            build_fts_query("  foo:bar (baz) \"qux\" OR NOT ").as_deref(),
            Some("\"foo\"* \"bar\"* \"baz\"* \"qux\"* \"OR\"* \"NOT\"*")
        );
        assert_eq!(
            build_fts_query("سلام دنیا").as_deref(),
            Some("\"سلام\"* \"دنیا\"*")
        );
        assert_eq!(build_fts_query("... !! ***"), None);
        assert_eq!(build_fts_query(""), None);
    }

    #[test]
    fn title_uses_file_stem() {
        assert_eq!(title_from_path("notes/daily.md"), "daily");
        assert_eq!(title_from_path(".env"), ".env");
    }
}
