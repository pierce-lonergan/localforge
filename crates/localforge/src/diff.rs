//! What an edit changes, line by line.

use serde::Serialize;

const MAX_LINES: usize = 300;
const MAX_CHARS: usize = 400;
/// Larger blocks are shown as removed and added, because comparing takes this many steps.
const MAX_WORK: usize = 250_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Line {
    /// `' '` for a line that stays, `'-'` for one that goes and `'+'` for a new one.
    pub kind: char,
    pub text: String,
}

/// The change from `old` to `new`, cut to a size that can be shown.
pub fn lines(old: &str, new: &str) -> Vec<Line> {
    let (a, b): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    let compare = a.len().saturating_mul(b.len()) <= MAX_WORK;
    // `common[i][j]` is how many lines `a[i..]` and `b[j..]` can have in common.
    let mut common = vec![vec![0u32; b.len() + 1]; if compare { a.len() + 1 } else { 0 }];
    if compare {
        for (i, x) in a.iter().enumerate().rev() {
            for (j, y) in b.iter().enumerate().rev() {
                common[i][j] = if x == y { common[i + 1][j + 1] + 1 } else { common[i + 1][j].max(common[i][j + 1]) };
            }
        }
    }
    let (mut i, mut j, mut out) = (0, 0, Vec::new());
    while i < a.len() || j < b.len() {
        let both = compare && i < a.len() && j < b.len();
        let (kind, text) = if both && a[i] == b[j] {
            (' ', a[i])
        } else if i < a.len() && (!both || common[i + 1][j] >= common[i][j + 1]) {
            ('-', a[i])
        } else {
            ('+', b[j])
        };
        i += usize::from(kind != '+');
        j += usize::from(kind != '-');
        out.push((kind, text));
    }
    let more = out.len().saturating_sub(MAX_LINES);
    let mut shown: Vec<Line> = out.iter().take(MAX_LINES).map(|(kind, t)| Line { kind: *kind, text: t.chars().take(MAX_CHARS).collect() }).collect();
    if more > 0 {
        shown.push(Line { kind: ' ', text: format!("[{more} more lines]") });
    }
    shown
}

#[cfg(test)]
mod tests {
    use super::*;

    fn show(old: &str, new: &str) -> Vec<String> {
        lines(old, new).iter().map(|l| format!("{}{}", l.kind, l.text)).collect()
    }

    #[test]
    fn only_changed_lines_are_marked() {
        assert_eq!(show("a\nb\nc\nd", "a\nx\nc\nd\ne"), [" a", "-b", "+x", " c", " d", "+e"]);
        assert_eq!(show("", "a\nb"), ["+a", "+b"]);
        assert_eq!(show("a\nb", ""), ["-a", "-b"]);
        assert!(show("", "").is_empty());
    }

    #[test]
    fn a_large_edit_is_cut() {
        let text = |c: char| (0..2_000).map(|i| format!("{c}{i}\n")).collect::<String>();
        let shown = show(&text('a'), &text('b'));
        assert_eq!((shown.len(), shown[300].as_str()), (301, " [3700 more lines]"));
        assert_eq!(show("", &"x".repeat(9_000))[0].len(), MAX_CHARS + 1);
    }
}
