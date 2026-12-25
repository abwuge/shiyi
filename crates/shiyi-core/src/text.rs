use std::collections::BTreeSet;

use sha2::{Digest, Sha256};

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

pub fn sha256_hex(input: &str) -> String {
    Sha256::digest(input.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn is_cjk(ch: char) -> bool {
    matches!(
        ch as u32,
        0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x3040..=0x30FF | 0xAC00..=0xD7AF
    )
}

/// Extracts lowercase ASCII words and overlapping CJK bigrams for bilingual FTS5 recall.
pub fn extract_search_tokens(text: &str) -> Vec<String> {
    let (mut out, mut ascii, mut cjk) = (Vec::new(), String::new(), Vec::new());
    let flush = |a: &mut String, c: &mut Vec<char>, out: &mut Vec<String>| {
        if a.len() >= 2 {
            out.push(std::mem::take(a));
        } else {
            a.clear();
        }
        if c.len() == 1 {
            out.push(c[0].to_string());
        } else {
            out.extend(c.windows(2).map(|w| w.iter().collect()));
        }
        c.clear();
    };
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-') {
            if !cjk.is_empty() {
                flush(&mut String::new(), &mut cjk, &mut out);
            }
            ascii.push(ch.to_ascii_lowercase());
        } else if is_cjk(ch) {
            if !ascii.is_empty() {
                flush(&mut ascii, &mut Vec::new(), &mut out);
            }
            cjk.push(ch);
        } else {
            flush(&mut ascii, &mut cjk, &mut out);
        }
    }
    flush(&mut ascii, &mut cjk, &mut out);
    out
}

/// Builds indexed FTS5 text combining raw text and CJK bigrams.
pub fn build_fts_text(title: &str, cue: &str, body: &str, keywords: &[String]) -> String {
    let mut combined = format!("{title} {title} {cue} {} {body}", keywords.join(" "));
    let bigrams: BTreeSet<_> = extract_search_tokens(&combined)
        .into_iter()
        .filter(|t| t.chars().any(is_cjk))
        .collect();
    for bg in bigrams {
        combined.push(' ');
        combined.push_str(&bg);
    }
    combined
}

/// Builds a safe FTS5 MATCH expression using deduplicated ASCII terms and CJK bigrams.
pub fn build_fts_query(raw: &str, max_terms: usize) -> Option<String> {
    let mut seen = BTreeSet::new();
    let terms: Vec<_> = extract_search_tokens(raw)
        .into_iter()
        .filter(|t| seen.insert(t.clone()))
        .take(max_terms)
        .map(|t| format!("\"{}\"", t.replace('"', "")))
        .collect();
    (!terms.is_empty()).then(|| terms.join(" OR "))
}

/// Zero-dependency glob matcher supporting `*`, `?`, and `**`.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    glob_rec(&p, &t)
}

fn glob_rec(p: &[char], t: &[char]) -> bool {
    match p {
        [] => t.is_empty(),
        ['*', '*', rest @ ..] => {
            let next = rest.strip_prefix(&['/']).unwrap_or(rest);
            (0..=t.len()).any(|i| glob_rec(next, &t[i..]))
        }
        ['*', rest @ ..] => {
            let lim = t.iter().position(|&c| c == '/').unwrap_or(t.len());
            (0..=lim).any(|i| glob_rec(rest, &t[i..]))
        }
        ['?', rest @ ..] => !t.is_empty() && t[0] != '/' && glob_rec(rest, &t[1..]),
        [c, rest @ ..] => !t.is_empty() && t[0] == *c && glob_rec(rest, &t[1..]),
    }
}

/// Builds concise text for embedding a claim (title, cue, and body snippet).
pub fn claim_embedding_text(title: &str, cue: &str, body: &str) -> String {
    let mut out = format!("{title}\n{cue}");
    let body = body.trim();
    if !body.is_empty() {
        out.push('\n');
        out.extend(body.chars().take(400));
    }
    out
}

/// Quantizes an `f32` vector into `i8` plus scale factor (4x smaller in SQLite).
pub fn quantize_i8(vec: &[f32]) -> (f32, Vec<u8>) {
    let max_abs = vec.iter().fold(0.0f32, |acc, &v| acc.max(v.abs()));
    if max_abs <= f32::EPSILON {
        return (1.0, vec![0u8; vec.len()]);
    }
    let scale = max_abs / 127.0;
    let bytes = vec
        .iter()
        .map(|&v| (v / scale).round().clamp(-127.0, 127.0) as i8 as u8)
        .collect();
    (scale, bytes)
}

/// Computes cosine similarity between an `f32` query vector and a stored `i8` vector.
pub fn cosine_i8(query: &[f32], scale: f32, stored: &[u8]) -> f32 {
    if query.len() != stored.len() || query.is_empty() {
        return 0.0;
    }
    let (dot, qn, sn) =
        query
            .iter()
            .zip(stored)
            .fold((0.0f32, 0.0f32, 0.0f32), |(d, qn, sn), (&q, &b)| {
                let s = (b as i8) as f32 * scale;
                (d + q * s, qn + q * q, sn + s * s)
            });
    let denom = qn.sqrt() * sn.sqrt();
    if denom > f32::EPSILON {
        (dot / denom).clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

/// Computes cosine similarity between two quantized `i8` vectors.
pub fn cosine_i8_pair(a: &[u8], b: &[u8]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let (dot, na, nb) = a
        .iter()
        .zip(b)
        .fold((0i64, 0i64, 0i64), |(d, na, nb), (&x, &y)| {
            let (xi, yi) = (i64::from(x as i8), i64::from(y as i8));
            (d + xi * yi, na + xi * xi, nb + yi * yi)
        });
    let d = ((na as f64).sqrt() * (nb as f64).sqrt()) as f32;
    if d > f32::EPSILON {
        (dot as f32 / d).clamp(-1.0, 1.0)
    } else {
        0.0
    }
}
