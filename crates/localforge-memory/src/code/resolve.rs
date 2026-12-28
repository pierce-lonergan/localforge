//! Decide which definitions a call could mean, by name only and without guessing.

use super::extract::{Form, Lang};
use super::{AMBIGUOUS, NAME_ONLY, SAME_FILE, UNIQUE};
use std::collections::HashMap;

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

/// Every definition with one name in one language, arranged so that a call does not have to be
/// compared with all of them. The lists hold positions in `all`.
#[derive(Debug, Default)]
pub(super) struct Targets {
    all: Vec<Target>,
    methods: Vec<usize>,
    macros: Vec<usize>,
    /// What a plain `name()` can reach from another file.
    free: Vec<usize>,
    by_file: HashMap<i64, InFile>,
    /// By each part of the path before the name.
    by_part: HashMap<String, Vec<usize>>,
    fits: HashMap<Vec<String>, Fits>,
}

#[derive(Debug, Default)]
struct InFile {
    all: Vec<usize>,
    macros: Vec<usize>,
    /// What a plain `name()` can reach, by enclosing scope.
    free: HashMap<Vec<String>, Vec<usize>>,
    fits: HashMap<Vec<String>, Fits>,
}

/// What a path can mean. Neither list has more than `MAX_TARGETS + 1` entries.
#[derive(Debug, Default, Clone)]
struct Fits {
    all: Vec<usize>,
    /// Nothing is missing between the name and the part before it.
    direct: Vec<usize>,
    /// One of them is a value, such as an object.
    value: bool,
}

impl Targets {
    pub(super) fn new(all: Vec<Target>) -> Self {
        let mut t = Self::default();
        for (i, target) in all.iter().enumerate() {
            let here = t.by_file.entry(target.file).or_default();
            here.all.push(i);
            match target.kind.as_str() {
                "method" => t.methods.push(i),
                "macro" => {
                    t.macros.push(i);
                    here.macros.push(i);
                }
                _ if target.is_free() => {
                    here.free.entry(target.scope().to_vec()).or_default().push(i);
                    if !target.local {
                        t.free.push(i);
                    }
                }
                _ => {}
            }
            let before = &target.path[..target.path.len() - 1];
            for part in before {
                let list = t.by_part.entry(part.clone()).or_default();
                // `a/a/a.rs` has the same part more than once.
                if list.last() != Some(&i) {
                    list.push(i);
                }
            }
        }
        Self { all, ..t }
    }

    pub(super) fn len(&self) -> usize {
        self.all.len()
    }

    fn link(&self, found: impl IntoIterator<Item = usize>, confidence: f64) -> (Vec<i64>, f64) {
        let ids: Vec<i64> = found.into_iter().take(MAX_TARGETS + 1).map(|i| self.all[i].id).collect();
        match ids.len() {
            0 => (ids, 0.0),
            1 => (ids, confidence),
            n if n <= MAX_TARGETS => (ids, AMBIGUOUS),
            _ => (vec![], 0.0),
        }
    }

    /// Every method with the called name.
    pub(super) fn methods(&self) -> (Vec<i64>, f64) {
        self.link(self.methods.iter().copied(), NAME_ONLY)
    }

    /// The default export of the module at `path`, if `self` holds the default exports.
    pub(super) fn default_of(&self, path: &[String]) -> Option<i64> {
        let mut found = holding(&self.by_part, path)?.iter().filter(|&&i| self.all[i].is_in(path));
        let id = self.all[*found.next()?].id;
        found.next().is_none().then_some(id)
    }

    /// Whether `path` can be a value, such as an object.
    pub(super) fn has_value(&mut self, path: &[String]) -> bool {
        self.fits(path).value
    }

    /// What `path` can mean outside its own file.
    fn fits(&mut self, path: &[String]) -> Fits {
        if !self.fits.contains_key(path) {
            let near = path.split_last().and_then(|(_, before)| holding(&self.by_part, before));
            let outside = |i: &usize| !self.all[*i].local;
            let found = match near {
                Some(near) => fits(&self.all, near.iter().copied().filter(outside), path),
                None => fits(&self.all, (0..self.all.len()).filter(outside), path),
            };
            self.fits.insert(path.to_vec(), found);
        }
        self.fits[path].clone()
    }

