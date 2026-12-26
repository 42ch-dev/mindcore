//! Deterministic, zero-dependency lexical tokenizer for ASCII/Latin and CJK text.
//!
//! Non-CJK alphanumeric runs are split on non-alphanumeric or CJK boundaries and lowercased.
//! CJK ideograph runs emit overlapping character bigrams in order, falling back to a unigram
//! when a run contains a single character. No hash container is used, so output order is
//! identical across processes and platforms.

use std::collections::BTreeSet;

/// Maximum number of deduplicated query terms scored per lexical ranking call.
///
/// Bounding query terms prevents adversarial or oversized queries from multiplying scoring work
/// across every candidate row while preserving normal natural-language queries in full.
pub const MAX_QUERY_TERMS: usize = 128;

/// Returns `true` when `ch` is a CJK Unified or Compatibility Ideograph.
///
/// Covers CJK Unified Ideographs (`U+4E00..=U+9FFF`), Extension A (`U+3400..=U+4DBF`),
/// Extension B (`U+20000..=U+2A6DF`), and Compatibility Ideographs (`U+F900..=U+FAFF`).
/// Rarer supplementary extensions (C–I) and CJK punctuation are intentionally excluded.
#[must_use]
pub fn is_cjk_ideograph(ch: char) -> bool {
    matches!(
        ch,
        '\u{4E00}'..='\u{9FFF}'
            | '\u{3400}'..='\u{4DBF}'
            | '\u{20000}'..='\u{2A6DF}'
            | '\u{F900}'..='\u{FAFF}'
    )
}

/// Returns `true` when `term` consists of a single CJK ideograph character.
#[must_use]
pub fn is_single_cjk_term(term: &str) -> bool {
    let mut chars = term.chars();
    matches!((chars.next(), chars.next()), (Some(ch), None) if is_cjk_ideograph(ch))
}

/// Splits `text` into deterministic lowercase tokens preserving order and duplicates.
///
/// Non-CJK alphanumeric runs split on non-alphanumeric or CJK boundaries and are lowercased.
/// CJK ideograph runs emit overlapping 2-character bigrams, or a single unigram when the run
/// has length 1.
#[must_use]
pub fn tokenize(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut word = String::new();
    let mut cjk = Vec::new();

    for ch in text.chars() {
        if is_cjk_ideograph(ch) {
            flush_word(&mut word, &mut tokens);
            cjk.push(ch);
        } else if ch.is_alphanumeric() {
            flush_cjk(&mut cjk, &mut tokens);
            word.push(ch);
        } else {
            flush_word(&mut word, &mut tokens);
            flush_cjk(&mut cjk, &mut tokens);
        }
    }

    flush_word(&mut word, &mut tokens);
    flush_cjk(&mut cjk, &mut tokens);
    tokens
}

/// Returns the deduplicated tokens of `text` in first-seen order.
#[must_use]
pub fn query_terms(text: &str) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut terms = Vec::new();
    for token in tokenize(text) {
        if seen.insert(token.clone()) {
            terms.push(token);
        }
    }
    terms
}

fn flush_word(word: &mut String, tokens: &mut Vec<String>) {
    if !word.is_empty() {
        tokens.push(word.to_lowercase());
        word.clear();
    }
}

fn flush_cjk(cjk: &mut Vec<char>, tokens: &mut Vec<String>) {
    match cjk.as_slice() {
        [] => {}
        [single] => {
            tokens.push(single.to_string());
        }
        chars => {
            for window in chars.windows(2) {
                let mut bigram = String::with_capacity(window[0].len_utf8() + window[1].len_utf8());
                bigram.push(window[0]);
                bigram.push(window[1]);
                tokens.push(bigram);
            }
        }
    }
    cjk.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vec_str(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    #[test]
    fn english_splits_on_non_alphanumeric_and_lowercases() {
        assert_eq!(
            tokenize("Hello, WORLD! v2_test"),
            vec_str(&["hello", "world", "v2", "test"])
        );
        assert_eq!(
            query_terms("Hello hello WORLD"),
            vec_str(&["hello", "world"])
        );
    }

    #[test]
    fn chinese_multichar_emits_overlapping_bigrams() {
        assert_eq!(tokenize("发布策略"), vec_str(&["发布", "布策", "策略"]));
        assert_eq!(query_terms("发布策略"), vec_str(&["发布", "布策", "策略"]));
    }

    #[test]
    fn single_char_cjk_emits_unigram() {
        assert_eq!(tokenize("策"), vec_str(&["策"]));
        assert_eq!(query_terms("策"), vec_str(&["策"]));
        assert!(is_single_cjk_term("策"));
        assert!(!is_single_cjk_term("策略"));
        assert!(!is_single_cjk_term("a"));
        assert!(!is_single_cjk_term(""));
    }

    #[test]
    fn mixed_route_a_lite_and_cjk() {
        assert_eq!(
            tokenize("Route A-lite 并发写入"),
            vec_str(&["route", "a", "lite", "并发", "发写", "写入"])
        );
        assert_eq!(
            query_terms("Route A-lite 并发写入"),
            vec_str(&["route", "a", "lite", "并发", "发写", "写入"])
        );
    }

    #[test]
    fn adjacent_ascii_and_cjk_split_cleanly() {
        assert_eq!(
            tokenize("v2发布策略ok"),
            vec_str(&["v2", "发布", "布策", "策略", "ok"])
        );
    }

    #[test]
    fn cjk_punctuation_splits_runs() {
        assert_eq!(tokenize("你好，世界！"), vec_str(&["你好", "世界"]));
    }

    #[test]
    fn cjk_extension_a_b_and_compat_ideographs_are_recognized() {
        assert!(is_cjk_ideograph('\u{3400}'));
        assert!(is_cjk_ideograph('\u{4E00}'));
        assert!(is_cjk_ideograph('\u{F900}'));
        assert!(is_cjk_ideograph('\u{20000}'));
        assert!(!is_cjk_ideograph('a'));
        assert!(!is_cjk_ideograph('1'));
        assert!(!is_cjk_ideograph('，'));
        assert_eq!(
            tokenize("\u{20000}\u{20001}\u{3400}"),
            vec_str(&["\u{20000}\u{20001}", "\u{20001}\u{3400}"])
        );
    }

    #[test]
    fn empty_and_punctuation_produce_no_tokens() {
        assert!(tokenize("").is_empty());
        assert!(tokenize("   ...---!!!，，。 ").is_empty());
        assert!(query_terms("").is_empty());
    }

    #[test]
    fn query_terms_deduplicates_in_first_seen_order_and_is_deterministic() {
        let input = "策略 Route 并发写入 route 策略 并发";
        let first = query_terms(input);
        let second = query_terms(input);
        assert_eq!(first, second);
        assert_eq!(first, vec_str(&["策略", "route", "并发", "发写", "写入"]));
        assert_eq!(
            tokenize(input),
            vec_str(&[
                "策略", "route", "并发", "发写", "写入", "route", "策略", "并发"
            ])
        );
    }
}
