//! Decide which definitions a call could mean, by name only and without guessing.

use super::extract::{Form, Lang};
use super::{AMBIGUOUS, NAME_ONLY, SAME_FILE, UNIQUE};

/// A name with more matches than this says nothing useful, so it is left unlinked.
const MAX_TARGETS: usize = 16;

/// A definition whose name matches the call.
#[derive(Debug)]
pub(super) struct Target {
    pub id: i64,
    pub file: i64,
    pub lang: Lang,
    pub kind: String,
    pub local: bool,
    /// Folders, file, enclosing scopes and name.
    pub path: Vec<String>,
    /// How many parts of `path` belong to the file.
    pub in_file: usize,
}

impl Target {
    pub(super) fn new(id: i64, file: i64, file_path: &str, kind: String, local: bool, qualified: &str) -> Option<Self> {
        let lang = Lang::of(file_path)?.family();
        let mut path = file_parts(file_path);
        let in_file = path.len();
        path.extend(scope_parts(lang, qualified));
        Some(Self { id, file, lang, kind, local, path, in_file })
    }

    /// Something a plain `name()` can reach.
    fn is_free(&self) -> bool {
        matches!(self.kind.as_str(), "function" | "class" | "struct" | "type" | "const" | "static")
    }

    /// Whether nothing is missing between the last two parts of `path`.
    fn is_direct(&self, path: &[String]) -> bool {
        let Some(inside) = path.len().checked_sub(2).map(|i| &path[i]) else { return false };
        let mut above = &self.path[..self.path.len() - 1];
        if above.last() != Some(inside) && above.len() == self.in_file && above.last().is_some_and(|f| is_index(f)) {
            above = &above[..above.len() - 1];
        }
        above.last().map_or(inside.is_empty(), |last| last == inside)
    }

    /// Whether it is defined in the module at `path`, which can be a file or a folder.
    pub(super) fn is_in(&self, path: &[String]) -> bool {
        let file = &self.path[..self.in_file];
        let folder = file.split_last().filter(|(name, folder)| is_index(name) && !folder.is_empty());
        names(path, file) || folder.is_some_and(|(_, folder)| names(path, folder))
    }

    fn scope(&self) -> &[String] {
        &self.path[self.in_file..self.path.len() - 1]
    }
}

#[derive(Debug)]
pub(super) struct Site {
    pub file: i64,
    pub lang: Lang,
    pub form: Form,
    pub path: Vec<String>,
    /// Scopes around the call, ending with the caller itself.
    pub scope: Vec<String>,
}

impl Site {
    /// What comes before the name, where the language allows that to be a value.
    pub(super) fn object(&self) -> Option<&String> {
        self.path.iter().rev().nth(1).filter(|_| self.form == Form::Path && self.lang != Lang::Rust)
    }
}

/// Files that stand for their folder, so their name is not part of a path in code.
pub(super) fn is_index(file: &str) -> bool {
    matches!(file, "main" | "lib" | "mod" | "index" | "__init__")
}

/// Folders and file name without its extension.
pub(super) fn file_parts(path: &str) -> Vec<String> {
    let stem = path.rsplit_once('.').map_or(path, |(s, _)| s);
    let stem = stem.strip_suffix(".d").unwrap_or(stem);
    stem.split('/').map(same_dash).collect()
}

pub(super) fn scope_parts(lang: Lang, qualified: &str) -> Vec<String> {
    let separator = if lang == Lang::Rust { "::" } else { "." };
    qualified.split(separator).filter(|p| !p.is_empty()).map(same_dash).collect()
}

/// The crate in folder `my-lib` is called `my_lib` in code.
pub(super) fn same_dash(part: &str) -> String {
    part.replace('-', "_")
}

