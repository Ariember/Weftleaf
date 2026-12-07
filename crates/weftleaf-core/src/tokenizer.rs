//! Dictionary-free CJK (unigram + bigram), English, and code-identifier lexical tokenizer
//! for SQLite FTS5 indexing and original-text highlight verification (spec section 12.2).

use std::collections::HashSet;

/// Returns true if `c` is a CJK Unified Ideograph or compatibility ideograph.
#[inline]
pub fn is_cjk_ideograph(c: char) -> bool {
    let cp = c as u32;
    matches!(
        cp,
        0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0x20000..=0x2A6DF
            | 0x2A700..=0x2B73F
            | 0x2B740..=0x2B81F
            | 0x2B820..=0x2CEAF
            | 0x2CEB0..=0x2EBEF
            | 0x30000..=0x323AF
    )
}

/// Tokenizes arbitrary text for indexing into SQLite FTS5 using a single pre-allocated output buffer:
/// - Continuous Han runs emit every single character (unigram) and every adjacent pair (bigram).
/// - Latin/alphanumeric words emit their lowercased full identifier (`snake_case` preserved with `_`),
///   plus split sub-tokens across `snake_case`, `camelCase`, `PascalCase`, and digit transitions.
pub fn tokenize_for_index(input: &str) -> String {
    let mut out = String::with_capacity(input.len().saturating_mul(2).max(32));
    let mut cjk_run: Vec<char> = Vec::new();
    let mut word_buf = String::new();

    let push_sep = |out: &mut String| {
        if !out.is_empty() {
            out.push(' ');
        }
    };

    let flush_cjk = |run: &mut Vec<char>, out: &mut String| {
        if run.is_empty() {
            return;
        }
        for &ch in run.iter() {
            push_sep(out);
            out.push(ch);
        }
        for pair in run.windows(2) {
            push_sep(out);
            out.push(pair[0]);
            out.push(pair[1]);
        }
        run.clear();
    };

    let flush_word = |buf: &mut String, out: &mut String| {
        if buf.is_empty() {
            return;
        }
        let lower = normalize_word_for_fts(buf);
        let trimmed = lower.trim_matches('_');
        if !trimmed.is_empty() {
            push_sep(out);
            out.push_str(trimmed);
            for part in split_identifier_parts(buf) {
                if part != trimmed {
                    push_sep(out);
                    out.push_str(&part);
                }
            }
        }
        buf.clear();
    };

    for ch in input.chars() {
        if is_cjk_ideograph(ch) {
            flush_word(&mut word_buf, &mut out);
            cjk_run.push(ch);
        } else if ch.is_alphanumeric() || ch == '_' {
            flush_cjk(&mut cjk_run, &mut out);
            word_buf.push(ch);
        } else {
            flush_cjk(&mut cjk_run, &mut out);
            flush_word(&mut word_buf, &mut out);
        }
    }

    flush_cjk(&mut cjk_run, &mut out);
    flush_word(&mut word_buf, &mut out);
    out
}