    /// What `path` can mean in this file.
    fn fits_in(&mut self, file: i64, path: &[String]) -> Fits {
        let Some(here) = self.by_file.get_mut(&file) else { return Fits::default() };
        if !here.fits.contains_key(path) {
            here.fits.insert(path.to_vec(), fits(&self.all, here.all.iter().copied(), path));
        }
        here.fits[path].clone()
    }

    fn by_path(&mut self, site: &Site) -> (Vec<i64>, f64) {
        let any = self.fits(&site.path);
        if site.path[0].is_empty() {
            // The path names a module, so the caller's own file is no better than another,
            // and in Rust a method needs its type in the path.
            let whole = |i: &usize| site.lang != Lang::Rust || !matches!(self.all[*i].kind.as_str(), "method" | "associated fn");
            let found = if any.direct.is_empty() { any.all.into_iter().filter(whole).collect() } else { any.direct };
            let here = found.iter().all(|i| self.all[*i].file == site.file);
            return self.link(found, if here { SAME_FILE } else { UNIQUE });
        }
        // With `store::open`, a function in that file comes before `Store::open` in it.
        let here = self.fits_in(site.file, &site.path);
        for (found, confidence) in [(here.direct, SAME_FILE), (any.direct, UNIQUE), (here.all, SAME_FILE)] {
            if !found.is_empty() {
                return self.link(found, confidence);
            }
        }
        self.link(any.all, UNIQUE)
    }

    /// The possible targets and how much to trust them. No match gives an empty list.
    pub(super) fn resolve(&mut self, site: &Site) -> (Vec<i64>, f64) {
        match site.form {
            Form::Path => self.by_path(site),
            Form::Own => {
                let own = self.by_path(site);
                if own.0.is_empty() { self.methods() } else { own }
            }
            Form::Method => self.methods(),
            Form::Super => {
                let same = |t: &Target| t.file == site.file && t.path.iter().rev().nth(1) == site.path.first();
                self.link(self.methods.iter().copied().filter(|&i| !same(&self.all[i])), NAME_ONLY)
            }
            Form::Builtin => (vec![], 0.0),
            Form::Macro => match self.by_file.get(&site.file).filter(|f| !f.macros.is_empty()) {
                Some(here) => self.link(here.macros.iter().copied(), SAME_FILE),
                None => self.link(self.macros.iter().copied(), UNIQUE),
            },
            Form::Bare => {
                let here = self.by_file.get(&site.file);
                let visible = here.and_then(|f| (0..=site.scope.len()).rev().find_map(|d| f.free.get(&site.scope[..d])));
                match visible {
                    Some(found) => self.link(found.iter().copied(), SAME_FILE),
                    // Not defined or imported here, so only the name connects them.
                    None => self.link(self.free.iter().copied(), NAME_ONLY),
                }
            }
        }
    }
}

/// The shortest list for a part of `path`. Everything that fits is in each of them. `None` if
/// the path has no parts.
fn holding<'a>(by_part: &'a HashMap<String, Vec<usize>>, path: &[String]) -> Option<&'a [usize]> {
    let parts = path.iter().filter(|p| !p.is_empty());
    parts.map(|p| by_part.get(p).map_or(&[][..], Vec::as_slice)).min_by_key(|l| l.len())
}

fn fits(all: &[Target], near: impl Iterator<Item = usize>, path: &[String]) -> Fits {
    let mut fits = Fits::default();
    for i in near {
        let t = &all[i];
        if matches!(t.kind.as_str(), "macro" | "module") || !names(path, &t.path) {
            continue;
        }
        fits.value |= t.kind == "const";
        if t.is_direct(path) && fits.direct.len() <= MAX_TARGETS {
            fits.direct.push(i);
        }
        if fits.all.len() <= MAX_TARGETS {
            fits.all.push(i);
        }
    }
    fits
}
