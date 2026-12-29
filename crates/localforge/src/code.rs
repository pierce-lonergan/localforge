//! The `code_query` tool and the `index` command.

use crate::tools;
use anyhow::{Context, Result, bail, ensure};
use localforge_memory::code::{CodeCall, CodeSymbol, NAME_ONLY};
use localforge_memory::store::Store;
use serde_json::Value;
use std::path::Path;
use std::time::Instant;

const MAX_LINES: usize = 80;
const MAX_CHARS: usize = 8_000;
const MAX_LINE: usize = 1_000;

/// Answer a question about the code from the index, after bringing it up to date.
pub fn query(store: &mut Store, project: &str, root: &Path, args: &Value) -> Result<String> {
    let (kind, name) = (tools::arg(args, "kind")?, tools::arg(args, "name")?.trim());
    ensure!(!name.is_empty(), "name is empty");
    let answer = match kind {
        "symbol" => symbols,
        "callers" => callers,
        "callees" => callees,
        "outline" => outline,
        other => bail!("kind must be symbol, callers, callees or outline, not '{other}'"),
    };
    let skipped = store.index_workspace(project, root)?.skipped;
    answer(store, project, name, &skipped)
}

fn symbols(store: &Store, project: &str, name: &str, skipped: &[String]) -> Result<String> {
    let found = store.code_symbols(project, name)?;
    if found.is_empty() {
        return missing(store, project, name, skipped);
    }
    let line = |s: &CodeSymbol| format!("{} {} {} | {}", place(s), s.kind, s.name, s.signature);
    Ok(cap(found.iter().map(line).collect()))
}

fn callers(store: &Store, project: &str, name: &str, skipped: &[String]) -> Result<String> {
    let found = store.code_symbols(project, name)?;
    if found.is_empty() {
        return missing(store, project, name, skipped);
    }
    let calls = store.code_callers(project, name)?;
    let mut lines = vec![format!("[{} call(s) to {}]", calls.len(), list(&found, 3))];
    lines.extend(calls.iter().map(|c| {
        let caller = c.caller.as_deref().unwrap_or("(top level)");
        let target = if found.len() > 1 && c.targets.len() == 1 { format!(" -> {}", c.targets[0].name) } else { String::new() };
        format!("{}:{} {caller}{target}{}", c.path, c.line, doubt(c))
    }));
    let rest = store.code_unlinked(project, name)?;
    let mut text = cap(lines);
    if calls.is_empty() {
        text += "\n[only direct calls are counted, so it may still be used as a value, such as a callback; use search to find out]";
    }
    if rest > 0 {
        text += &format!("\n[{rest} more call(s) use this name but point outside the project or could not be linked]");
    }
    Ok(text)
}

fn callees(store: &Store, project: &str, name: &str, skipped: &[String]) -> Result<String> {
    let found = store.code_symbols(project, name)?;
    if found.is_empty() {
        return missing(store, project, name, skipped);
    }
    let calls = store.code_callees(project, name)?;
    let mut lines = Vec::new();
    for s in &found {
        lines.push(format!("[calls in {} {}]", s.name, place(s)));
        let mut linked: Vec<(&CodeCall, Vec<usize>)> = Vec::new();
        let mut unknown: Vec<&str> = Vec::new();
        for c in calls.iter().filter(|c| made_by(c, s)) {
            if c.targets.is_empty() {
                if !unknown.contains(&c.name.as_str()) {
                    unknown.push(&c.name);
                }
            } else if let Some((_, at)) = linked.iter_mut().find(|(l, _)| l.targets == c.targets) {
                if at.last() != Some(&c.line) {
                    at.push(c.line);
                }
            } else {
                linked.push((c, vec![c.line]));
            }
        }
        lines.extend(linked.iter().map(|(c, at)| {
            let t = &c.targets[0];
            let more = if at.len() > 10 { format!(" and {} more", at.len() - 10) } else { String::new() };
            let at: Vec<String> = at.iter().take(10).map(usize::to_string).collect();
            format!("{} {} {}, called on line {}{more}{}", place(t), t.kind, t.name, at.join(", "), doubt(c))
        }));
        if linked.is_empty() && unknown.is_empty() && lines.len() < MAX_LINES {
            lines.push(no_calls(store, project, s)?);
        }
        if !unknown.is_empty() {
            let more = unknown.len().saturating_sub(30);
            unknown.truncate(30);
            let more = if more > 0 { format!(" and {more} more") } else { String::new() };
            lines.push(format!("outside the project or not linked: {}{more}", unknown.join(", ")));
        }
    }
    Ok(cap(lines))
}