/// Extracts code-symbol and path/identifier tokens for the boosted `symbol_tokens` FTS5 column.
pub fn extract_symbol_tokens(input: &str) -> String {
    let mut tokens: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    // Known multi-character code/Markdown operators mapped to safe FTS5 tokens.
    const SYMBOL_MAP: &[(&str, &str)] = &[
        ("![[", "sym_wiki_embed"),
        ("[[", "sym_wiki_link"),
        ("]]", "sym_wiki_close"),
        ("::", "sym_double_colon"),
        ("->", "sym_arrow"),
        ("=>", "sym_fat_arrow"),
        ("++", "sym_plus_plus"),
        ("--", "sym_minus_minus"),
        ("==", "sym_eq_eq"),
        ("!=", "sym_not_eq"),
        ("&&", "sym_and_and"),
        ("||", "sym_or_or"),
        ("b3:", "sym_blake3"),
    ];
    for (needle, sym_tok) in SYMBOL_MAP {
        if input.contains(needle) && seen.insert((*sym_tok).to_string()) {
            tokens.push((*sym_tok).to_string());
        }
    }

    // Extract snake_case, camelCase, PascalCase, and scoped identifiers (e.g., `foo_bar`, `SourceRevision`).
    let mut ident = String::new();
    let flush_ident = |ident: &mut String, tokens: &mut Vec<String>, seen: &mut HashSet<String>| {
        if ident.is_empty() {
            return;
        }
        let has_underscore = ident.contains('_');
        let has_upper = ident.chars().any(|c| c.is_ascii_uppercase());
        let has_lower = ident.chars().any(|c| c.is_ascii_lowercase());
        if has_underscore || (has_upper && has_lower) {
            let lowered = ident.to_ascii_lowercase();
            if seen.insert(lowered.clone()) {
                tokens.push(lowered);
            }
            for part in split_identifier_parts(ident) {
                if seen.insert(part.clone()) {
                    tokens.push(part);
                }
            }
        }
        ident.clear();
    };

    for ch in input.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            ident.push(ch);
        } else {
            flush_ident(&mut ident, &mut tokens, &mut seen);
        }
    }
    flush_ident(&mut ident, &mut tokens, &mut seen);

    tokens.join(" ")
}

/// Parsed user search query containing safe FTS5 terms plus literal fragments for original-text verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedQuery {
    pub raw: String,
    /// Quoted FTS5 MATCH expression (safe against operator injection), or `None` if query had only bare punctuation.
    pub fts_match: Option<String>,
    /// Literal lowercased terms extracted from the original query for post-verification & highlighting.
    pub literal_terms: Vec<String>,
    /// Explicit quoted phrases `"..."` requested by the user.
    pub exact_phrases: Vec<String>,
}

/// Normalizes a user search query using the same lexical rules as indexing.
/// Plain text is NEVER interpolated raw into FTS5 operator syntax (spec section 12.2).
pub fn normalize_query(raw_query: &str) -> NormalizedQuery {
    let trimmed = raw_query.trim();
    if trimmed.is_empty() {
        return NormalizedQuery {
            raw: String::new(),
            fts_match: None,
            literal_terms: Vec::new(),
            exact_phrases: Vec::new(),
        };
    }

    let mut exact_phrases = Vec::new();
    let mut in_quotes = false;
    let mut phrase_buf = String::new();
    for ch in trimmed.chars() {
        if ch == '"' {
            if in_quotes {
                let p = phrase_buf.trim();
                if !p.is_empty() {
                    exact_phrases.push(p.to_string());
                }
                phrase_buf.clear();
                in_quotes = false;
            } else {
                in_quotes = true;
            }
        } else if in_quotes {
            phrase_buf.push(ch);
        }
    }

    let mut fts_tokens: Vec<String> = Vec::new();
    let mut seen_fts: HashSet<String> = HashSet::new();

    // Tokenize words & CJK (for CJK runs of len >= 2, query requires adjacent bigrams for precision).
    let mut raw_tokens = Vec::new();
    tokenize_internal(trimmed, true, &mut raw_tokens);
    for tok in raw_tokens {
        if seen_fts.insert(tok.clone()) {
            fts_tokens.push(tok);
        }
    }

    // Add known symbol tokens if present (e.g. `C++`, `::`, `[[`).
    let sym_str = extract_symbol_tokens(trimmed);
    for sym in sym_str.split_whitespace() {
        if sym.starts_with("sym_") && seen_fts.insert(sym.to_string()) {
            fts_tokens.push(sym.to_string());
        }
    }

    let fts_match = if fts_tokens.is_empty() {
        None
    } else {
        // Wrap every token in double quotes (escaping any embedded quotes defensively) so FTS5
        // treats `AND`, `OR`, `NOT`, `NEAR`, `*`, `-`, `^`, `:` strictly as literal text.
        let expr = fts_tokens
            .iter()
            .map(|t| format!("\"{}\"", t.replace('"', "")))
            .collect::<Vec<_>>()
            .join(" ");
        Some(expr)
    };

    // Build literal terms for original-text verification and exact highlight offsets.
    let mut literal_terms: Vec<String> = Vec::new();
    let mut seen_lit: HashSet<String> = HashSet::new();
    for phrase in &exact_phrases {
        let lower = phrase.to_lowercase();
        if seen_lit.insert(lower.clone()) {
            literal_terms.push(lower);
        }
    }
    for segment in trimmed.split_whitespace() {
        let cleaned = segment.trim_matches('"');
        if cleaned.is_empty() {
            continue;
        }
        let lower = cleaned.to_lowercase();
        if seen_lit.insert(lower.clone()) {
            literal_terms.push(lower);
        }
        // Also include CJK runs or identifier parts if the segment mixes punctuation (e.g. `[[架构]]`).
        let stripped = cleaned.trim_matches(|c: char| {
            matches!(
                c,
                '[' | ']' | '(' | ')' | '{' | '}' | ',' | '.' | ';' | '!' | '?' | '\'' | '`'
            )
        });
        if !stripped.is_empty() {
            let sl = stripped.to_lowercase();
            if seen_lit.insert(sl.clone()) {
                literal_terms.push(sl);
            }
        }
    }

    NormalizedQuery {
        raw: trimmed.to_string(),
        fts_match,
        literal_terms,
        exact_phrases,
    }
}

