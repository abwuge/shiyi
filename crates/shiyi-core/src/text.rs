use std::collections::BTreeSet;

use sha2::{Digest, Sha256};

/// Returns the current UNIX timestamp in milliseconds.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

pub fn sha256_hex(input: &str) -> String {
    let digest = Sha256::digest(input.as_bytes());
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Estimates prompt tokens for mixed ASCII and CJK text.
pub fn estimate_tokens(text: &str) -> usize {
    let ascii = text.chars().filter(char::is_ascii).count();
    let non_ascii = text.chars().count() - ascii;
    ascii.div_ceil(4) + non_ascii.div_ceil(2)
}

fn is_cjk(ch: char) -> bool {
    matches!(
        ch as u32,
        0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x3040..=0x30FF | 0xAC00..=0xD7AF
    )
}

/// Extracts lowercase ASCII words and overlapping CJK bigrams for bilingual FTS5 recall.
pub fn extract_search_tokens(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut ascii_buf = String::new();
    let mut cjk_run: Vec<char> = Vec::new();

    let flush_ascii = |buf: &mut String, out: &mut Vec<String>| {
        if buf.len() >= 2 {
            out.push(std::mem::take(buf));
        } else {
            buf.clear();
        }
    };
    let flush_cjk = |run: &mut Vec<char>, out: &mut Vec<String>| {
        if run.len() == 1 {
            out.push(run[0].to_string());
        } else if run.len() > 1 {
            for win in run.windows(2) {
                let mut bg = String::with_capacity(8);
                bg.push(win[0]);
                bg.push(win[1]);
                out.push(bg);
            }
        }
        run.clear();
    };

    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            flush_cjk(&mut cjk_run, &mut out);
            ascii_buf.push(ch.to_ascii_lowercase());
        } else if is_cjk(ch) {
            flush_ascii(&mut ascii_buf, &mut out);
            cjk_run.push(ch);
        } else {
            flush_ascii(&mut ascii_buf, &mut out);
            flush_cjk(&mut cjk_run, &mut out);
        }
    }
    flush_ascii(&mut ascii_buf, &mut out);
    flush_cjk(&mut cjk_run, &mut out);
    out
}

/// Builds indexed FTS5 text combining raw text and CJK bigrams.
pub fn build_fts_text(title: &str, cue: &str, body: &str, keywords: &[String]) -> String {
    let mut combined = format!("{title} {title} {cue} {} {body}", keywords.join(" "));
    let bigrams: BTreeSet<String> = extract_search_tokens(&combined)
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
    let terms: Vec<String> = extract_search_tokens(raw)
        .into_iter()
        .filter(|t| seen.insert(t.clone()))
        .take(max_terms)
        .map(|t| format!("\"{}\"", t.replace('"', "")))
        .collect();
    (!terms.is_empty()).then(|| terms.join(" OR "))
}

/// Zero-dependency glob matcher supporting `*`, `?`, and `**`.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    glob_rec(&p, &t)
}

