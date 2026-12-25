/// Estimates prompt tokens for mixed ASCII and CJK text.
pub fn estimate_tokens(text: &str) -> usize {
    let ascii = text.chars().filter(char::is_ascii).count();
    let non_ascii = text.chars().count() - ascii;
    ascii.div_ceil(4) + non_ascii.div_ceil(2)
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