/// Verifies exact phrases on the original unmodified text and returns a bounded snippet
/// along with exact UTF-8 byte highlight ranges mapped directly on the original snippet (spec section 12.2).
pub fn build_verified_snippet(
    original_text: &str,
    query: &NormalizedQuery,
    max_chars: usize,
) -> (String, Vec<(usize, usize)>, bool, bool) {
    let lower_orig = original_text.to_lowercase();

    // Check whether all requested exact phrases match literally in original text.
    let exact_phrases_matched = query
        .exact_phrases
        .iter()
        .all(|p| lower_orig.contains(&p.to_lowercase()));

    // Find all literal term occurrences in original_text (case-insensitive via char-preserving mapping).
    let raw_matches = find_case_insensitive_ranges(original_text, &query.literal_terms);
    let has_literal_match = !raw_matches.is_empty();

    let total_chars = original_text.chars().count();
    let (snippet, snippet_start_byte, truncated) = if total_chars <= max_chars {
        (original_text.to_string(), 0usize, false)
    } else {
        // Center the snippet around the first match if any.
        let anchor_byte = raw_matches.first().map(|(s, _)| *s).unwrap_or(0);
        let anchor_char = original_text[..anchor_byte].chars().count();
        let half = max_chars / 3;
        let start_char = anchor_char.saturating_sub(half);
        let end_char = (start_char + max_chars).min(total_chars);
        let adjusted_start_char = end_char.saturating_sub(max_chars);

        let start_byte = char_to_byte_idx(original_text, adjusted_start_char);
        let end_byte = char_to_byte_idx(original_text, end_char);
        let mut s = String::new();
        let prefix_bytes = if adjusted_start_char > 0 {
            s.push('…');
            '…'.len_utf8()
        } else {
            0
        };
        s.push_str(&original_text[start_byte..end_byte]);
        if end_char < total_chars {
            s.push('…');
        }
        // Adjust ranges relative to `s` taking prefix ellipsis into account.
        let shifted = remap_ranges(&raw_matches, start_byte, end_byte, prefix_bytes, s.len());
        return (s, shifted, exact_phrases_matched && has_literal_match, true);
    };

    let ranges = remap_ranges(
        &raw_matches,
        snippet_start_byte,
        original_text.len(),
        0,
        snippet.len(),
    );
    (
        snippet,
        ranges,
        exact_phrases_matched && (has_literal_match || query.literal_terms.is_empty()),
        truncated,
    )
}