fn glob_rec(p: &[char], t: &[char]) -> bool {
    if p.is_empty() {
        return t.is_empty();
    }
    if p.len() >= 2 && p[0] == '*' && p[1] == '*' {
        let mut next = &p[2..];
        if next.first() == Some(&'/') {
            next = &next[1..];
        }
        for i in 0..=t.len() {
            if glob_rec(next, &t[i..]) {
                return true;
            }
        }
        return false;
    }
    match p[0] {
        '*' => {
            for i in 0..=t.len() {
                if i > 0 && t[i - 1] == '/' {
                    break;
                }
                if glob_rec(&p[1..], &t[i..]) {
                    return true;
                }
            }
            false
        }
        '?' => !t.is_empty() && t[0] != '/' && glob_rec(&p[1..], &t[1..]),
        c => !t.is_empty() && t[0] == c && glob_rec(&p[1..], &t[1..]),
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
    let inv = 1.0 / scale;
    let bytes = vec
        .iter()
        .map(|&v| (v * inv).round().clamp(-127.0, 127.0) as i8 as u8)
        .collect();
    (scale, bytes)
}

/// Computes cosine similarity between an `f32` query vector and a stored `i8` vector.
pub fn cosine_i8(query: &[f32], scale: f32, stored: &[u8]) -> f32 {
    if query.len() != stored.len() || query.is_empty() {
        return 0.0;
    }
    let (mut dot, mut q_norm, mut s_norm) = (0.0f32, 0.0f32, 0.0f32);
    for (&q, &b) in query.iter().zip(stored) {
        let s = (b as i8) as f32 * scale;
        (dot, q_norm, s_norm) = (dot + q * s, q_norm + q * q, s_norm + s * s);
    }
    let denom = q_norm.sqrt() * s_norm.sqrt();
    if denom <= f32::EPSILON {
        0.0
    } else {
        (dot / denom).clamp(-1.0, 1.0)
    }
}

/// Computes cosine similarity between two quantized `i8` vectors.
pub fn cosine_i8_pair(a: &[u8], b: &[u8]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let (mut dot, mut na, mut nb) = (0i64, 0i64, 0i64);
    for (&x, &y) in a.iter().zip(b) {
        let (xi, yi) = (i64::from(x as i8), i64::from(y as i8));
        (dot, na, nb) = (dot + xi * yi, na + xi * xi, nb + yi * yi);
    }
    let d = ((na as f64).sqrt() * (nb as f64).sqrt()) as f32;
    if d > f32::EPSILON {
        (dot as f32 / d).clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

/// Scrubs common credentials and PEM private keys before crossing any trust boundary.
pub fn redact_secrets(input: &str) -> String {
    let mut text = redact_pem_blocks(input);
    for (prefix, label, min_len, keep_prefix) in [
        ("sk-proj-", "OPENAI_KEY", 16, false),
        ("sk-ant-", "API_KEY", 16, false),
        ("sk-", "API_KEY", 16, false),
        ("ghp_", "GITHUB_TOKEN", 16, false),
        ("gho_", "GITHUB_TOKEN", 16, false),
        ("github_pat_", "GITHUB_TOKEN", 16, false),
        ("AKIA", "AWS_KEY", 16, false),
        ("cfat_", "CLOUDFLARE_TOKEN", 16, false),
        ("shiyi_", "SHIYI_TOKEN", 16, false),
        ("AIza", "GOOGLE_API_KEY", 24, false),
        ("AQ.", "GOOGLE_API_KEY", 24, false),
        ("Bearer ", "BEARER", 16, true),
    ] {
        text = redact_prefixed_token(&text, prefix, label, min_len, keep_prefix);
    }
    text
}

fn redact_pem_blocks(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("-----BEGIN ") {
        out.push_str(&rest[..start]);
        let after = &rest[start..];
        if let Some(end_marker) = after.find("-----END ")
            && let Some(end_nl) = after[end_marker..].find("-----")
            && let Some(final_dash) = after[end_marker + end_nl + 5..].find("-----")
        {
            let tail_start = end_marker + end_nl + 5;
            out.push_str("[REDACTED:PRIVATE_KEY]");
            rest = &after[tail_start + final_dash + 5..];
            continue;
        }
        out.push_str("-----BEGIN ");
        rest = &rest[start + 11..];
    }
    out.push_str(rest);
    out
}

fn is_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')
}

fn redact_prefixed_token(
    input: &str,
    prefix: &str,
    label: &str,
    min_len: usize,
    keep_prefix: bool,
) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(idx) = rest.find(prefix) {
        let scan_start = if keep_prefix { idx + prefix.len() } else { idx };
        out.push_str(&rest[..scan_start]);
        let cand = &rest[scan_start..];
        let len = cand
            .bytes()
            .take_while(|&b| is_token_byte(b) || (keep_prefix && matches!(b, b'=' | b'+' | b'/')))
            .count();
        if len >= min_len {
            out.push_str(&format!("[REDACTED:{label}]"));
            rest = &cand[len..];
        } else if keep_prefix {
            rest = cand;
        } else {
            out.push_str(prefix);
            rest = &cand[prefix.len()..];
        }
    }
    out.push_str(rest);
    out
}
