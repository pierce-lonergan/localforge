//! Secret redaction, applied inside the store so callers cannot skip it.

use regex::{Captures, Regex};
use std::sync::LazyLock;

const MASK: &str = "[REDACTED]";

static TOKENS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r"-----BEGIN [A-Z ]*PRIVATE KEY(?: BLOCK)?-----[\s\S]*?(?:-----END [A-Z ]*PRIVATE KEY(?: BLOCK)?-----|\z)",
        r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b",
        r"\bgh[pousr]_[A-Za-z0-9]{20,}\b",
        r"\bgithub_pat_[A-Za-z0-9_]{20,}\b",
        r"\bsk-[A-Za-z0-9_\-]{20,}",
        r"\bhf_[A-Za-z0-9]{20,}\b",
        r"\bxox[abposr]-[A-Za-z0-9\-]{10,}",
        r"\bAIza[0-9A-Za-z_\-]{35}",
        r"\bglpat-[A-Za-z0-9_\-]{20,}",
        r"\bhttps://hooks\.slack\.com/services/[A-Za-z0-9/]{20,}",
        r"\beyJ[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{8,}",
        // Discord: an account number in base64, a time and a signature.
        r"\b(?:[MNO][DTjz][A-Za-z0-9]{2}){3,}[A-Za-z0-9]{0,3}\.[A-Za-z0-9_\-]{6}\.[A-Za-z0-9_\-]{20,}",
    ]
    .iter()
    .map(|p| Regex::new(p).expect("static pattern"))
    .collect()
});

/// Patterns where group 1 is kept and the secret after it is replaced.
static KEYED: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r#"(?i)(\bauthorization[\\"']*\s*:\s*[\\"']*(?:bearer|basic|token)\s+)[A-Za-z0-9_\-+/=.]{8,}"#,
        r"(\b[a-z][a-z0-9+.\-]*://[^\s/:@]*:)[^\s/@]+@",
        // There can be a type before the value, as in `KEY: &str = "..."`. It has no digits, so
        // that it cannot be the value.
        r#"(?i)(\b[a-z0-9_\-]*(?:api[_-]?key|secret|token|passwd|password)["']?\??\s*(?:[:=]|:[^=,;(){}!"\n0-9]{0,60}=)\s*["'])[^"'\s]{8,}"#,
        // PHP, as in wp-config.php. The keys there have spaces in them.
        r#"(\bdefine\(\s*["'][A-Z0-9_]*(?:KEY|SALT|SECRET|TOKEN|PASSWORD|PASSWD)["']\s*,\s*["'])[^"'\n]{6,}"#,
        // A whole line of a .env file, also with the `file:line:` of a search in front.
        // The word has to end a part of the name: API_KEY_PROD, but not KEYBOARD or TOKENIZER.
        // Only a value in quotes can have spaces.
        r#"(?m)(^(?:[^:\n]+:[0-9]+:)?\s*(?:export\s+)?[A-Z0-9_]*(?:KEY|SECRET|TOKEN|PASSWORD|PASSWD)S?[0-9]*(?:_[A-Z0-9_]*)?=)(?:(?:"(?:[^"\\\n]|\\.){6,}"|'[^'\n]{6,}')[^\s]*|[^\s]{6,})"#,
        // Any value under a name that ends in PASSWORD or SECRET elsewhere in a line. It may
        // not start like code, and a quote or a backslash can end the text around it.
        r#"(\b[A-Z0-9_]*(?:PASSWORD|PASSWD|SECRET)=)[^\s\\"'$({<]{6}[^\s\\"']*"#,
        // Google shows app passwords as four groups of four letters.
        r#"((?i:\b[a-z0-9_]*(?:pass|passwd|password|pwd))["']?\s*[:=]\s*)["'][a-z]{4}(?: [a-z]{4}){3}["']"#,
    ]
    .iter()
    .map(|p| Regex::new(p).expect("static pattern"))
    .collect()
});