fn tokenize_internal(input: &str, query_mode: bool, out: &mut Vec<String>) {
    let mut cjk_run: Vec<char> = Vec::new();
    let mut word_buf = String::new();

    let flush_cjk = |run: &mut Vec<char>, out: &mut Vec<String>| {
        if run.is_empty() {
            return;
        }
        if query_mode {
            if run.len() == 1 {
                out.push(run[0].to_string());
            } else {
                for pair in run.windows(2) {
                    let mut s = String::with_capacity(pair[0].len_utf8() + pair[1].len_utf8());
                    s.push(pair[0]);
                    s.push(pair[1]);
                    out.push(s);
                }
            }
        } else {
            for &ch in run.iter() {
                out.push(ch.to_string());
            }
            for pair in run.windows(2) {
                let mut s = String::with_capacity(pair[0].len_utf8() + pair[1].len_utf8());
                s.push(pair[0]);
                s.push(pair[1]);
                out.push(s);
            }
        }
        run.clear();
    };

    let flush_word = |buf: &mut String, out: &mut Vec<String>| {
        if buf.is_empty() {
            return;
        }
        let lower = normalize_word_for_fts(buf);
        let trimmed = lower.trim_matches('_');
        if !trimmed.is_empty() {
            out.push(trimmed.to_string());
            if !query_mode {
                let parts = split_identifier_parts(buf);
                for part in parts {
                    if part != trimmed {
                        out.push(part);
                    }
                }
            } else {
                // In query mode, split only when the query itself is a compound identifier like `SourceRevision` or `foo_bar`
                // ONLY if it's purely ASCII compound? Wait: keeping full identifier `sourcerevision` or `foo_bar`
                // matches the indexed full identifier directly with higher precision!
                // If user types `SourceRevision`, index has `sourcerevision` + `source` + `revision`, so `"sourcerevision"` matches!
                // If user types `Revision`, index has `revision`, so `"revision"` matches!
            }
        }
        buf.clear();
    };

    for ch in input.chars() {
        if is_cjk_ideograph(ch) {
            flush_word(&mut word_buf, out);
            cjk_run.push(ch);
        } else if ch.is_alphanumeric() || ch == '_' {
            flush_cjk(&mut cjk_run, out);
            word_buf.push(ch);
        } else {
            flush_cjk(&mut cjk_run, out);
            flush_word(&mut word_buf, out);
        }
    }

    flush_cjk(&mut cjk_run, out);
    flush_word(&mut word_buf, out);
}

/// Lowercases a word token and folds common Latin diacritics so SQLite FTS5 `ascii` tokenizer
/// preserves diacritic-insensitive matching (`café` <-> `cafe`) without paying per-character
/// Unicode table lookups over millions of CJK tokens.
fn normalize_word_for_fts(word: &str) -> String {
    if word.is_ascii() {
        return word.to_ascii_lowercase();
    }
    let mut out = String::with_capacity(word.len());
    for ch in word.chars() {
        if ch.is_ascii() {
            out.push(ch.to_ascii_lowercase());
        } else if is_cjk_ideograph(ch) {
            out.push(ch);
        } else {
            for lc in ch.to_lowercase() {
                if let Some(folded) = fold_latin_diacritic(lc) {
                    out.push(folded);
                } else {
                    out.push(lc);
                }
            }
        }
    }
    out
}

fn fold_latin_diacritic(ch: char) -> Option<char> {
    match ch {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => Some('a'),
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => Some('c'),
        'ď' | 'đ' => Some('d'),
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => Some('e'),
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => Some('g'),
        'ĥ' | 'ħ' => Some('h'),
        'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => Some('i'),
        'ĵ' => Some('j'),
        'ķ' => Some('k'),
        'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => Some('l'),
        'ñ' | 'ń' | 'ņ' | 'ň' => Some('n'),
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' => Some('o'),
        'ŕ' | 'ŗ' | 'ř' => Some('r'),
        'ś' | 'ŝ' | 'ş' | 'š' => Some('s'),
        'ţ' | 'ť' | 'ŧ' => Some('t'),
        'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => Some('u'),
        'ŵ' => Some('w'),
        'ý' | 'ÿ' | 'ŷ' => Some('y'),
        'ź' | 'ż' | 'ž' => Some('z'),
        _ => None,
    }
}

