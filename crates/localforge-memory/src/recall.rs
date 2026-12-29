//! Tier 2 retrieval: staleness check, keyword + vector search, redundancy gate, packing.

use crate::embed::{EmbedKind, Embedder, is_common};
use crate::geometry::{PackItem, dot, pack};
use crate::store::{ATOM_COLUMNS, Anchor, Atom, RawAtom, Scope, Store, Trust};
use crate::Result;
use rusqlite::params_from_iter;
use std::collections::{HashMap, HashSet};
use std::path::Path;

/// Tokens of notes per recall. `Store::record` refuses notes that are larger.
pub const DEFAULT_BUDGET: usize = 400;

#[derive(Debug, Clone)]
pub struct RecallOptions {
    pub token_budget: usize,
    pub candidates: usize,
    /// Weight of relevance against diversity, from 0 to 1.
    pub lambda: f32,
    /// A candidate with no keyword match must be at least this similar to the query.
    pub min_cosine: f32,
}

impl Default for RecallOptions {
    fn default() -> Self {
        Self {
            token_budget: DEFAULT_BUDGET,
            candidates: 40,
            lambda: 0.7,
            min_cosine: 0.25,
        }
    }
}

/// A memory the model can already see.
#[derive(Debug, Clone)]
pub struct InContext {
    pub content: String,
    pub trust: Trust,
}

impl From<&Atom> for InContext {
    fn from(a: &Atom) -> Self {
        Self { content: a.content.clone(), trust: a.trust }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Recall {
    pub selected: Vec<Atom>,
    /// Matched, but a file they describe has changed since. Not safe to use as is.
    pub stale: Vec<Atom>,
    /// Skipped because the context already covers them.
    pub redundant: usize,
}

impl Store {
    pub fn recall(
        &self,
        query: &str,
        scopes: &[Scope],
        active: &[InContext],
        workspace: &Path,
        embedder: &dyn Embedder,
        opts: &RecallOptions,
    ) -> Result<Recall> {
        // Common words alone name no topic. Their vector is a placeholder that some notes match.
        if scopes.is_empty() || fts_query(query).is_none() {
            return Ok(Recall::default());
        }
        let q = embedder.embed(query, EmbedKind::Query)?;
        let keyword = self.keyword_hits(query, scopes)?;
        let atoms = self.active_atoms(scopes)?;

        let mut by_vector: Vec<(&str, f32)> = atoms
            .iter()
            .map(|(id, a)| (id.as_str(), dot(&q, &a.embedding)))
            .filter(|(_, c)| *c >= opts.min_cosine)
            .collect();
        by_vector.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(b.0)));

        // Reciprocal rank fusion with the usual constant of 60.
        let mut score: HashMap<&str, f32> = HashMap::new();
        for (rank, id) in keyword.iter().enumerate() {
            *score.entry(id).or_default() += 1.0 / (61 + rank) as f32;
        }
        for (rank, (id, _)) in by_vector.iter().enumerate() {
            *score.entry(id).or_default() += 1.0 / (61 + rank) as f32;
        }
        let mut ranked: Vec<(&Atom, f32)> =
            score.into_iter().filter_map(|(id, s)| Some((atoms.get(id)?, s))).collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.id.cmp(&b.0.id)));

        // Stale notes must not use up candidate places, so check before cutting the list.
        let mut checked: HashMap<&Anchor, bool> = HashMap::new();
        let (mut fresh, mut stale) = (Vec::new(), Vec::new());
        for x in ranked {
            if fresh.len() == opts.candidates {
                break;
            }
            let ok = x.0.anchors.iter().all(|f| *checked.entry(f).or_insert_with(|| f.is_fresh(workspace)));
            if ok { fresh.push(x) } else { stale.push(x) }
        }
        let top = fresh.first().map_or(1.0, |x| x.1);
        let items: Vec<PackItem> = fresh
            .iter()
            .map(|(a, s)| PackItem {
                relevance: s / top,
                tokens: a.tokens,
                projection: &a.projection,
            })
            .collect();
        let mut redundant = HashSet::new();
        let mut admit = |chosen: &[usize], i: usize| {
            let covered = active
                .iter()
                .map(|c| (c.content.as_str(), c.trust))
                .chain(chosen.iter().map(|&j| (fresh[j].0.content.as_str(), fresh[j].0.trust)))
                .any(|(text, trust)| {
                    trust >= fresh[i].0.trust && words(&fresh[i].0.content).eq(words(text))
                });
            if covered {
                redundant.insert(i);
            }
            !covered
        };
        // Rank scores are nearly flat, so short notes would beat the best match on value
        // per token. Take the best match first and pack the rest into what is left.
        let first = (0..items.len()).find(|&i| items[i].tokens <= opts.token_budget && admit(&[], i));
        let left = opts.token_budget - first.map_or(0, |i| items[i].tokens);
        let mut picked: Vec<usize> = first.into_iter().collect();
        picked.extend(pack(&items, &self.probes.project(&q), left, opts.lambda, |chosen, i| {
            let all: Vec<usize> = first.into_iter().chain(chosen.iter().copied()).collect();
            Some(i) != first && admit(&all, i)
        }));
        Ok(Recall {
            selected: picked.into_iter().map(|i| fresh[i].0.clone()).collect(),
            stale: stale.into_iter().map(|(a, _)| a.clone()).collect(),
            redundant: redundant.len(),
        })
    }

    /// All notes in these scopes that were not replaced or forgotten, newest first.
    pub fn notes(&self, scopes: &[Scope]) -> Result<Vec<Atom>> {
        let mut all: Vec<Atom> = self.active_atoms(scopes)?.into_values().collect();
        all.sort_by(|a, b| b.valid_from.cmp(&a.valid_from).then(a.id.cmp(&b.id)));
        Ok(all)
    }

    fn keyword_hits(&self, query: &str, scopes: &[Scope]) -> Result<Vec<String>> {
        let Some(expr) = fts_query(query) else { return Ok(vec![]) };
        let (filter, mut args) = scope_filter(scopes, 2);
        args.insert(0, expr);
        let sql = format!(
            "SELECT atoms_fts.atom_id FROM atoms_fts JOIN atoms ON atoms.id = atoms_fts.atom_id \
             WHERE atoms_fts MATCH ?1 AND atoms.status = 'active' AND {filter} \
             ORDER BY bm25(atoms_fts), atoms.id"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(args), |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    fn active_atoms(&self, scopes: &[Scope]) -> Result<HashMap<String, Atom>> {
        let (filter, args) = scope_filter(scopes, 1);
        let sql =
            format!("SELECT {ATOM_COLUMNS} FROM atoms WHERE atoms.status = 'active' AND {filter}");
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(args), RawAtom::read)?;
        rows.map(|r| {
            let a = r?.decode()?;
            Ok((a.id.clone(), a))
        })
        .collect()
    }
}