/// A name that suggests a secret, then a value. Tool calls are stored as JSON text, so the
/// quotes around the value may be escaped. `is_secret_value` decides on the value.
static NAMED: LazyLock<[Regex; 2]> = LazyLock::new(|| {
    const NAME: &str = r"[a-z0-9_\-]*(?:(?:api|access|secret|private|encryption)[ _-]?key|primary[_-]?key|secret|token|passwd|password|passphrase|[_-]pass|pwd)";
    [
        // `=>` in PHP and Ruby. Without a quote after it, the body of a function starts there.
        format!(r#"(?i)((?:\b|--){NAME}[\\"']*\??\s*(?::[^=,;(){{}}!"\\\n0-9]{{0,60}}=|=>\s*\\?["']|[:=])\s*[\\"']*)([^\s"'\\;,]{{8,}})"#),
        // `--token VALUE`, but not `--password --port=3307`.
        format!(r#"(?i)(--{NAME}[ \t]+[\\"']*)([^\s"'\\;,\-][^\s"'\\;,]{{7,}})"#),
    ]
    .map(|p| Regex::new(&p).expect("static pattern"))
});

/// Has a letter and a digit, and does not read as code such as `env.API_KEY2` or `f(x1)`.
fn is_secret_value(v: &str) -> bool {
    let path = v.split(['.', ':']).filter(|p| !p.is_empty()).count() > 1
        && v.split(['.', ':']).all(|p| p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') && !p.starts_with(|c: char| c.is_ascii_digit()));
    v.bytes().any(|b| b.is_ascii_digit())
        && v.bytes().any(|b| b.is_ascii_alphabetic())
        && !v.contains(['(', '[', '{', '<', '$'])
        && !path
}

/// The inside of a key file, for a text that starts after the BEGIN line.
static KEY_LINES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^[A-Za-z0-9+/]{64}(?:\r?\n[A-Za-z0-9+/]{64})+(?:\r?\n[A-Za-z0-9+/]+={0,2})?").expect("static pattern")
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
    out = KEY_LINES
        .replace_all(&out, |c: &Captures| {
            // A list of hex digests has the same line length, but one case.
            if !c[0].bytes().any(|b| b.is_ascii_uppercase()) || !c[0].bytes().any(|b| b.is_ascii_lowercase()) {
                return c[0].to_owned();
            }
            hits += 1;
            MASK.to_owned()
        })
        .into_owned();
    for re in KEYED.iter() {
        out = re
            .replace_all(&out, |c: &Captures| {
                // In a sentence, a comma or a full stop can follow the number.
                let number = c[0][c[1].len()..].trim_matches(['"', '\'', '.', ',', ';', ')']);
                let count = is_count(&c[1]) && number.bytes().all(|b| b.is_ascii_digit() || b == b'_');
                if count || is_setting(&c[1]) || c[0].contains(MASK) {
                    return c[0].to_owned();
                }
                hits += 1;
                let at = if c[0].ends_with('@') { "@" } else { "" };
                format!("{}{MASK}{at}", &c[1])
            })
            .into_owned();
    }
    for re in NAMED.iter() {
        out = re
            .replace_all(&out, |c: &Captures| {
                let rest = &out[c.get(0).map_or(0, |m| m.end())..];
                // Laravel: `'password' => 'required|min:8'`.
                let is_rule = c[1].contains("=>") && c[2].contains('|');
                if c[0].contains(MASK) || is_rule || !is_secret_value(&c[2]) || is_type_or_folder(&c[1], &c[2], rest) {
                    return c[0].to_owned();
                }
                hits += 1;
                format!("{}{MASK}", &c[1])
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

/// A setting that names a column, a file, an address or a limit, not a credential.
fn is_setting(name: &str) -> bool {
    const ENDS: &[&str] = &["PRIMARY_KEY", "FOREIGN_KEY", "PARTITION_KEY", "SORT_KEY", "SORT_KEYS", "_COLUMN",
        "_COUNT", "_DIR", "_ENDPOINT", "_FILE", "_LENGTH", "_LIMIT", "_PATH", "_PREFIX", "_SIZE", "_TTL", "_URI", "_URL"];
    let name = name.trim_end_matches('=');
    ENDS.iter().any(|k| name.ends_with(k))
}

/// A setting that holds a number of tokens, such as MAX_TOKENS or COST_PER_TOKEN_PER_DAY.
fn is_count(name: &str) -> bool {
    name.contains("TOKENS") || name.contains("TOKEN") && name.contains("_PER_")
}

/// Code such as `token: &OAuth2Token) -> bool`, or the folder in `PWD=/srv/app1`. A password
/// can look like a type name too, but then it usually ends in its digits.
fn is_type_or_folder(name: &str, value: &str, rest: &str) -> bool {
    let bare = value.trim_start_matches(['&', '*']);
    let end = bare.find(|c: char| !c.is_ascii_alphanumeric()).unwrap_or(bare.len());
    let (word, after) = bare.split_at(end);
    let after = if after.is_empty() { rest.trim_start_matches(' ') } else { after };
    let is_type = name.trim_end().ends_with(':')
        && word.starts_with(|c: char| c.is_ascii_uppercase())
        && word.ends_with(|c: char| c.is_ascii_alphabetic())
        && has_words(word)
        && after.starts_with([')', ',', '>', '=', '|', ';', '}']);
    is_type || name.ends_with("PWD=") && value.starts_with('/')
}

/// Words in a long CamelCase name make long runs of small letters. Random text does not.
fn has_words(s: &str) -> bool {
    let runs = s.split(|c: char| !c.is_ascii_lowercase()).filter(|r| !r.is_empty());
    let (n, letters) = runs.fold((0, 0), |(n, l), r| (n + 1, l + r.len()));
    letters * 2 > n * 5
}

/// Mixed-case strings with digits and high entropy. Hex digests (git SHAs, blake3)
/// are deliberately left alone because the engine depends on them.
fn looks_random(s: &str) -> bool {
    let digits = s.bytes().filter(u8::is_ascii_digit).count();
    let upper = s.bytes().any(|b| b.is_ascii_uppercase());
    let lower = s.bytes().any(|b| b.is_ascii_lowercase());
    digits >= 3 && upper && lower && !has_words(s) && entropy(s) >= 4.2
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
    fn a_password_with_symbols_leaves_nothing_behind() {
        for name in ["DB_PASSWORD=", "export CLIENT_SECRET=", "app.env:3: DB_PASSWORD=", "app.env:4: STRIPE_KEY=", "docker run -e DB_PASSWORD="] {
            for value in ["hunter22$ecretTail99", "abcdef(ghijkl99", "abcdef<ghijkl99", "correcthorsebattery"] {
                assert_eq!(scrub(&format!("{name}{value}\nA=1")).0, format!("{name}[REDACTED]\nA=1"));
            }
        }
    }

    #[test]
    fn a_quoted_password_with_spaces_leaves_nothing_behind() {
        for value in ["\"abcd efgh ijkl mnop\"", "'correct horse battery staple'", "\"a \\\"b\\\" correct horse\"", "'abcdef'ghijkl"] {
            assert_eq!(scrub(&format!("SMTP_PASSWORD={value} # mail\nA=1")).0, "SMTP_PASSWORD=[REDACTED] # mail\nA=1");
        }
        assert_eq!(scrub("EMAIL_HOST_PASSWORD = \"abcd efgh ijkl mnop\"").0, "EMAIL_HOST_PASSWORD = [REDACTED]");
        let rule = "password: \"must have more than 8 characters\"";
        assert_eq!(scrub(rule).0, rule);
    }

    #[test]
    fn unterminated_private_key_is_removed_to_the_end() {
        let text = format!("x\n-----BEGIN {} KEY-----\nMIIabc\nmore", "PRIVATE");
        assert_eq!(scrub(&text).0, "x\n[REDACTED]");
    }

    #[test]
    fn a_private_key_without_its_first_line_is_removed() {
        let line = "aB3/dE6+gH9/jK2x".repeat(4);
        for end in ["\n", "\r\n"] {
            let text = format!("[id.pem lines 2-9 of 9]{end}{line}{end}{line}{end}{line}{end}aB3/dE6=={end}-----END");
            assert_eq!(scrub(&text).0, format!("[id.pem lines 2-9 of 9]{end}[REDACTED]{end}-----END"));
        }
        let digests = format!("{}\n", blake3::hash(b"x").to_hex()).repeat(3);
        assert_eq!(scrub(&digests).0, digests);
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

    #[test]
    fn finds_secrets_in_every_form_the_ledger_stores() {
        for text in [
            r#"{"arguments":"{\"replace\":\"DB_HOST=x\\nDB_PASSWORD=correcthorse99\\n\"}"}"#,
            r#"{"arguments":"{\"replace\":\"api_key = \\\"correcthorse99\\\"\"}"}"#,
            "app.env:1: DB_PASSWORD=correcthorse99",
            "password: correcthorse99",
            "SECRET_KEY = 'correcthorse99'",
            "Server=db;User=a;Pwd=correcthorse99;",
            "Authorization: token correcthorse99",
            "X-Api-Key: correcthorse99",
            "tool --password=correcthorse99",
            "pub const DB_PASSWORD: &str = \"correcthorse99\";",
            "let token: Option<&'static str> = \"correcthorse99\".into();",
            "class A { apiKey?: string = 'correcthorse99' }",
            "def connect(host, password: str = \"correcthorse99\"):",
            r#"{"arguments":"{\"replace\":\"const API_KEY: SecretString = \\\"correcthorse99\\\"\"}"}"#,
            "password: correcthorse99 name = 'localhost'",
            "password := \"correcthorse99\"",
            "'password' => 'correcthorse99',",
            "define( 'DB_PASSWORD', 'correcthorse99' );",
            "define('AUTH_KEY', 'x9$k(Lq 8f#zPw!2 correcthorse99 rT@5');",
            "deploy --token correcthorse99 --port=3307",
            "deploy --api-key 'correcthorse99'",
            "The staging server uses the API key: correcthorse99",
        ] {
            let (out, hits) = scrub(text);
            assert!(hits == 1 && !out.contains("correcthorse99"), "{out}");
        }
        assert!(!scrub(&fake("glpat-", 20)).0.contains("aB3d"));
    }

    #[test]
    fn finds_secrets_in_common_project_files() {
        for (before, secret, after) in [
            ("REDIS_URL=redis://:", "s3cr3tpw99", "@localhost:6379/0"),
            ("headers = {\"Authorization\": \"Bearer ", "3f9a0c517be24d6883f9a0c517be24d6", "\"}"),
            ("headers: { 'Authorization': 'token ", "3f9a0c517be24d6883f9a0c517be24d6", "' }"),
            ("DB_PASS=", "correcthorse99", ""),
            ("smtp_pass: ", "correcthorse99", ""),
            ("ssh_passphrase = \"", "correcthorse99", "\""),
            ("discord_token: ", "MTk4NjIyNDgz.Cl2FMQ.ZnCjm1XVW7vRze4b7Cq4", ""),
            ("COSMOS_PRIMARY_KEY=", "Zx81kQp2LmvB7nTr5==", ""),
        ] {
            assert_eq!(scrub(&format!("{before}{secret}{after}")).0, format!("{before}[REDACTED]{after}"));
        }
        let pgp = format!("-----BEGIN PGP {0} KEY BLOCK-----\n\nlQOYBF\n-----END PGP {0} KEY BLOCK-----\nend", "PRIVATE");
        assert_eq!(scrub(&pgp).0, "[REDACTED]\nend");
        for text in ["PRIMARY_KEY=customer_id", "SORT_KEY=createdAt", "bypass: level2cache", "token = auth.OAuth2ClientCredentials", "http://localhost:8080/a@b"] {
            assert_eq!(scrub(text), (text.to_owned(), 0));
        }
    }

    #[test]
    fn leaves_ordinary_settings_alone() {
        for text in [
            "MAX_TOKENS=100000",
            "KEYBOARD_LAYOUT=default",
            "TOKENIZER_PATH=models/tok.json",
            "PRIMARY_KEY=customer_id",
            "const API_KEY = process.env.API_KEY2;",
            "password = os.environ[\"DB_PASSWORD1\"]",
            "fn check(token: &str, name: &str) -> bool { token == \"placeholder\" }",
            "if token: kind != \"placeholder\"",
            "password: String,\nname = \"placeholder\"",
            "AbstractSingletonProxyFactoryBean2Test3Impl4Cases",
            "token := parseV2(input)",
            "'password' => 'required|string|min:8',",
            "Error::BadPassword => \"incorrect password\",",
            "tokens.map(token => normalizeV2)",
            "mysql --password --port=3307 shop",
            "the primary key: order_id_v2",
        ] {
            assert_eq!(scrub(text), (text.to_owned(), 0));
        }
    }

    #[test]
    fn leaves_types_folders_and_limits_alone() {
        for text in [
            "pub fn login(token: OAuth2Token) -> bool",
            "function refresh(token: OAuth2Token): Promise<void>",
            "def check(secret: Ed25519PrivateKey, n: int = 1):",
            "def check(secret: Sha256Digest = None):",
            "pub fn sign(msg: &[u8], secret_key: &Ed25519PrivateKey) -> Vec<u8>",
            "def refresh(token: OAuth2Token | None = None) -> str",
            "type Pair = { secretKey: Uint8Array; publicKey: Uint8Array }",
            "type Key = { secretKey: Uint8Array }",
            "set PWD=/srv/app1/current first",
            "TOKEN_LIMIT=128000 works",
            "TOKENS_PER_MINUTE=100000",
        ] {
            assert_eq!(scrub(text), (text.to_owned(), 0));
        }
        for text in [
            "password: Winter2024",
            "the admin login (user: root, password: Winter2024)",
            "{token: XK9mP2vL5nQ8wR, n: 1}",
            "def login(token=\"Winter2024\")",
            "Pwd=Winter2024;",
            "{ password: Winter2024 }",
            "OTP_TOKEN=12345678",
        ] {
            assert_eq!(scrub(text).1, 1, "{text}");
        }
    }
}