/// Splits `snake_case`, `camelCase`, `PascalCase`, and acronym boundaries (`HTTPServer` -> `http`, `server`).
pub fn split_identifier_parts(ident: &str) -> Vec<String> {
    let mut parts = Vec::new();
    for seg in ident.split('_') {
        if seg.is_empty() {
            continue;
        }
        let chars: Vec<char> = seg.chars().collect();
        let mut current = String::new();
        for i in 0..chars.len() {
            let c = chars[i];
            let prev = if i > 0 { Some(chars[i - 1]) } else { None };
            let next = chars.get(i + 1).copied();

            let boundary = match (prev, c, next) {
                // lower -> UPPER (`camelCase`)
                (Some(p), cur, _) if p.is_lowercase() && cur.is_uppercase() => true,
                // UPPER -> UPPER followed by lower (`HTTPServer` -> `HTTP` + `Server`)
                (Some(p), cur, Some(n))
                    if p.is_uppercase() && cur.is_uppercase() && n.is_lowercase() =>
                {
                    true
                }
                // alpha <-> digit (`v2Mode` -> `v`, `2`, `mode`)
                (Some(p), cur, _) if p.is_alphabetic() && cur.is_ascii_digit() => true,
                (Some(p), cur, _) if p.is_ascii_digit() && cur.is_alphabetic() => true,
                _ => false,
            };

            if boundary && !current.is_empty() {
                parts.push(current.to_lowercase());
                current.clear();
            }
            current.push(c);
        }
        if !current.is_empty() {
            parts.push(current.to_lowercase());
        }
    }
    parts
}

fn char_to_byte_idx(s: &str, char_idx: usize) -> usize {
    s.char_indices()
        .nth(char_idx)
        .map(|(b, _)| b)
        .unwrap_or(s.len())
}

/// Finds exact UTF-8 byte ranges in `original` matching any needle in `lower_needles` (case-insensitive),
/// preserving original byte boundaries even for Unicode characters whose lowercase changes byte length.
fn find_case_insensitive_ranges(original: &str, lower_needles: &[String]) -> Vec<(usize, usize)> {
    if original.is_empty() || lower_needles.is_empty() {
        return Vec::new();
    }

    // Build parallel mapping from lowercased string byte positions -> original byte positions.
    let mut lowered = String::with_capacity(original.len());
    let mut byte_map: Vec<usize> = Vec::with_capacity(original.len() + 1);
    for (orig_byte, ch) in original.char_indices() {
        for lc in ch.to_lowercase() {
            let len = lc.len_utf8();
            lowered.push(lc);
            for _ in 0..len {
                byte_map.push(orig_byte);
            }
        }
    }
    byte_map.push(original.len());

    let mut spans: Vec<(usize, usize)> = Vec::new();
    for needle in lower_needles {
        if needle.is_empty() {
            continue;
        }
        let mut search_from = 0usize;
        while let Some(rel_idx) = lowered[search_from..].find(needle.as_str()) {
            let start_l = search_from + rel_idx;
            let end_l = start_l + needle.len();
            if let (Some(&orig_s), Some(&orig_e)) = (byte_map.get(start_l), byte_map.get(end_l))
                && orig_s < orig_e
                && original.is_char_boundary(orig_s)
                && original.is_char_boundary(orig_e)
            {
                spans.push((orig_s, orig_e));
            }
            search_from = start_l + needle.len().max(1);
            if spans.len() >= 64 {
                break;
            }
        }
    }

    merge_overlapping_spans(spans)
}

