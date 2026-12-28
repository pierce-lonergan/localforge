//! Secret redaction, applied inside the store so callers cannot skip it.

use regex::{Captures, Regex};
use std::sync::LazyLock;

const MASK: &str = "[REDACTED]";

static TOKENS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r"-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?(?:-----END [A-Z ]*PRIVATE KEY-----|\z)",
        r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b",
        r"\bgh[pousr]_[A-Za-z0-9]{20,}\b",
        r"\bgithub_pat_[A-Za-z0-9_]{20,}\b",
        r"\bsk-[A-Za-z0-9_\-]{20,}",
        r"\bhf_[A-Za-z0-9]{20,}\b",
        r"\bxox[abposr]-[A-Za-z0-9\-]{10,}",
        r"\bAIza[0-9A-Za-z_\-]{35}",
        r"\beyJ[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{8,}",
    ]
    .iter()
    .map(|p| Regex::new(p).expect("static pattern"))
    .collect()
});

/// Patterns where group 1 is kept and the secret after it is replaced.
static KEYED: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r"(?i)(\bauthorization\s*:\s*(?:bearer|basic)\s+)[A-Za-z0-9_\-+/=.]{8,}",
        r"(\b[a-z][a-z0-9+.\-]*://[^\s/:@]+:)[^\s/@]+@",
        r#"(?i)(\b[a-z0-9_\-]*(?:api[_-]?key|secret|token|passwd|password)["']?\s*[:=]\s*["'])[^"'\s]{8,}"#,
        r"(?m)(^\s*(?:export\s+)?[A-Z0-9_]*(?:KEY|SECRET|TOKEN|PASSWORD|PASSWD)[A-Z0-9_]*=)[^\s]{6,}",
    ]
    .iter()
    .map(|p| Regex::new(p).expect("static pattern"))
    .collect()
});

static CANDIDATE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b[A-Za-z0-9+_\-]{32,}={0,2}").expect("static pattern"));

/// Replace likely secrets in `text`. Returns the clean text and how many were removed.
pub fn scrub(text: &str) -> (String, usize) {
    let mut out = text.to_owned();
    let mut hits = 0usize;
    for re in TOKENS.iter() {
        out = re
            .replace_all(&out, |_: &Captures| {
                hits += 1;
                MASK
            })
            .into_owned();
    }
    for re in KEYED.iter() {
        out = re
            .replace_all(&out, |c: &Captures| {
                if c[0].contains(MASK) {
                    return c[0].to_owned();
                }
                hits += 1;
                let at = if c[0].ends_with('@') { "@" } else { "" };
                format!("{}{MASK}{at}", &c[1])
            })
            .into_owned();
    }
    out = CANDIDATE
        .replace_all(&out, |c: &Captures| {
            if looks_random(&c[0]) {
                hits += 1;
                MASK.to_owned()
            } else {
                c[0].to_owned()
            }
        })
        .into_owned();
    (out, hits)
}

/// Mixed-case strings with digits and high entropy. Hex digests (git SHAs, blake3)
/// are deliberately left alone because the engine depends on them.
fn looks_random(s: &str) -> bool {
    let digits = s.bytes().filter(u8::is_ascii_digit).count();
    let upper = s.bytes().any(|b| b.is_ascii_uppercase());
    let lower = s.bytes().any(|b| b.is_ascii_lowercase());
    digits >= 3 && upper && lower && entropy(s) >= 4.2
}

fn entropy(s: &str) -> f64 {
    let mut counts = [0usize; 256];
    for b in s.bytes() {
        counts[b as usize] += 1;
    }
    let n = s.len() as f64;
    counts
        .iter()
        .filter(|&&c| c > 0)
        .map(|&c| {
            let p = c as f64 / n;
            -p * p.log2()
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Fake secrets are assembled at runtime so repository scanners never see one.
    fn fake(prefix: &str, n: usize) -> String {
        format!("{prefix}{}", "aB3dE6gH9jK2mN5pQ8sT1vW4".repeat(4).split_at(n).0)
    }

    #[test]
    fn removes_known_token_shapes() {
        for (prefix, n) in [("ghp_", 36), ("sk-", 40), ("hf_", 34), ("github_pat_", 40)] {
            let secret = fake(prefix, n);
            let (out, hits) = scrub(&format!("using {secret} now"));
            assert!(!out.contains(&secret), "{prefix} leaked: {out}");
            assert_eq!(hits, 1);
        }
    }

    #[test]
    fn removes_keyed_values_but_keeps_the_key() {
        let (out, _) = scrub("DB_PASSWORD=hunter2hunter2\napi_key = \"abcd1234efgh\"");
        assert_eq!(out, "DB_PASSWORD=[REDACTED]\napi_key = \"[REDACTED]\"");
        let (out, _) = scrub("postgres://admin:s3cr3tpw@db.local/x");
        assert_eq!(out, "postgres://admin:[REDACTED]@db.local/x");
    }

    #[test]
    fn unterminated_private_key_is_removed_to_the_end() {
        let text = format!("x\n-----BEGIN {} KEY-----\nMIIabc\nmore", "PRIVATE");
        assert_eq!(scrub(&text).0, "x\n[REDACTED]");
    }

    #[test]
    fn leaves_code_and_digests_alone() {
        let sha = blake3::hash(b"x").to_hex().to_string();
        for text in [
            "let token = lexer.next_token();",
            "password: String,",
            "fn a_very_long_snake_case_function_name_for_testing_1234() {}",
            sha.as_str(),
        ] {
            assert_eq!(scrub(text), (text.to_owned(), 0));
        }
    }
}
