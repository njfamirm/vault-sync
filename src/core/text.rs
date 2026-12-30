//! Persian/Arabic search normalization shared by indexing and query building.
//!
//! Rules (explicit and stable):
//! * Unicode NFC first, then character folding:
//!   - Arabic yeh `ي`, alef maksura `ى`, Farsi yeh `ی` -> `ی` (U+06CC)
//!   - Arabic kaf `ك`, keheh `ک` -> `ک` (U+06A9)
//!   - teh marbuta `ة`, heh with yeh above `ۀ` -> `ه` (U+0647)
//!   - alef variants `آ أ إ ٱ` -> `ا` (U+0627)
//! * Diacritics/harakat, tatweel, ZWNJ/ZWJ and other zero-width format
//!   controls are removed (ZWNJ joins the two parts: `می‌رود` -> `میرود`).
//! * Persian (`۰-۹`) and Arabic-Indic (`٠-٩`) digits become ASCII `0-9`.
//! * All whitespace runs collapse to one ASCII space and are trimmed.

use unicode_normalization::UnicodeNormalization;

fn is_removed(c: char) -> bool {
    matches!(
        c,
        '\u{0640}' // tatweel
            | '\u{0610}'..='\u{061A}'
            | '\u{064B}'..='\u{065F}'
            | '\u{0670}'
            | '\u{06D6}'..='\u{06DC}'
            | '\u{06DF}'..='\u{06E4}'
            | '\u{06E7}'..='\u{06E8}'
            | '\u{06EA}'..='\u{06ED}'
            | '\u{200B}' // zero width space
            | '\u{200C}' // ZWNJ
            | '\u{200D}' // ZWJ
            | '\u{200E}' // LRM
            | '\u{200F}' // RLM
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

fn fold_char(c: char) -> Option<char> {
    if is_removed(c) {
        return None;
    }
    let folded = match c {
        '\u{064A}' | '\u{0649}' | '\u{06CC}' => '\u{06CC}', // ی
        '\u{0643}' | '\u{06A9}' => '\u{06A9}',              // ک
        '\u{0629}' | '\u{06C0}' => '\u{0647}',              // ه
        '\u{0622}' | '\u{0623}' | '\u{0625}' | '\u{0671}' => '\u{0627}', // ا
        '\u{06F0}'..='\u{06F9}' => char::from_digit(c as u32 - 0x06F0, 10).unwrap_or(c),
        '\u{0660}'..='\u{0669}' => char::from_digit(c as u32 - 0x0660, 10).unwrap_or(c),
        other => other,
    };
    Some(folded)
}

/// Normalize Persian/Arabic text for search indexing and querying.
pub fn normalize_persian(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut pending_space = false;
    for ch in input.nfc() {
        let Some(folded) = fold_char(ch) else {
            continue;
        };
        if folded.is_whitespace() {
            if !out.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.push(folded);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_arabic_letters_to_persian() {
        // "كتاب علي مدرسة" (Arabic kaf/yeh/teh marbuta) -> Persian forms.
        assert_eq!(normalize_persian("كتاب علي مدرسة"), "کتاب علی مدرسه");
        assert_eq!(normalize_persian("کتاب علی مدرسه"), "کتاب علی مدرسه");
        assert_eq!(normalize_persian("خانۀ من"), "خانه من");
        assert_eq!(normalize_persian("آب أإٱ"), "اب ااا");
    }

    #[test]
    fn removes_zwnj_and_collapses_whitespace() {
        assert_eq!(normalize_persian("  می‌رود\t به   خانه "), "میرود به خانه");
        assert_eq!(normalize_persian("می رود"), "می رود");
        assert_eq!(normalize_persian("میرود"), "میرود");
        // ZWJ, zero-width space and BOM are dropped as well.
        assert_eq!(normalize_persian("a\u{200D}b\u{200B}c\u{FEFF}d"), "abcd");
        assert_eq!(normalize_persian(" \n\t "), "");
    }

    #[test]
    fn removes_diacritics_and_tatweel() {
        assert_eq!(normalize_persian("كَتَبَ كـــتاب"), "کتب کتاب");
        assert_eq!(normalize_persian("مُحَمَّد"), "محمد");
        assert_eq!(normalize_persian("سَلامٌ"), "سلام");
    }

    #[test]
    fn normalizes_digits() {
        assert_eq!(normalize_persian("سال ۱۴۰۵ و ٢٠٢٦"), "سال 1405 و 2026");
        assert_eq!(normalize_persian("۱۲۳۴۵۶۷۸۹۰"), "1234567890");
    }

    #[test]
    fn normalizes_to_nfc_first() {
        // NFD "é" composed to NFC; Persian letters unaffected.
        assert_eq!(normalize_persian("cafe\u{0301}"), "café");
    }
}
