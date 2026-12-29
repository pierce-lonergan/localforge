//! Makes untrusted text safe to show to a person.

/// Untrusted text for the terminal, without anything that moves the cursor, hides text or
/// reorders it.
pub fn safe(s: &str) -> String {
    s.replace("\r\n", "\n")
        .chars()
        .map(|c| match c {
            '\n' | '\t' => c,
            c if c.is_control() => '\u{fffd}',
            '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2028}' | '\u{2029}' | '\u{2066}'..='\u{2069}' => '\u{fffd}',
            c => c,
        })
        .collect()
}

/// The same on a single line of limited length.
pub fn safe_line(s: &str) -> String {
    let s = safe(s).replace(['\n', '\t'], " ");
    if s.chars().count() <= 300 { s } else { s.chars().take(300).chain("...".chars()).collect() }
}

/// Escaped lines, with long runs of one character and repeated lines written as a number.
/// As padding they could push the part that matters off the screen. Also says whether
/// anything was written as a number. `escape` is one of the two functions below.
pub fn without_padding<'a>(lines: impl Iterator<Item = &'a str>, escape: fn(char) -> String) -> (Vec<String>, bool) {
    let mut groups: Vec<(&str, usize)> = vec![];
    for line in lines {
        match groups.last_mut() {
            Some((last, n)) if *last == line => *n += 1,
            _ => groups.push((line, 1)),
        }
    }
    let mut shortened = false;
    let short = |(line, n): (&str, usize)| {
        let mut out = String::new();
        for run in line.chars().collect::<Vec<_>>().chunk_by(|a, b| a == b) {
            let c = escape(run[0]);
            shortened |= run.len() > 40;
            out += &if run.len() > 40 { format!("[{} times '{c}']", run.len()) } else { c.repeat(run.len()) };
        }
        shortened |= n > 1;
        if n > 1 { format!("{out} [{n} times]") } else { out }
    };
    let lines = groups.into_iter().map(short).collect();
    (lines, shortened)
}

/// The path of a file in a question. It is never cut, because its end says which file it is.
pub fn whole_path(path: &str, escape: fn(char) -> String) -> String {
    without_padding(std::iter::once(path), escape).0.concat()
}

/// A character as shown in a question, where a hidden one has to be seen.
pub fn for_terminal(c: char) -> String {
    // Rust escapes a mark that stands first, but Hindi or Thai cannot be read without
    // theirs. Variation selectors are invisible, so only the common one for emoji stays.
    match c {
        '\u{fe00}'..='\u{fe0e}' | '\u{e0100}'..='\u{e01ef}' => c.escape_debug().to_string(),
        c => format!("x{c}").escape_debug().skip(1).collect(),
    }
}

/// The same for a window, where quotes, tabs and the backslashes of a path stay as they are.
pub fn for_window(c: char) -> String {
    if matches!(c, '"' | '\'' | '\\' | '\t') { c.into() } else { for_terminal(c) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_text_keeps_lines_but_no_controls() {
        assert_eq!(safe("a\r\nb\tc\u{1b}[8m\u{202e}d\r"), "a\nb\tc\u{fffd}[8m\u{fffd}d\u{fffd}");
        assert_eq!(safe_line("a\nrun this command?").lines().count(), 1);
    }
}