/// A class makes no calls itself, so name the functions in it to ask about instead.
fn no_calls(store: &Store, project: &str, s: &CodeSymbol) -> Result<String> {
    let inside = |o: &CodeSymbol| {
        let rest = o.name.strip_prefix(s.name.as_str()).unwrap_or_default();
        rest.starts_with(['.', ':']) && matches!(o.kind.as_str(), "method" | "function" | "associated fn")
    };
    let mut parts = store.code_outline(project, &s.path)?.symbols;
    parts.retain(inside);
    Ok(if parts.is_empty() { "[no calls]".into() } else { format!("[no calls outside {}]", list(&parts, 5)) })
}

fn outline(store: &Store, project: &str, path: &str, skipped: &[String]) -> Result<String> {
    let end = format!("/{}", path.replace('\\', "/").trim_start_matches("./"));
    let o = store.code_outline(project, path).or_else(|e| match skipped.iter().find(|p| format!("/{p}").ends_with(&end)) {
        Some(p) => bail!("{p} is not in the index because it is too large, not UTF-8 or not readable"),
        None => Err(e.into()),
    })?;
    let mut lines = vec![format!("[{}]", o.path)];
    if o.partial {
        lines.push("[this file has syntax errors, so some symbols may be missing]".into());
    }
    if o.symbols.is_empty() {
        lines.push("[no symbols]".into());
    }
    lines.extend(o.symbols.iter().map(|s| format!("{}-{} {} {} | {}", s.start_line, s.end_line, s.kind, s.name, s.signature)));
    Ok(cap(lines))
}

fn missing(store: &Store, project: &str, name: &str, skipped: &[String]) -> Result<String> {
    let similar = store.code_similar(project, name, 8)?;
    let mut hint = if similar.is_empty() { String::new() } else { format!(" Similar names: {}", similar.join(", ")) };
    if !skipped.is_empty() {
        let end = if skipped.len() > 5 { ", ..." } else { "" };
        let some = skipped[..skipped.len().min(5)].join(", ");
        hint += &format!(" Not read because they are too large, not UTF-8 or not readable: {} file(s), {some}{end}", skipped.len());
    }
    Ok(format!("[no definition of {name} in the Rust, Python, JavaScript or TypeScript files that git does not ignore.{hint}]"))
}

fn made_by(c: &CodeCall, s: &CodeSymbol) -> bool {
    c.path == s.path && c.caller.as_deref() == Some(&s.name) && (s.start_line..=s.end_line).contains(&c.line)
}

fn place(s: &CodeSymbol) -> String {
    format!("{}:{}-{}", s.path, s.start_line, s.end_line)
}

fn list(symbols: &[CodeSymbol], most: usize) -> String {
    let names: Vec<String> = symbols.iter().take(most).map(|s| format!("{} {}:{}", s.name, s.path, s.start_line)).collect();
    let more = symbols.len().saturating_sub(most);
    let more = if more > 0 { format!(" and {more} more") } else { String::new() };
    format!("{}{more}", names.join(" or "))
}

/// Say so when a link is only a guess from the name.
fn doubt(c: &CodeCall) -> String {
    match c.targets.len() {
        0 | 1 if c.confidence <= NAME_ONLY => " (matched by name only)".into(),
        0 | 1 => String::new(),
        _ => format!(" (ambiguous: {})", list(&c.targets, 3)),
    }
}

fn cap(lines: Vec<String>) -> String {
    let mut out = String::new();
    for (i, line) in lines.iter().enumerate() {
        // Shorten a long line, so that it does not push out everything after it.
        let cut = line.char_indices().nth(MAX_LINE).map(|(at, _)| &line[..at]);
        let (line, end) = (cut.unwrap_or(line), if cut.is_some() { "...\n" } else { "\n" });
        if i == MAX_LINES || out.len() + line.len() > MAX_CHARS {
            return format!("{out}[{} more lines left out, ask about something more specific]", lines.len() - i);
        }
        out.push_str(line);
        out.push_str(end);
    }
    out.truncate(out.trim_end().len());
    out
}

