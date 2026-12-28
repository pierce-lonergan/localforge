//! Tier 0: the prompt prefix, built once per session and never changed.
//!
//! Servers reuse cached KV state only up to the first differing token, so anything that
//! varies between turns must stay out of here.

use crate::estimate_tokens;
use regex::Regex;
use serde_json::{Value, json};
use std::sync::LazyLock;

pub const MAX_INDEX_LINES: usize = 200;
pub const MAX_INDEX_BYTES: usize = 25 * 1024;

#[derive(Debug, Clone)]
pub struct ToolSpec {
    /// Fixed registration number. Tools are ordered by this, so renaming or adding one
    /// at the end does not reshuffle the rest.
    pub id: u32,
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

/// Shared memory for a group of projects. Bigger groups are placed first, because their
/// text is the part that stays the same when switching between projects.
#[derive(Debug, Clone)]
pub struct SharedCore {
    pub projects: Vec<String>,
    pub text: String,
}

#[derive(Debug, Clone, Default)]
pub struct PrefixInput {
    pub preamble: String,
    pub tools: Vec<ToolSpec>,
    pub shared: Vec<SharedCore>,
    pub agents_md: String,
    pub memory_index: String,
    pub skills: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Prefix {
    pub system: String,
    pub tools: Value,
    pub hash: String,
    pub tokens: usize,
    /// Text that looks like it changes between runs, such as a clock time or a UUID.
    pub volatile: Vec<String>,
}

static VOLATILE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b\d{4}-\d\d-\d\d[T ]\d\d:\d\d(?::\d\d)?|\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b",
    )
    .expect("static pattern")
});

pub fn build(mut input: PrefixInput) -> Prefix {
    input.tools.sort_by_key(|t| t.id);
    for s in &mut input.shared {
        s.projects.sort();
        s.projects.dedup();
    }
    input.shared.sort_by(|a, b| {
        b.projects.len().cmp(&a.projects.len()).then_with(|| a.projects.cmp(&b.projects))
    });
    input.skills.sort();
    input.skills.dedup();

    let mut parts = vec![clean(&input.preamble)];
    for s in &input.shared {
        parts.push(format!("## Shared by {}\n{}", s.projects.join(", "), clean(&s.text)));
    }
    if !input.agents_md.trim().is_empty() {
        parts.push(format!("## Project instructions\n{}", clean(&input.agents_md)));
    }
    if !input.memory_index.trim().is_empty() {
        parts.push(format!("## Memory index\n{}", cap_index(&clean(&input.memory_index))));
    }
    if !input.skills.is_empty() {
        parts.push(format!(
            "## Active skills\nRe-read these files before relying on them: {}",
            input.skills.join(", ")
        ));
    }
    let system = parts.join("\n\n");
    // serde_json maps are sorted, so key order is stable here.
    let tools = Value::Array(
        input
            .tools
            .iter()
            .map(|t| {
                json!({"type": "function", "function": {
                    "name": t.name, "description": t.description, "parameters": t.parameters,
                }})
            })
            .collect(),
    );
    let tools_text = tools.to_string();
    let mut hasher = blake3::Hasher::new();
    hasher.update(tools_text.as_bytes()).update(b"\0").update(system.as_bytes());
    Prefix {
        hash: hasher.finalize().to_hex().to_string(),
        tokens: estimate_tokens(&system) + estimate_tokens(&tools_text),
        volatile: VOLATILE.find_iter(&system).map(|m| m.as_str().to_owned()).collect(),
        system,
        tools,
    }
}

/// Same bytes whether a file was saved with Windows or Unix line endings.
fn clean(text: &str) -> String {
    text.replace("\r\n", "\n").trim().to_owned()
}

fn cap_index(text: &str) -> String {
    let mut out = String::new();
    for (i, line) in text.lines().enumerate() {
        if i >= MAX_INDEX_LINES || out.len() + line.len() + 1 > MAX_INDEX_BYTES {
            // `memory_recall` searches notes, not this text, so do not send the model there.
            out.push_str("[index truncated]");
            return out;
        }
        out.push_str(line);
        out.push('\n');
    }
    out.trim_end().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(id: u32, name: &str) -> ToolSpec {
        ToolSpec {
            id,
            name: name.into(),
            description: "d".into(),
            parameters: json!({"type": "object", "b": 1, "a": 2}),
        }
    }

    fn core(p: &[&str], text: &str) -> SharedCore {
        SharedCore { projects: p.iter().map(|s| s.to_string()).collect(), text: text.into() }
    }

    #[test]
    fn input_order_and_line_endings_do_not_change_the_bytes() {
        let a = build(PrefixInput {
            preamble: "hello\r\nworld".into(),
            tools: vec![tool(2, "a"), tool(1, "z")],
            shared: vec![core(&["web", "api"], "pair"), core(&["sdk", "web", "api"], "all")],
            skills: vec!["b".into(), "a".into()],
            ..Default::default()
        });
        let b = build(PrefixInput {
            preamble: "hello\nworld\n".into(),
            tools: vec![tool(1, "z"), tool(2, "a")],
            shared: vec![core(&["api", "sdk", "web"], "all"), core(&["api", "web"], "pair")],
            skills: vec!["a".into(), "b".into(), "a".into()],
            ..Default::default()
        });
        assert_eq!(a.hash, b.hash);
        assert_eq!(a.tools[0]["function"]["name"], "z");
        assert!(a.system.find("all").unwrap() < a.system.find("pair").unwrap());
    }

    #[test]
    fn projects_in_one_group_share_a_leading_trunk() {
        let make = |own: &str| {
            build(PrefixInput {
                preamble: "p".into(),
                shared: vec![core(&["a", "b", "c"], "shared rules")],
                agents_md: own.into(),
                ..Default::default()
            })
        };
        let (a, b) = (make("only in A"), make("only in B"));
        let same = a.system.bytes().zip(b.system.bytes()).take_while(|(x, y)| x == y).count();
        assert!(same > a.system.find("shared rules").unwrap() + "shared rules".len());
    }

    #[test]
    fn flags_volatile_text_and_caps_the_index() {
        let p = build(PrefixInput {
            preamble: "started 2026-12-28T10:15:00".into(),
            memory_index: "line\n".repeat(500),
            ..Default::default()
        });
        assert_eq!(p.volatile, ["2026-12-28T10:15:00"]);
        assert!(p.system.lines().count() < MAX_INDEX_LINES + 10);
        assert!(p.system.ends_with("\n[index truncated]"));
    }
}