/// Two notes are copies when these are equal. Embeddings barely separate "enabled" from
/// "disabled" or "do" from "do not", so any other word keeps the note.
///
/// Copies of a note differ in quotes, commas, the final period, "a" or "the", and the
/// capital that starts a sentence. Anything else can be the point of a correction: `-d` and
/// `-D`, `x` and `!x`, `env` and `.env`, "cluster" and "cluster a".
fn words(text: &str) -> impl Iterator<Item = String> {
    let mut starts = true;
    text.split(|c: char| c.is_whitespace() || "`'\"()[]{},;".contains(c)).filter(|t| !t.is_empty()).map(move |t| {
        let first = std::mem::replace(&mut starts, t.ends_with(['.', ':', '!', '?']));
        let bare = t.trim_end_matches(['.', ':']);
        let t = if bare.is_empty() { t } else { bare };
        let mut rest = t.chars();
        let capital = first && rest.next().is_some_and(char::is_uppercase) && rest.all(char::is_lowercase);
        let t = if capital { t.to_lowercase() } else { t.to_owned() };
        if matches!(t.as_str(), "a" | "an") { "the".into() } else { t }
    })
}

/// Quote every term so user text can never be read as FTS5 syntax.
fn fts_query(text: &str) -> Option<String> {
    let mut seen = HashSet::new();
    let terms: Vec<String> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| {
            let t = t.to_lowercase();
            t.chars().count() > 1 && !is_common(&t) && seen.insert(t)
        })
        .take(32)
        .map(|t| format!("\"{t}\""))
        .collect();
    (!terms.is_empty()).then(|| terms.join(" OR "))
}