fn merge_overlapping_spans(mut spans: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    if spans.len() <= 1 {
        return spans;
    }
    spans.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(spans.len());
    for (s, e) in spans {
        if let Some(last) = merged.last_mut()
            && s <= last.1
        {
            last.1 = last.1.max(e);
            continue;
        }
        merged.push((s, e));
    }
    merged
}

fn remap_ranges(
    spans: &[(usize, usize)],
    slice_start: usize,
    slice_end: usize,
    prefix_bytes: usize,
    snippet_len: usize,
) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    for &(s, e) in spans {
        if e <= slice_start || s >= slice_end {
            continue;
        }
        let cs = s.max(slice_start) - slice_start + prefix_bytes;
        let ce = (e.min(slice_end) - slice_start + prefix_bytes).min(snippet_len);
        if cs < ce {
            out.push((cs, ce));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cjk_indexing_emits_unigrams_and_bigrams() {
        let idx = tokenize_for_index("笺织全文检索");
        let parts: Vec<&str> = idx.split_whitespace().collect();
        for expected in [
            "笺", "织", "全", "文", "检", "索", "笺织", "织全", "全文", "文检", "检索",
        ] {
            assert!(
                parts.contains(&expected),
                "missing `{expected}` in {parts:?}"
            );
        }
    }

    #[test]
    fn cjk_query_uses_unigram_for_single_char_and_bigrams_for_multi_char() {
        let q1 = normalize_query("笺");
        assert_eq!(q1.fts_match.as_deref(), Some("\"笺\""));

        let q2 = normalize_query("笺织");
        assert_eq!(q2.fts_match.as_deref(), Some("\"笺织\""));

        let q4 = normalize_query("全文检索");
        assert_eq!(q4.fts_match.as_deref(), Some("\"全文\" \"文检\" \"检索\""));
    }

    #[test]
    fn splits_snake_camel_pascal_identifiers_while_preserving_full_token() {
        let idx = tokenize_for_index("get_project_context SourceRevision HTTPServer2");
        let parts: Vec<&str> = idx.split_whitespace().collect();
        for expected in [
            "get_project_context",
            "get",
            "project",
            "context",
            "sourcerevision",
            "source",
            "revision",
            "httpserver2",
            "http",
            "server",
            "2",
        ] {
            assert!(
                parts.contains(&expected),
                "missing `{expected}` in {parts:?}"
            );
        }
    }

    #[test]
    fn fts_query_neutralizes_operator_injection_and_special_symbols() {
        let q = normalize_query("NOT OR \"hello*\" C++ [[架构]] -exclude");
        let fts = q.fts_match.as_deref().unwrap();
        // Every term must be quoted, preventing raw FTS5 operators or syntax errors.
        for tok in fts.split_whitespace() {
            assert!(
                tok.starts_with('"') && tok.ends_with('"'),
                "unquoted token: {tok}"
            );
        }
        assert!(fts.contains("\"sym_plus_plus\""));
        assert!(fts.contains("\"sym_wiki_link\""));
        assert!(fts.contains("\"架构\""));
    }

    #[test]
    fn verified_snippet_maps_exact_utf8_byte_highlights_on_original_text() {
        let text = "Weftleaf（笺织）在 Windows 上使用 SourceRevision 校验完整性。";
        let q = normalize_query("笺织 SourceRevision");
        let (snippet, ranges, matched, truncated) = build_verified_snippet(text, &q, 200);
        assert!(matched);
        assert!(!truncated);
        assert_eq!(ranges.len(), 2);
        assert_eq!(&snippet[ranges[0].0..ranges[0].1], "笺织");
        assert_eq!(&snippet[ranges[1].0..ranges[1].1], "SourceRevision");
    }

    #[test]
    fn diacritics_folded_consistently_between_index_and_query() {
        let indexed = tokenize_for_index("Café Naïve Résumé");
        assert!(indexed.contains("cafe"));
        assert!(indexed.contains("naive"));
        assert!(indexed.contains("resume"));

        let q = normalize_query("café");
        assert_eq!(q.fts_match.as_deref(), Some("\"cafe\""));
    }
}