/// Index a workspace from the command line.
pub fn index(workspace: &Path) -> Result<()> {
    let root = workspace.canonicalize().context("workspace not found")?;
    let mut store = crate::data::open_store(&root, &crate::data::embedder())?;
    let start = Instant::now();
    let r = store.index_workspace(&crate::data::project_name(&root), &root)?;
    let ms = start.elapsed().as_secs_f64() * 1000.0;
    println!("files:    {} ({} updated, {} removed, {} skipped, {} with syntax errors)", r.files, r.updated, r.removed, r.skipped.len(), r.partial);
    for path in &r.skipped {
        println!("skipped:  {path}");
    }
    println!("symbols:  {}", r.symbols);
    println!("calls:    {} ({} linked to a definition, {} of those ambiguous)", r.calls, r.linked, r.ambiguous);
    println!("time:     {ms:.0} ms");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use localforge_memory::embed::HashEmbedder;
    use serde_json::json;

    fn ask(files: &[(&str, &str)], kind: &str, name: &str) -> Result<String> {
        let dir = tempfile::tempdir().unwrap();
        for (path, text) in files {
            std::fs::write(dir.path().join(path), text).unwrap();
        }
        let mut store = Store::in_memory(&HashEmbedder::new(256)).unwrap();
        query(&mut store, "p", dir.path(), &json!({"kind": kind, "name": name}))
    }

    const FILES: &[(&str, &str)] = &[
        ("a.rs", "pub struct A;\nimpl A {\n    pub fn run(&self) { step(); step(); self.stop(); v.push(1) }\n    fn stop(&self) {}\n}\nfn step() {}\n"),
        ("b.rs", "pub struct B;\nimpl B { pub fn run(&self) {} }\nfn go(a: A) {\n    a.run();\n    a.stop();\n    Other::stop();\n}\n"),
        ("bad.py", "def ok():\n    pass\ndef (:\n"),
    ];

    #[test]
    fn answers_are_compact_and_mark_doubt() {
        assert_eq!(ask(FILES, "symbol", "step").unwrap(), "a.rs:6-6 function step | fn step()");
        assert_eq!(
            ask(FILES, "callers", "A::stop").unwrap(),
            "[2 call(s) to A::stop a.rs:4]\na.rs:3 A::run\nb.rs:5 go (matched by name only)\n\
             [1 more call(s) use this name but point outside the project or could not be linked]"
        );
        assert_eq!(
            ask(FILES, "callers", "run").unwrap(),
            "[1 call(s) to A::run a.rs:3 or B::run b.rs:2]\nb.rs:4 go (ambiguous: A::run a.rs:3 or B::run b.rs:2)"
        );
        assert_eq!(
            ask(FILES, "callees", "A::run").unwrap(),
            "[calls in A::run a.rs:3-3]\na.rs:6-6 function step, called on line 3\n\
             a.rs:4-4 method A::stop, called on line 3\noutside the project or not linked: push"
        );
        let bad = ask(FILES, "outline", "./bad.py").unwrap();
        assert!(bad.starts_with("[bad.py]\n[this file has syntax errors") && bad.contains("1-2 function ok"), "{bad}");
    }

    #[test]
    fn no_calls_does_not_sound_like_no_use() {
        let text = ask(&[("a.py", "def work(x):\n    pass\n\npool.submit(work)\n")], "callers", "work").unwrap();
        assert!(text.starts_with("[0 call(s) to work a.py:1]\n[only direct calls") && text.contains("use search"), "{text}");
        assert!(!ask(FILES, "callers", "step").unwrap().contains("use search"));
    }

    #[test]
    fn misses_and_bad_arguments_are_explained() {
        assert!(ask(FILES, "symbol", "ste").unwrap().contains("Similar names: step"));
        assert!(ask(FILES, "outline", "none.rs").is_err());
        assert!(ask(FILES, "who", "x").unwrap_err().to_string().contains("callers"));
        assert!(ask(FILES, "symbol", " ").is_err());
    }

    #[test]
    fn files_that_were_not_read_are_named() {
        let big = format!("fn late() {{}}\n//{}", "x".repeat(1 << 20));
        let files = [("a.rs", "fn early() {}\n"), ("big.rs", &big)];
        for kind in ["symbol", "callers", "callees"] {
            let text = ask(&files, kind, "late").unwrap();
            assert!(text.contains("Not read") && text.contains("1 file(s), big.rs]"), "{text}");
        }
        assert!(ask(&files, "outline", "./big.rs").unwrap_err().to_string().contains("too large"));
        assert!(!ask(FILES, "symbol", "late").unwrap().contains("Not read"));
    }

    #[test]
    fn callees_are_never_left_out_without_a_word() {
        let long: String = (0..30).map(|i| format!("    x.{}{i}()\n", "n".repeat(100))).collect();
        let many = "    go()\n".repeat(2_000);
        let text = format!("def go():\n    pass\nclass P:\n    def a(self):\n        go()\ndef big():\n{long}{many}    stop()\ndef stop():\n    pass\n");
        let ask = |name| ask(&[("a.py", &text)], "callees", name).unwrap();
        let big = ask("big");
        assert!(big.contains("function go, called on line 37, ") && big.contains(" and 1990 more\n"), "{big}");
        assert!(big.contains("function stop, called on line 2037\n") && big.ends_with("..."), "{big}");
        assert_eq!(ask("go"), "[calls in go a.py:1-2]\n[no calls]");
        assert_eq!(ask("P"), "[calls in P a.py:3-5]\n[no calls outside P.a a.py:4]");
    }

    #[test]
    fn long_answers_are_capped() {
        let many: String = (0..500).map(|i| format!("fn f{i}() {{ go() }}\n")).collect::<String>() + "fn go() {}\n";
        for (kind, name) in [("outline", "m.rs"), ("callers", "go")] {
            let text = ask(&[("m.rs", &many)], kind, name).unwrap();
            assert!(text.len() < MAX_CHARS + 200 && text.contains("more lines left out"), "{text}");
        }
    }
}