/// Whether `path` names `target`. Parts may be left out, since re-exports hide some, but
/// every part that is given must be there in the same order. So `std::fs::read` does not
/// match a project's own `read`.
pub(super) fn names(path: &[String], target: &[String]) -> bool {
    let (pinned, path) = match path.split_first() {
        Some((first, rest)) if first.is_empty() => (true, rest),
        _ => (false, path),
    };
    let starts = |t: &[String]| path.first() == t.first() || is_index(&t[0]) && path.first() == t.get(1);
    if path.is_empty() || path.last() != target.last() || pinned && !starts(target) {
        return false;
    }
    let mut rest = target.iter();
    path.iter().all(|p| rest.any(|t| t == p))
}

/// The possible targets and how much to trust them. `named` holds every definition with
/// the called name. No match gives an empty list.
pub(super) fn resolve(site: &Site, named: &[Target]) -> (Vec<i64>, f64) {
    let known = || named.iter().filter(|t| t.lang == site.lang);
    let reachable = |t: &&Target| !t.local || t.file == site.file;
    let methods = || methods(site, named);
    let by_path = || {
        let fits = |t: &&Target| !matches!(t.kind.as_str(), "macro" | "module") && names(&site.path, &t.path);
        let all: Vec<&Target> = known().filter(reachable).filter(fits).collect();
        // With `store::open`, a function in that file comes before `Store::open` in it.
        let direct: Vec<&Target> = all.iter().filter(|t| t.is_direct(&site.path)).copied().collect();
        if site.path[0].is_empty() {
            // The path names a module, so the caller's own file is no better than another,
            // and in Rust a method needs its type in the path.
            let whole = |t: &&Target| site.lang != Lang::Rust || !matches!(t.kind.as_str(), "method" | "associated fn");
            let fit: Vec<&Target> = if direct.is_empty() { all.into_iter().filter(whole).collect() } else { direct };
            let here = fit.iter().all(|t| t.file == site.file);
            return link(fit, if here { SAME_FILE } else { UNIQUE });
        }
        nearest(site, if direct.is_empty() { all } else { direct })
    };
    match site.form {
        Form::Path => by_path(),
        Form::Own => {
            let own = by_path();
            if own.0.is_empty() { methods() } else { own }
        }
        Form::Method => methods(),
        Form::Super => {
            let same = |t: &&Target| t.file == site.file && t.path.iter().rev().nth(1) == site.path.first();
            link(known().filter(|t| t.kind == "method").filter(|t| !same(t)).collect(), NAME_ONLY)
        }
        Form::Builtin => (vec![], 0.0),
        Form::Macro => nearest(site, known().filter(|t| t.kind == "macro").collect()),
        Form::Bare => {
            let free: Vec<&Target> = known().filter(|t| t.is_free()).collect();
            let visible = |t: &&&Target| t.file == site.file && site.scope.starts_with(t.scope());
            let depth = free.iter().filter(visible).map(|t| t.scope().len()).max();
            match depth {
                Some(d) => link(free.iter().filter(visible).filter(|t| t.scope().len() == d).copied().collect(), SAME_FILE),
                // Not defined or imported here, so only the name connects them.
                None => link(free.into_iter().filter(|t| !t.local).collect(), NAME_ONLY),
            }
        }
    }
}

/// Every method with the called name.
pub(super) fn methods(site: &Site, named: &[Target]) -> (Vec<i64>, f64) {
    link(named.iter().filter(|t| t.lang == site.lang && t.kind == "method").collect(), NAME_ONLY)
}

fn nearest(site: &Site, all: Vec<&Target>) -> (Vec<i64>, f64) {
    let near: Vec<&Target> = all.iter().filter(|t| t.file == site.file).copied().collect();
    if near.is_empty() { link(all, UNIQUE) } else { link(near, SAME_FILE) }
}

fn link(targets: Vec<&Target>, confidence: f64) -> (Vec<i64>, f64) {
    let ids: Vec<i64> = targets.iter().map(|t| t.id).collect();
    match ids.len() {
        0 => (ids, 0.0),
        1 => (ids, confidence),
        n if n <= MAX_TARGETS => (ids, AMBIGUOUS),
        _ => (vec![], 0.0),
    }
}
