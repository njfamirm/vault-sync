//! Safe FTS5 query construction with Persian normalization.
//!
//! Input is parsed into bare term runs and double-quoted exact phrases:
//! * Both sides are normalized with [`normalize_persian`] (Arabic letter
//!   folding, ZWNJ removal, diacritic/tatweel removal, digit and space folding).
//! * Bare terms become quoted prefix expressions (`"term"*`); a term run of
//!   two to five words is expanded to an OR over every adjacent-merged
//!   spelling, so `می رود` also matches `میرود`/`می‌رود` and `سلام دنیا` also
//!   matches the compound spelling `سلامدنیا`. Longer runs keep the plain AND
//!   form plus one fully-joined alternative.
//! * Quoted phrases are exact ordered phrases (`"beta gamma"`), also with
//!   Persian normalization applied to each word.
//! * Every token is alphanumeric-only inside double quotes, so user input can
//!   never inject FTS5 operators. Returns `None` when nothing is searchable.

use crate::core::text::normalize_persian;

const MAX_EXHAUSTIVE_TERMS: usize = 5;

#[derive(Debug, PartialEq, Eq)]
enum Segment {
    Terms(Vec<String>),
    Phrase(Vec<String>),
}

fn split_terms(normalized: &str) -> Vec<String> {
    normalized
        .split(|c: char| !c.is_alphanumeric())
        .filter(|term| !term.is_empty())
        .map(str::to_string)
        .collect()
}

fn parse_segments(raw: &str) -> Vec<Segment> {
    let mut segments = Vec::new();
    let mut chars = raw.chars();
    let mut bare = String::new();
    while let Some(ch) = chars.next() {
        if ch == '"' {
            let terms = split_terms(&normalize_persian(&bare));
            if !terms.is_empty() {
                segments.push(Segment::Terms(terms));
            }
            bare.clear();
            let mut phrase = String::new();
            for inner in chars.by_ref() {
                if inner == '"' {
                    break;
                }
                phrase.push(inner);
            }
            let terms = split_terms(&normalize_persian(&phrase));
            if !terms.is_empty() {
                segments.push(Segment::Phrase(terms));
            }
        } else {
            bare.push(ch);
        }
    }
    let terms = split_terms(&normalize_persian(&bare));
    if !terms.is_empty() {
        segments.push(Segment::Terms(terms));
    }
    segments
}

fn collect_partitions(
    terms: &[String],
    start: usize,
    current: &mut Vec<String>,
    out: &mut Vec<String>,
) {
    if start == terms.len() {
        out.push(
            current
                .iter()
                .map(|term| format!("\"{term}\"*"))
                .collect::<Vec<_>>()
                .join(" "),
        );
        return;
    }
    let mut joined = String::new();
    for end in start..terms.len() {
        joined.push_str(&terms[end]);
        current.push(joined.clone());
        collect_partitions(terms, end + 1, current, out);
        current.pop();
    }
}

/// Alternative spellings for a bare term run: every partition of the terms
/// into adjacent groups, each group concatenated into one prefix term.
fn term_alternatives(terms: &[String]) -> Vec<String> {
    match terms.len() {
        0 => Vec::new(),
        1 => vec![format!("\"{}\"*", terms[0])],
        n if n <= MAX_EXHAUSTIVE_TERMS => {
            let mut out = Vec::new();
            let mut current = Vec::new();
            collect_partitions(terms, 0, &mut current, &mut out);
            out.sort();
            out.dedup();
            out
        }
        _ => {
            let primary = terms
                .iter()
                .map(|term| format!("\"{term}\"*"))
                .collect::<Vec<_>>()
                .join(" ");
            let joined = terms.concat();
            vec![primary, format!("\"{joined}\"*")]
        }
    }
}

fn terms_expression(terms: &[String]) -> String {
    let alternatives = term_alternatives(terms);
    if alternatives.len() == 1 {
        alternatives[0].clone()
    } else {
        let ors = alternatives
            .iter()
            .map(|alt| format!("({alt})"))
            .collect::<Vec<_>>()
            .join(" OR ");
        format!("({ors})")
    }
}

fn phrase_expression(terms: &[String]) -> String {
    format!("\"{}\"", terms.join(" "))
}

/// Build a safe FTS5 MATCH expression from arbitrary user input.
pub fn build_fts_query(raw: &str) -> Option<String> {
    let segments = parse_segments(raw);
    if segments.is_empty() {
        return None;
    }
    let expressions: Vec<String> = segments
        .iter()
        .map(|segment| match segment {
            Segment::Terms(terms) => terms_expression(terms),
            Segment::Phrase(terms) => phrase_expression(terms),
        })
        .collect();
    Some(expressions.join(" "))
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
    fn single_and_multi_term_queries_are_quoted_and_safe() {
        assert_eq!(build_fts_query("hello").as_deref(), Some("\"hello\"*"));
        let query = build_fts_query("hello world").unwrap();
        assert!(query.contains("\"hello\"* \"world\"*"), "{query}");
        assert!(query.contains("OR (\"helloworld\"*)"), "{query}");
        let query = build_fts_query("  foo:bar (baz) \"qux\" OR NOT ").unwrap();
        assert!(query.contains("foo") && query.contains("baz"), "{query}");
        assert!(query.contains("\"qux\""), "{query}");
        assert!(
            query.contains("\"OR\"*") && query.contains("\"NOT\"*"),
            "{query}"
        );
        assert_eq!(build_fts_query("... !! ***"), None);
        assert_eq!(build_fts_query(""), None);
        assert_eq!(build_fts_query("\"\""), None);
    }

    #[test]
    fn quoted_phrases_are_exact_and_normalized() {
        assert_eq!(
            build_fts_query("\"beta gamma\"").as_deref(),
            Some("\"beta gamma\"")
        );
        assert_eq!(
            build_fts_query("سلام \"دنیای بزرگ\"").as_deref(),
            Some("\"سلام\"* \"دنیای بزرگ\"")
        );
        // Unclosed quote treats the remainder as a phrase.
        assert_eq!(
            build_fts_query("\"beta gamma").as_deref(),
            Some("\"beta gamma\"")
        );
    }

    #[test]
    fn persian_letters_and_zwnj_are_normalized() {
        assert_eq!(build_fts_query("كتاب").as_deref(), Some("\"کتاب\"*"));
        assert_eq!(build_fts_query("علي").as_deref(), Some("\"علی\"*"));
        assert_eq!(build_fts_query("می‌رود").as_deref(), Some("\"میرود\"*"));
        let spaced = build_fts_query("می رود").unwrap();
        assert!(spaced.contains("\"می\"* \"رود\"*"), "{spaced}");
        assert!(spaced.contains("\"میرود\"*"), "{spaced}");
        assert!(spaced.contains(" OR "), "{spaced}");
        assert_eq!(build_fts_query("\"می‌رود\"").as_deref(), Some("\"میرود\""));
    }

    #[test]
    fn long_term_runs_fall_back_to_and_plus_joined() {
        let raw = "one two three four five six";
        let query = build_fts_query(raw).unwrap();
        assert!(query.contains("\"one\"* \"two\"* \"three\"* \"four\"* \"five\"* \"six\"*"));
        assert!(query.contains("(\"onetwothreefourfivesix\"*)"));
    }

    #[test]
    fn title_uses_file_stem() {
        assert_eq!(title_from_path("notes/daily.md"), "daily");
        assert_eq!(title_from_path(".env"), ".env");
        assert_eq!(title_from_path("notes/کتاب.md"), "کتاب");
    }
}