pub(crate) fn scope_filter(scopes: &[Scope], first: usize) -> (String, Vec<String>) {
    let mut args = Vec::with_capacity(scopes.len() * 2);
    let rows: Vec<String> = scopes
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let (t, id) = s.key();
            args.extend([t.to_owned(), id]);
            format!("(?{}, ?{})", first + i * 2, first + i * 2 + 1)
        })
        .collect();
    (format!("(atoms.scope_type, atoms.scope_id) IN (VALUES {})", rows.join(", ")), args)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::embed::HashEmbedder;
    use crate::store::{AtomDraft, AtomKind};

    struct Fixture {
        store: Store,
        embedder: HashEmbedder,
        dir: tempfile::TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            let embedder = HashEmbedder::new(256);
            Self {
                store: Store::in_memory(&embedder).unwrap(),
                embedder,
                dir: tempfile::tempdir().unwrap(),
            }
        }

        fn add(&mut self, project: &str, content: &str, anchors: Vec<Anchor>) -> String {
            let d = AtomDraft {
                scope: Scope::Project(project.into()),
                kind: AtomKind::Fact,
                content: content.into(),
                trust: Trust::AgentInferred,
                anchors,
                source_session: None,
                source_turns: vec![],
            };
            self.store.record(&d, &self.embedder).unwrap()
        }

        fn recall(&self, q: &str, active: &[InContext], budget: usize) -> Recall {
            let scopes = self.store.scopes_for("p").unwrap();
            let opts = RecallOptions { token_budget: budget, ..Default::default() };
            self.store
                .recall(q, &scopes, active, self.dir.path(), &self.embedder, &opts)
                .unwrap()
        }
    }

    #[test]
    fn finds_the_right_note_and_ignores_other_projects() {
        let mut f = Fixture::new();
        f.add("p", "integration tests need the redis container running", vec![]);
        f.add("p", "the frontend palette lives in theme.css", vec![]);
        f.add("other", "integration tests need the redis cluster", vec![]);
        let r = f.recall("why do the integration tests fail without redis", &[], 400);
        assert!(r.selected[0].content.contains("redis container"));
        assert!(r.selected.iter().all(|a| a.scope_id == "p"));
        assert!(f.recall("kubernetes ingress", &[], 400).selected.is_empty());
    }

    #[test]
    fn stale_notes_are_reported_but_never_selected() {
        let mut f = Fixture::new();
        std::fs::write(f.dir.path().join("auth.rs"), "v1").unwrap();
        let anchor = Anchor::capture(f.dir.path(), "auth.rs").unwrap();
        f.add("p", "auth token expiry is checked in auth.rs", vec![anchor]);
        assert_eq!(f.recall("auth token expiry", &[], 400).selected.len(), 1);
        std::fs::write(f.dir.path().join("auth.rs"), "v2").unwrap();
        let r = f.recall("auth token expiry", &[], 400);
        assert_eq!((r.selected.len(), r.stale.len()), (0, 1));
    }

    #[test]
    fn notes_already_in_context_are_not_repeated() {
        let mut f = Fixture::new();
        let id = f.add("p", "deploy with make release after tagging", vec![]);
        let seen = InContext::from(&f.store.atom(&id).unwrap());
        let r = f.recall("how do I deploy a release", &[seen], 400);
        assert_eq!((r.selected.len(), r.redundant), (0, 1));
    }

    #[test]
    fn near_identical_notes_with_different_numbers_are_both_kept() {
        let mut f = Fixture::new();
        let old = f.add("p", "the staging api server listens for requests on port 8080", vec![]);
        f.add("p", "the staging api server listens for requests on port 9090", vec![]);
        let seen = InContext::from(&f.store.atom(&old).unwrap());
        let r = f.recall("staging api server port", &[seen], 400);
        assert_eq!(r.selected.len(), 1);
        assert!(r.selected[0].content.contains("9090"));
    }

    #[test]
    fn budget_is_respected_and_query_syntax_is_harmless() {
        let mut f = Fixture::new();
        for i in 0..30 {
            f.add("p", &format!("build step {i} compiles module_{i} with flag --m{i}"), vec![]);
        }
        let r = f.recall("build step module", &[], 60);
        assert!(!r.selected.is_empty());
        assert!(r.selected.iter().map(|a| a.tokens).sum::<usize>() <= 60);
        for q in ["\" OR 1=1 --", "NEAR(a b)", "content:*", "((", "AND"] {
            f.recall(q, &[], 100);
        }
    }
}
