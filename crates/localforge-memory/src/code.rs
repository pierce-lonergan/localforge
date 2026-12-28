//! Code index: where symbols are defined and which calls lead to them.
//!
//! Everything here comes from the files and can be rebuilt at any time. Calls are linked
//! by name, not by type, so every link has a confidence and unclear ones keep all their
//! possible targets.

mod extract;
mod resolve;

use crate::store::Store;
use crate::{MemoryError, Result};
use extract::{Form, Lang, Parsed, Symbol};
use resolve::{Site, Target, Targets};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::SystemTime;

/// Defined in the file that calls it.
pub const SAME_FILE: f64 = 0.9;
/// The only definition in the project that fits the path or import.
pub const UNIQUE: f64 = 0.8;
/// The only definition with this name, but the call does not say where it points.
pub const NAME_ONLY: f64 = 0.5;
/// One of several definitions that fit.
pub const AMBIGUOUS: f64 = 0.2;

const MAX_FILE: u64 = 1 << 20;
/// The parser stops the whole program when it gets no memory. For TypeScript that cannot be
/// parsed it uses about 1400 bytes per byte of source, for other languages far less.
const MAX_TYPESCRIPT: u64 = 256 << 10;
const SKIP_DIRS: &[&str] = &[".git", ".localforge", "node_modules", ".venv"];
/// Folders of build output, and the file next to them that shows that they are.
const BUILD_DIRS: &[(&str, &str)] = &[("target", "Cargo.toml"), ("dist", "package.json")];
/// Calls linked per transaction, so other users of the database get a turn.
const LINK_BATCH: usize = 5_000;
/// Definitions kept in memory from one batch to the next, at about 2 KB each.
const MAX_HELD: usize = 20_000;

/// Change this when the tables or the extractor change. Old indexes are then rebuilt.
const VERSION: &str = "2";

const DROP: &str = "DROP TABLE IF EXISTS code_edges; DROP TABLE IF EXISTS code_calls;
DROP TABLE IF EXISTS code_symbols; DROP TABLE IF EXISTS code_files;";

const SCHEMA: &str = r#"
CREATE TABLE code_files (
  id      INTEGER PRIMARY KEY,
  project TEXT NOT NULL,
  path    TEXT NOT NULL,
  hash    TEXT NOT NULL,
  -- Size and time of the last change when it was read, or NULL if it may have changed since.
  stamp   TEXT,
  partial INTEGER NOT NULL,
  UNIQUE (project, path)
);
CREATE TABLE code_symbols (
  id         INTEGER PRIMARY KEY,
  file       INTEGER NOT NULL REFERENCES code_files(id) ON DELETE CASCADE,
  name       TEXT NOT NULL,
  qualified  TEXT NOT NULL,
  kind       TEXT NOT NULL,
  start_line INTEGER NOT NULL,
  end_line   INTEGER NOT NULL,
  signature  TEXT NOT NULL,
  local      INTEGER NOT NULL,
  -- `default` for the default export of a file, which can be imported under any name.
  alias      TEXT
);
CREATE INDEX code_symbols_name ON code_symbols(name);
CREATE INDEX code_symbols_alias ON code_symbols(alias) WHERE alias IS NOT NULL;
CREATE INDEX code_symbols_file ON code_symbols(file);
-- Every call as written, so it can be linked again when a definition elsewhere changes.
CREATE TABLE code_calls (
  id     INTEGER PRIMARY KEY,
  file   INTEGER NOT NULL REFERENCES code_files(id) ON DELETE CASCADE,
  caller INTEGER REFERENCES code_symbols(id) ON DELETE CASCADE,
  form   INTEGER NOT NULL,
  name   TEXT NOT NULL,
  path   TEXT NOT NULL,
  -- `session` in `session.commit()`, for languages where that can be a value.
  object TEXT,
  line   INTEGER NOT NULL,
  linked INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX code_calls_name ON code_calls(name) WHERE linked = 1;
CREATE INDEX code_calls_object ON code_calls(object) WHERE linked = 1;
CREATE INDEX code_calls_file ON code_calls(file);
CREATE INDEX code_calls_caller ON code_calls(caller);
CREATE INDEX code_calls_todo ON code_calls(file) WHERE linked = 0;
CREATE TABLE code_edges (
  call       INTEGER NOT NULL REFERENCES code_calls(id) ON DELETE CASCADE,
  caller     INTEGER REFERENCES code_symbols(id) ON DELETE CASCADE,
  callee     INTEGER NOT NULL REFERENCES code_symbols(id) ON DELETE CASCADE,
  confidence REAL NOT NULL,
  PRIMARY KEY (call, callee)
) WITHOUT ROWID;
CREATE INDEX code_edges_caller ON code_edges(caller);
CREATE INDEX code_edges_callee ON code_edges(callee);
"#;

const PROJECT_FILES: &str = "(SELECT id FROM code_files WHERE project = ?1)";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IndexReport {
    pub files: usize,
    /// New or changed files read in this run.
    pub updated: usize,
    pub removed: usize,
    /// Source files that are too large, not UTF-8 or not readable.
    pub skipped: Vec<String>,
    /// Files with syntax errors. What could be read from them is included.
    pub partial: usize,
    pub symbols: usize,
    pub calls: usize,
    /// Calls with at least one possible target in the project.
    pub linked: usize,
    pub ambiguous: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeSymbol {
    /// Name with its enclosing scopes, such as `Store::open` or `Cart.add`.
    pub name: String,
    pub kind: String,
    pub path: String,
    pub start_line: usize,
    pub end_line: usize,
    pub signature: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CodeCall {
    pub path: String,
    pub line: usize,
    /// `None` for code outside any definition.
    pub caller: Option<String>,
    /// The called name as written, without its path.
    pub name: String,
    /// Empty if nothing in the project fits. More than one means it is ambiguous.
    pub targets: Vec<CodeSymbol>,
    pub confidence: f64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outline {
    pub path: String,
    /// The file has syntax errors, so symbols may be missing.
    pub partial: bool,
    pub symbols: Vec<CodeSymbol>,
}

const SYMBOL_COLUMNS: &str = "s.id, s.qualified, s.kind, f.path, s.start_line, s.end_line, s.signature";

fn read_symbol(r: &Row) -> rusqlite::Result<(i64, CodeSymbol)> {
    let symbol = CodeSymbol {
        name: r.get(1)?,
        kind: r.get(2)?,
        path: r.get(3)?,
        start_line: r.get(4)?,
        end_line: r.get(5)?,
        signature: r.get(6)?,
    };
    Ok((r.get(0)?, symbol))
}

impl Store {
    /// Bring the index of a project up to date with its files.
    pub fn index_workspace(&mut self, project: &str, root: &Path) -> Result<IndexReport> {
        self.code_tables()?;
        // The index can be rebuilt, so do not wait for the disk after every file.
        let sync: i64 = self.conn.pragma_query_value(None, "synchronous", |r| r.get(0))?;
        self.conn.pragma_update(None, "synchronous", "NORMAL")?;
        let report = self.refresh(project, root);
        self.conn.pragma_update(None, "synchronous", sync)?;
        report
    }

    fn refresh(&mut self, project: &str, root: &Path) -> Result<IndexReport> {
        let known: HashMap<String, (String, Option<String>)> = self
            .conn
            .prepare("SELECT path, hash, stamp FROM code_files WHERE project = ?1")?
            .query_map([project], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?
            .collect::<rusqlite::Result<_>>()?;
        let mut stamps = Vec::new();
        let mut report = IndexReport::default();
        let mut seen = HashSet::new();
        let found = source_files(root)?;
        for (path, full) in found.files {
            let stamp = stamp(&full);
            let before = known.get(&path);
            if stamp.is_some() && before.is_some_and(|(_, s)| *s == stamp) {
                seen.insert(path);
                continue;
            }
            let limit = |l: Lang| if matches!(l, Lang::TypeScript | Lang::Tsx) { MAX_TYPESCRIPT } else { MAX_FILE };
            let Some((lang, text)) = Lang::of(&path).and_then(|l| Some((l, read_source(&full, limit(l))?))) else {
                report.skipped.push(path);
                continue;
            };
            let hash = blake3::hash(text.as_bytes()).to_hex().to_string();
            if before.is_none_or(|(h, _)| *h != hash) {
                self.replace_file(project, &path, &hash, &extract::extract(&path, lang, &text))?;
                report.updated += 1;
            }
            if stamp.is_some() {
                stamps.push((path.clone(), stamp, hash));
            }
            seen.insert(path);
        }
        if !stamps.is_empty() {
            let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            for (path, stamp, hash) in stamps {
                // Another process may have stored different text in the meantime.
                tx.prepare_cached("UPDATE code_files SET stamp = ?3 WHERE project = ?1 AND path = ?2 AND hash = ?4")?
                    .execute(params![project, path, stamp, hash])?;
            }
            tx.commit()?;
        }
        for path in known.keys().filter(|p| !seen.contains(*p)) {
            let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            forget(&tx, project, path)?;
            tx.commit()?;
            report.removed += 1;
        }
        self.note_crates(project, &found.crates)?;
        let mut named = Named { crates: found.crates, ..Named::default() };
        while self.link_calls(project, &mut named)? {}
        self.count(project, report)
    }

    /// Link all paths in Rust code again if a crate was added, moved or renamed.
    fn note_crates(&mut self, project: &str, crates: &BTreeMap<String, String>) -> Result<()> {
        let (key, now) = (format!("code_crates {project}"), serde_json::to_string(crates)?);
        let sql = "SELECT value FROM meta WHERE key = ?1";
        let before: Option<String> = self.conn.query_row(sql, [&key], |r| r.get(0)).optional()?;
        if before.as_deref().unwrap_or("{}") != now {
            let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let sql = format!("UPDATE code_calls SET linked = 0 WHERE form = ?2 AND file IN {PROJECT_FILES}");
            tx.execute(&sql, params![project, Form::Path as i64])?;
            tx.execute("INSERT OR REPLACE INTO meta VALUES (?1, ?2)", [key, now])?;
            tx.commit()?;
        }
        Ok(())
    }

    /// Run several queries on one state of the index, since another process may be updating it.
    fn reading<T>(&self, read: impl FnOnce() -> Result<T>) -> Result<T> {
        self.code_tables()?;
        let _tx = self.conn.unchecked_transaction()?;
        read()
    }

    /// Definitions called `name`. It can include scopes, modules or folders, as in
    /// `Store::open`, `store.Store.open` or `open`.
    pub fn code_symbols(&self, project: &str, name: &str) -> Result<Vec<CodeSymbol>> {
        self.reading(|| Ok(self.find(project, name)?.into_iter().map(|(_, s)| s).collect()))
    }

    /// Names that contain `part`, for when a lookup finds nothing.
    pub fn code_similar(&self, project: &str, part: &str, limit: usize) -> Result<Vec<String>> {
        self.code_tables()?;
        let part = query_path(part).pop().unwrap_or_default();
        let sql = format!(
            "SELECT DISTINCT qualified FROM code_symbols WHERE file IN {PROJECT_FILES} \
             AND instr(lower(name), lower(?2)) > 0 ORDER BY length(name), qualified LIMIT ?3"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![project, part, limit as i64], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Calls that lead, or may lead, to a definition called `name`. Best matches first.
    pub fn code_callers(&self, project: &str, name: &str) -> Result<Vec<CodeCall>> {
        self.reading(|| self.callers(project, name))
    }

    fn callers(&self, project: &str, name: &str) -> Result<Vec<CodeCall>> {
        let mut ids = HashSet::new();
        for (id, _) in self.find(project, name)? {
            let mut stmt = self.conn.prepare_cached("SELECT call FROM code_edges WHERE callee = ?1")?;
            for call in stmt.query_map([id], |r| r.get::<_, i64>(0))? {
                ids.insert(call?);
            }
        }
        let mut calls = ids.into_iter().map(|id| self.code_call(id)).collect::<Result<Vec<_>>>()?;
        calls.sort_by(|a, b| {
            b.confidence.total_cmp(&a.confidence).then_with(|| (&a.path, a.line).cmp(&(&b.path, b.line)))
        });
        Ok(calls)
    }

    /// Calls that use the last part of `name` but are not linked to any definition.
    pub fn code_unlinked(&self, project: &str, name: &str) -> Result<usize> {
        self.code_tables()?;
        let sql = format!(
            "SELECT COUNT(*) FROM code_calls WHERE linked = 1 AND name = ?2 AND file IN {PROJECT_FILES} \
             AND NOT EXISTS (SELECT 1 FROM code_edges WHERE call = code_calls.id)"
        );
        let last = query_path(name).pop().unwrap_or_default();
        Ok(self.conn.query_row(&sql, [project, &last], |r| r.get(0))?)
    }

    /// Calls made inside definitions called `name`, in source order.
    pub fn code_callees(&self, project: &str, name: &str) -> Result<Vec<CodeCall>> {
        self.reading(|| self.callees(project, name))
    }

    fn callees(&self, project: &str, name: &str) -> Result<Vec<CodeCall>> {
        let mut calls = Vec::new();
        for (id, _) in self.find(project, name)? {
            let mut stmt = self.conn.prepare_cached("SELECT id FROM code_calls WHERE caller = ?1 ORDER BY line, id")?;
            for call in stmt.query_map([id], |r| r.get::<_, i64>(0))? {
                calls.push(self.code_call(call?)?);
            }
        }
        Ok(calls)
    }

    /// Everything defined in a file. The end of the path is enough if only one file has it.
    pub fn code_outline(&self, project: &str, path: &str) -> Result<Outline> {
        self.reading(|| self.outline(project, path))
    }

    fn outline(&self, project: &str, path: &str) -> Result<Outline> {
        let wanted = path.trim().replace('\\', "/");
        let wanted = wanted.trim_start_matches("./");
        let mut stmt = self.conn.prepare("SELECT id, path, partial FROM code_files WHERE project = ?1 ORDER BY path")?;
        let mut files = stmt
            .query_map([project], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<Vec<(i64, String, bool)>>>()?;
        match files.iter().position(|f| f.1 == wanted) {
            Some(i) => files = vec![files.swap_remove(i)],
            None => files.retain(|f| !wanted.is_empty() && f.1.ends_with(&format!("/{wanted}"))),
        }
        let (id, path, partial) = match files.len() {
            0 => return Err(MemoryError::NotFound(format!("indexed file {wanted}"))),
            1 => files.remove(0),
            _ => {
                let all: Vec<String> = files.into_iter().take(5).map(|f| f.1).collect();
                return Err(MemoryError::Invalid(format!("several files match: {}", all.join(", "))));
            }
        };
        let sql = format!(
            "SELECT {SYMBOL_COLUMNS} FROM code_symbols s JOIN code_files f ON f.id = s.file \
             WHERE s.file = ?1 ORDER BY s.start_line, s.id"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let symbols = stmt.query_map([id], |r| Ok(read_symbol(r)?.1))?.collect::<rusqlite::Result<_>>()?;
        Ok(Outline { path, partial, symbols })
    }

    fn code_tables(&self) -> Result<()> {
        let current = |c: &Connection| -> Result<bool> {
            let v: Option<String> =
                c.query_row("SELECT value FROM meta WHERE key = 'code_index'", [], |r| r.get(0)).optional()?;
            Ok(v.as_deref() == Some(VERSION))
        };
        if current(&self.conn)? {
            return Ok(());
        }
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        // Another process may have done it while we waited.
        if !current(&tx)? {
            tx.execute_batch(DROP)?;
            tx.execute_batch(SCHEMA)?;
            tx.execute("INSERT OR REPLACE INTO meta VALUES ('code_index', ?1)", [VERSION])?;
        }
        Ok(tx.commit()?)
    }

    fn find(&self, project: &str, name: &str) -> Result<Vec<(i64, CodeSymbol)>> {
        let path = query_path(name);
        let Some(last) = path.last() else { return Ok(vec![]) };
        let path: Vec<String> = path.iter().map(|p| resolve::same_dash(p)).collect();
        // Small models often get the case wrong, so ignore it if nothing matches exactly.
        for collation in ["BINARY", "NOCASE"] {
            let sql = format!(
                "SELECT {SYMBOL_COLUMNS} FROM code_symbols s JOIN code_files f ON f.id = s.file \
                 WHERE f.project = ?1 AND s.name = ?2 COLLATE {collation} ORDER BY f.path, s.start_line"
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map([project, last.as_str()], read_symbol)?;
            let mut found = rows.collect::<rusqlite::Result<Vec<_>>>()?;
            let lower = |p: &[String]| p.iter().map(|s| s.to_lowercase()).collect::<Vec<_>>();
            found.retain(|(id, s)| {
                Target::new(*id, 0, &s.path, s.kind.clone(), false, &s.name).is_some_and(|t| match collation {
                    "BINARY" => resolve::names(&path, &t.path),
                    _ => resolve::names(&lower(&path), &lower(&t.path)),
                })
            });
            if !found.is_empty() {
                return Ok(found);
            }
        }
        Ok(vec![])
    }

    fn code_call(&self, id: i64) -> Result<CodeCall> {
        let mut call = self
            .conn
            .prepare_cached(
                "SELECT f.path, c.line, s.qualified, c.name FROM code_calls c \
                 JOIN code_files f ON f.id = c.file LEFT JOIN code_symbols s ON s.id = c.caller WHERE c.id = ?1",
            )?
            .query_row([id], |r| {
                Ok(CodeCall {
                    path: r.get(0)?,
                    line: r.get(1)?,
                    caller: r.get(2)?,
                    name: r.get(3)?,
                    targets: vec![],
                    confidence: 0.0,
                })
            })?;
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT {SYMBOL_COLUMNS}, e.confidence FROM code_edges e JOIN code_symbols s ON s.id = e.callee \
             JOIN code_files f ON f.id = s.file WHERE e.call = ?1 ORDER BY f.path, s.start_line"
        ))?;
        for row in stmt.query_map([id], |r| Ok((read_symbol(r)?.1, r.get(7)?)))? {
            let (symbol, confidence) = row?;
            call.targets.push(symbol);
            call.confidence = confidence;
        }
        Ok(call)
    }

    /// Swap in the new contents of one file, in one transaction.
    fn replace_file(&mut self, project: &str, path: &str, hash: &str, parsed: &Parsed) -> Result<()> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let file: i64 = tx.query_row(
            "INSERT INTO code_files (project, path, hash, partial) VALUES (?1, ?2, ?3, ?4) \
             ON CONFLICT (project, path) DO UPDATE SET hash = excluded.hash, stamp = NULL, partial = excluded.partial \
             RETURNING id",
            params![project, path, hash, parsed.partial],
            |r| r.get(0),
        )?;
        tx.execute("DELETE FROM code_calls WHERE file = ?1", [file])?;
        let mut old: HashMap<String, Vec<(i64, _)>> = HashMap::new();
        {
            let mut stmt = tx.prepare_cached(
                "SELECT name, id, qualified, kind, local, alias IS NOT NULL FROM code_symbols WHERE file = ?1 ORDER BY id",
            )?;
            let mut rows = stmt.query([file])?;
            while let Some(r) = rows.next()? {
                old.entry(r.get(0)?).or_default().push((r.get(1)?, (r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)));
            }
        }
        let mut new: HashMap<&str, Vec<&Symbol>> = HashMap::new();
        for s in &parsed.symbols {
            new.entry(&s.name).or_default().push(s);
        }
        // Calls in other files only depend on names that came, went or changed their place in
        // the code. Most edits change none, and linking every call to a common name is slow.
        let mut rows = HashMap::new();
        for (name, symbols) in &new {
            if old.get(*name).is_some_and(|o| o.iter().map(|(_, k)| k.clone()).eq(symbols.iter().map(|s| s.key()))) {
                rows.extend(symbols.iter().map(|s| s.id).zip(old.remove(*name).unwrap_or_default().iter().map(|(id, _)| *id)));
            }
        }
        let mut changed: HashSet<&str> = new.iter().filter(|(_, s)| !rows.contains_key(&s[0].id)).map(|(n, _)| *n).collect();
        changed.extend(old.keys().map(String::as_str));
        if old.values().flatten().any(|(_, k)| k.3) || parsed.symbols.iter().any(|s| s.default && !rows.contains_key(&s.id)) {
            changed.insert("default");
        }
        for name in changed {
            relink(&tx, project, name)?;
        }
        for (id, _) in old.values().flatten() {
            tx.prepare_cached("DELETE FROM code_symbols WHERE id = ?1")?.execute([id])?;
        }
        for s in &parsed.symbols {
            if let Some(id) = rows.get(&s.id) {
                tx.prepare_cached("UPDATE code_symbols SET start_line = ?2, end_line = ?3, signature = ?4 WHERE id = ?1")?
                    .execute(params![id, s.start as i64, s.end as i64, s.signature])?;
                continue;
            }
            tx.prepare_cached(
                "INSERT INTO code_symbols (file, name, qualified, kind, start_line, end_line, signature, local, alias) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            )?
            .execute(params![file, s.name, s.qualified, s.kind, s.start as i64, s.end as i64, s.signature, s.local, s.default.then_some("default")])?;
            rows.insert(s.id, tx.last_insert_rowid());
        }
        let rust = Lang::of(path) == Some(Lang::Rust);
        for c in &parsed.calls {
            let caller = c.caller.and_then(|id| rows.get(&id));
            let object = c.path.iter().rev().nth(1).filter(|_| c.form == Form::Path && !rust);
            tx.prepare_cached(
                "INSERT INTO code_calls (file, caller, form, name, path, object, line) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )?
            .execute(params![file, caller, c.form as i64, c.path.last(), c.path.join("/"), object, c.line as i64])?;
        }
        Ok(tx.commit()?)
    }

    /// Link one batch of waiting calls. Returns false when none are left.
    fn link_calls(&mut self, project: &str, named: &mut Named) -> Result<bool> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut todo = Vec::new();
        {
            let mut stmt = tx.prepare_cached(
                "SELECT c.id, c.caller, c.name, c.file, f.path, c.form, c.path, s.qualified FROM code_files f \
                 JOIN code_calls c ON c.file = f.id LEFT JOIN code_symbols s ON s.id = c.caller \
                 WHERE f.project = ?1 AND c.linked = 0 LIMIT ?2",
            )?;
            let mut rows = stmt.query(params![project, LINK_BATCH as i64])?;
            while let Some(r) = rows.next()? {
                let id: i64 = r.get(0)?;
                let site = read_site(r)?;
                todo.push((id, r.get::<_, Option<i64>>(1)?, r.get::<_, String>(2)?, site));
            }
        }
        // Another process may have changed the definitions since the last batch.
        let version: i64 = tx.query_row("PRAGMA data_version", [], |r| r.get(0))?;
        if named.version != version || named.held > MAX_HELD {
            (named.version, named.held, named.targets) = (version, 0, HashMap::new());
        }
        for (id, caller, name, site) in &todo {
            let (mut found, mut confidence) = (vec![], 0.0);
            if let Some(site) = site {
                let known = named.targets.entry(site.lang).or_default();
                for name in [Some(name), site.object()].into_iter().flatten() {
                    if !known.contains_key(name) {
                        let found = targets(&tx, project, site.lang, name)?;
                        named.held += found.len();
                        known.insert(name.clone(), found);
                    }
                }
                (found, confidence) = resolve_in(known, &named.crates, site, name);
            }
            tx.prepare_cached("DELETE FROM code_edges WHERE call = ?1")?.execute([id])?;
            for callee in found {
                tx.prepare_cached("INSERT INTO code_edges VALUES (?1, ?2, ?3, ?4)")?
                    .execute(params![id, caller, callee, confidence])?;
            }
            tx.prepare_cached("UPDATE code_calls SET linked = 1 WHERE id = ?1")?.execute([id])?;
        }
        tx.commit()?;
        Ok(todo.len() == LINK_BATCH)
    }

    fn count(&self, project: &str, report: IndexReport) -> Result<IndexReport> {
        let count = |sql: &str| -> Result<usize> {
            Ok(self.conn.query_row(&sql.replace("$FILES", PROJECT_FILES), [project], |r| r.get(0))?)
        };
        // Links always point at a symbol of the same project.
        let edges = "FROM code_edges WHERE callee IN (SELECT id FROM code_symbols WHERE file IN $FILES)";
        Ok(IndexReport {
            files: count("SELECT COUNT(*) FROM code_files WHERE project = ?1")?,
            partial: count("SELECT COUNT(*) FROM code_files WHERE project = ?1 AND partial")?,
            symbols: count("SELECT COUNT(*) FROM code_symbols WHERE file IN $FILES")?,
            calls: count("SELECT COUNT(*) FROM code_calls WHERE file IN $FILES")?,
            linked: count(&format!("SELECT COUNT(DISTINCT call) {edges}"))?,
            ambiguous: count(&format!("SELECT COUNT(DISTINCT call) {edges} AND confidence <= {AMBIGUOUS}"))?,
            ..report
        })
    }
}

/// Definitions by name, kept from one batch of calls to the next.
#[derive(Default)]
struct Named {
    version: i64,
    /// Definitions in `targets`.
    held: usize,
    targets: HashMap<Lang, HashMap<String, Targets>>,
    crates: BTreeMap<String, String>,
}

/// `known` has to hold the name and the object of the call.
fn resolve_in(known: &mut HashMap<String, Targets>, crates: &BTreeMap<String, String>, site: &Site, name: &str) -> (Vec<i64>, f64) {
    let mut resolve = |site: &Site| known.get_mut(name).map_or((vec![], 0.0), |t| t.resolve(site));
    // `my_crate::a::b()` in a test or a binary starts at the source folder of that crate.
    if let (Lang::Rust, Form::Path, Some(src)) = (site.lang, site.form, crates.get(&site.path[0])) {
        let src = src.split('/').filter(|p| !p.is_empty()).map(resolve::same_dash);
        let path = std::iter::once(String::new()).chain(src).chain(site.path[1..].iter().cloned()).collect();
        let found = resolve(&Site { path, scope: vec![], ..*site });
        if !found.0.is_empty() {
            return found;
        }
    }
    let Some(object) = site.object() else { return resolve(site) };
    let before = &site.path[..site.path.len() - 1];
    if let Some((_, from)) = before.split_last().filter(|_| object == "default") {
        // The import chose the name, so ask the module first.
        if let Some(id) = known.get("default").and_then(|t| t.default_of(from)) {
            return (vec![id], UNIQUE);
        }
        let path = [from, &[name.to_owned()]].concat();
        return known.get_mut(name).map_or((vec![], 0.0), |t| t.resolve(&Site { path, scope: vec![], ..*site }));
    }
    let found = resolve(site);
    // `session.commit()` on a value from this project. Its type is not known.
    if found.0.is_empty() && known.get_mut(object).is_some_and(|t| t.has_value(before)) {
        return known[name].methods();
    }
    found
}

/// Mark calls to `name`, and calls on a value called `name`, so that they are linked again.
fn relink(tx: &Transaction, project: &str, name: &str) -> Result<()> {
    for column in ["name", "object"] {
        let sql = format!(
            "UPDATE code_calls SET linked = 0 WHERE {column} = ?2 AND linked = 1 \
             AND EXISTS (SELECT 1 FROM code_files f WHERE f.id = code_calls.file AND f.project = ?1)"
        );
        tx.prepare_cached(&sql)?.execute([project, name])?;
    }
    Ok(())
}

/// Remove a file and everything that came from it.
fn forget(tx: &Transaction, project: &str, path: &str) -> Result<()> {
    let names = tx
        .prepare_cached(
            "SELECT s.name FROM code_symbols s JOIN code_files f ON f.id = s.file WHERE f.project = ?1 AND f.path = ?2 \
             UNION SELECT s.alias FROM code_symbols s JOIN code_files f ON f.id = s.file \
             WHERE f.project = ?1 AND f.path = ?2 AND s.alias IS NOT NULL",
        )?
        .query_map([project, path], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for name in names {
        relink(tx, project, &name)?;
    }
    tx.execute("DELETE FROM code_files WHERE project = ?1 AND path = ?2", [project, path])?;
    Ok(())
}

fn targets(tx: &Transaction, project: &str, lang: Lang, name: &str) -> Result<Targets> {
    let mut stmt = tx.prepare_cached(
        "SELECT s.id, s.file, f.path, s.kind, s.local, s.qualified FROM code_symbols s \
         JOIN code_files f ON f.id = s.file WHERE f.project = ?1 AND (s.name = ?2 OR s.alias = ?2)",
    )?;
    let rows = stmt.query_map([project, name], |r| {
        Ok(Target::new(r.get(0)?, r.get(1)?, &r.get::<_, String>(2)?, r.get(3)?, r.get(4)?, &r.get::<_, String>(5)?))
    })?;
    let all = rows.collect::<rusqlite::Result<Vec<_>>>()?.into_iter().flatten();
    Ok(Targets::new(all.filter(|t| t.lang == lang).collect()))
}

fn read_site(r: &Row) -> rusqlite::Result<Option<Site>> {
    let file_path: String = r.get(4)?;
    let form = match r.get::<_, i64>(5)? {
        f if f == Form::Bare as i64 => Form::Bare,
        f if f == Form::Path as i64 => Form::Path,
        f if f == Form::Own as i64 => Form::Own,
        f if f == Form::Method as i64 => Form::Method,
        f if f == Form::Super as i64 => Form::Super,
        f if f == Form::Builtin as i64 => Form::Builtin,
        _ => Form::Macro,
    };
    let (path, scope) = (r.get::<_, String>(6)?, r.get::<_, Option<String>>(7)?.unwrap_or_default());
    let file = r.get(3)?;
    Ok(Lang::of(&file_path).map(|lang| Site {
        file,
        lang: lang.family(),
        form,
        path: path.split('/').map(resolve::same_dash).collect(),
        scope: resolve::scope_parts(lang.family(), &scope),
    }))
}

/// Split what the user or model typed, such as `crate::store::Store::open()`.
fn query_path(name: &str) -> Vec<String> {
    let name = name.split('(').next().unwrap_or_default();
    let parts: Vec<&str> = name.split([':', '.', '/', '\\', ' ']).filter(|p| !p.is_empty()).collect();
    let noise = |p: &str| matches!(p, "crate" | "self" | "super") || Lang::of(&format!(".{p}")).is_some();
    let last = parts.len().saturating_sub(1);
    let keep = parts.iter().enumerate().filter(|(i, p)| *i == last || !noise(p));
    keep.map(|(_, p)| (*p).to_owned()).collect()
}

/// The name of a crate in code and the folder of its source, from its Cargo.toml.
fn read_crate(folder: &str, manifest: &str) -> Option<(String, String)> {
    let (mut section, mut package, mut lib, mut path) = ("", None, None, "src/lib.rs");
    for line in manifest.lines().map(str::trim) {
        if line.starts_with('[') {
            section = line;
        } else if let Some((key, value)) = line.split_once('=') {
            let Some(value) = value.split(['"', '\'']).nth(1) else { continue };
            match (section, key.trim()) {
                ("[package]", "name") => package = Some(value),
                ("[lib]", "name") => lib = Some(value),
                ("[lib]", "path") => path = value,
                _ => {}
            }
        }
    }
    let src = path.rsplit_once('/').map_or("", |(folder, _)| folder);
    Some((resolve::same_dash(lib.or(package)?), format!("{folder}{src}")))
}

/// One line of a .gitignore that names a folder.
#[derive(Clone)]
struct Ignore {
    /// A name that counts at any depth, or a path from the root if `anchored`.
    folder: String,
    anchored: bool,
    ignored: bool,
}

/// Lines with wildcards are left out, so this can only index too much, not too little.
fn read_ignores(base: &str, text: &str) -> Vec<Ignore> {
    let lines = text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#') && !l.contains(['*', '?', '[', '\\']));
    let read = |line: &str| {
        let name = line.trim_start_matches('!').trim_end_matches('/');
        let anchored = name.contains('/');
        let folder = if anchored { format!("{base}{}", name.trim_start_matches('/')) } else { name.to_owned() };
        Ignore { folder, anchored, ignored: !line.starts_with('!') }
    };
    lines.map(read).collect()
}

#[derive(Default)]
struct Found {
    /// Source files as (path from the root, full path), sorted.
    files: Vec<(String, PathBuf)>,
    /// Rust crates by name, with the folder of their source.
    crates: BTreeMap<String, String>,
}

/// Walk the project. Links are not followed.
fn source_files(root: &Path) -> Result<Found> {
    let mut found = Found::default();
    let mut folders = vec![(String::new(), root.to_path_buf(), Rc::new(vec![]))];
    while let Some((base, folder, mut ignores)) = folders.pop() {
        if !base.is_empty() && folder.join("pyvenv.cfg").is_file() {
            continue; // A Python environment, whatever it is called.
        }
        if let Some(text) = read_source(&folder.join(".gitignore"), MAX_FILE) {
            ignores = Rc::new([ignores.as_slice(), &read_ignores(&base, &text)].concat());
        }
        // The last line that fits decides, as in git.
        let is_ignored = |path: &str, name: &str| {
            let fits = |i: &&Ignore| i.folder == if i.anchored { path } else { name };
            ignores.iter().rev().find(fits).is_some_and(|i| i.ignored)
        };
        // Open it only now, or a project with many folders holds a handle for each of them.
        let entries = match std::fs::read_dir(&folder) {
            Err(e) if base.is_empty() => return Err(e.into()),
            entries => entries.into_iter().flatten(),
        };
        // `target` can also be a normal folder of source code.
        let is_build = |name: &str| {
            BUILD_DIRS.iter().any(|(dir, sign)| *dir == name && (base.is_empty() || folder.join(sign).is_file()))
        };
        for e in entries.flatten() {
            let (Ok(kind), Ok(name)) = (e.file_type(), e.file_name().into_string()) else { continue };
            let path = format!("{base}{name}");
            if kind.is_file() && Lang::of(&path).is_some() {
                found.files.push((path, e.path()));
            } else if kind.is_file() && name == "Cargo.toml" {
                found.crates.extend(read_source(&e.path(), MAX_FILE).and_then(|t| read_crate(&base, &t)));
            } else if kind.is_dir() && !SKIP_DIRS.contains(&name.as_str()) && !is_build(&name) && !is_ignored(&path, &name) {
                folders.push((format!("{path}/"), e.path(), Rc::clone(&ignores)));
            }
        }
    }
    found.files.sort();
    Ok(found)
}

/// Changes whenever the file does. A file that changed in the last two seconds has none,
/// since the time may be too coarse to show another change right after it.
fn stamp(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    let time = meta.modified().ok()?;
    let since = time.duration_since(SystemTime::UNIX_EPOCH).ok()?.as_nanos();
    (time.elapsed().ok()?.as_secs() >= 2).then(|| format!("{} {since}", meta.len()))
}

fn read_source(path: &Path, limit: u64) -> Option<String> {
    if std::fs::metadata(path).ok()?.len() > limit {
        return None;
    }
    String::from_utf8(std::fs::read(path).ok()?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::embed::HashEmbedder;

    struct Project {
        dir: tempfile::TempDir,
        store: Store,
    }

    impl Project {
        fn new(files: &[(&str, &str)]) -> Self {
            let store = Store::in_memory(&HashEmbedder::new(64)).unwrap();
            let p = Self { dir: tempfile::tempdir().unwrap(), store };
            files.iter().for_each(|(path, text)| p.write(path, text));
            p
        }

        fn write(&self, path: &str, text: impl AsRef<[u8]>) {
            let full = self.dir.path().join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, text).unwrap();
        }

        fn index(&mut self) -> IndexReport {
            self.store.index_workspace("p", self.dir.path()).unwrap()
        }

        /// One line per definition: `kind name start-end`.
        fn outline(&self, path: &str) -> Vec<String> {
            let o = self.store.code_outline("p", path).unwrap();
            o.symbols.iter().map(|s| format!("{} {} {}-{}", s.kind, s.name, s.start_line, s.end_line)).collect()
        }

        /// One line per call: `path:line caller confidence targets`.
        fn callers(&self, name: &str) -> Vec<String> {
            let show = |c: CodeCall| {
                let targets: Vec<_> = c.targets.iter().map(|t| format!("{}:{}", t.path, t.name)).collect();
                let caller = c.caller.unwrap_or("-".into());
                format!("{}:{} {caller} {} {}", c.path, c.line, c.confidence, targets.join(" "))
            };
            self.store.code_callers("p", name).unwrap().into_iter().map(show).collect()
        }

        fn callees(&self, name: &str) -> Vec<(String, usize)> {
            let calls = self.store.code_callees("p", name).unwrap();
            calls.into_iter().map(|c| (c.name, c.targets.len())).collect()
        }
    }

    #[test]
    fn rust_scopes_methods_and_calls_inside_macros() {
        let mut p = Project::new(&[
            (
                "src/store.rs",
                "pub const LIMIT: usize = 3;\n\
                 pub struct Store { n: usize }\n\
                 impl Store {\n\
                 \x20   pub fn open(\n        path: &str,\n    ) -> Self { helper(); Self::check(path); Store { n: 1 } }\n\
                 \x20   fn check(p: &str) {}\n\
                 \x20   fn size(&self) -> usize { self.n }\n\
                 \x20   fn twice(&self) -> usize { assert!(self.size() > helper()); self.size() }\n\
                 }\n\
                 fn helper() -> usize {\n    fn inner() {}\n    inner();\n    1\n}\n\
                 pub trait Shape { fn area(&self) -> f32; }\n\
                 mod deep { pub mod er { pub enum Kind { A } } }\n\
                 macro_rules! twice { ($e:expr) => { $e; helper() }; }\n",
            ),
            (
                "src/main.rs",
                "use store::{Store, self as st};\n\
                 #[cfg(all(test))]\n\
                 fn main() {\n    let s = Store::open(\"x\");\n    println!(\"{}\", st::Store::open(\"y\").n);\n    twice!(1);\n}\n",
            ),
        ]);
        let r = p.index();
        assert_eq!((r.files, r.updated, r.partial), (2, 2, 0));
        assert_eq!(
            p.outline("store.rs"),
            [
                "const LIMIT 1-1",
                "struct Store 2-2",
                "associated fn Store::open 4-6",
                "associated fn Store::check 7-7",
                "method Store::size 8-8",
                "method Store::twice 9-9",
                "function helper 11-15",
                "function helper::inner 12-12",
                "trait Shape 16-16",
                "method Shape::area 16-16",
                "module deep 17-17",
                "module deep::er 17-17",
                "enum deep::er::Kind 17-17",
                "macro twice 18-18",
            ]
        );
        let open = &p.store.code_symbols("p", "crate::store::Store::open()").unwrap()[0];
        assert_eq!(open.signature, "pub fn open( path: &str, ) -> Self");
        assert_eq!(p.store.code_symbols("p", "limit").unwrap()[0].signature, "pub const LIMIT: usize = 3");
        assert_eq!(p.callers("open"), ["src/main.rs:4 main 0.8 src/store.rs:Store::open", "src/main.rs:5 main 0.8 src/store.rs:Store::open"]);
        assert_eq!(p.callers("size"), ["src/store.rs:9 Store::twice 0.9 src/store.rs:Store::size"; 2]);
        assert_eq!(p.callers("check"), ["src/store.rs:6 Store::open 0.9 src/store.rs:Store::check"]);
        assert_eq!(p.callers("inner"), ["src/store.rs:13 helper 0.9 src/store.rs:helper::inner"]);
        assert_eq!(p.callers("helper").len(), 3, "a function, a method and a macro");
        assert_eq!(p.callees("main"), [("open", 1), ("println", 0), ("open", 1), ("twice", 1)].map(|(n, c)| (n.into(), c)));
    }

    #[test]
    fn python_classes_imports_and_shadowed_names() {
        let mut p = Project::new(&[
            (
                "pkg/cart.py",
                "TAX = 0.2\n\n\nclass Cart(Base):\n    size = 1\n\n    @property\n    def total(self, rate: float = TAX) -> float:\n        def add(x):\n            return x\n        return add(self.count()) + tax()\n\n    async def count(self):\n        return len(self.rows)\n\n\ndef tax():\n    return 1\n",
            ),
            (
                "pkg/app.py",
                "from os.path import join\nfrom .cart import Cart as Basket, tax\nimport pkg.cart\n\n\ndef run(count, items):\n    b = Basket()\n    b.count()\n    count()\n    join('a', 'b')\n    pkg.cart.tax()\n    [tax(x) for tax in items]\n\n\nrun(tax(), [])\n",
            ),
            ("other/util.py", "def join(a, b):\n    pass\n"),
        ]);
        p.index();
        assert_eq!(
            p.outline("pkg/cart.py"),
            [
                "const TAX 1-1",
                "class Cart 4-14",
                "method Cart.total 8-11",
                "function Cart.total.add 9-10",
                "method Cart.count 13-14",
                "function tax 17-18",
            ]
        );
        let total = &p.store.code_symbols("p", "Cart.total").unwrap()[0];
        assert_eq!(total.signature, "def total(self, rate: float = TAX) -> float");
        assert_eq!(p.callers("Cart"), ["pkg/app.py:7 run 0.8 pkg/cart.py:Cart"]);
        assert_eq!(p.callers("add"), ["pkg/cart.py:11 Cart.total 0.9 pkg/cart.py:Cart.total.add"]);
        // The receiver of `b.count()` is not known. The parameter `count` is not the method.
        assert_eq!(
            p.callers("Cart.count"),
            ["pkg/cart.py:11 Cart.total 0.9 pkg/cart.py:Cart.count", "pkg/app.py:8 run 0.5 pkg/cart.py:Cart.count"]
        );
        assert_eq!(
            p.callers("tax"),
            [
                "pkg/cart.py:11 Cart.total 0.9 pkg/cart.py:tax",
                "pkg/app.py:11 run 0.8 pkg/cart.py:tax",
                "pkg/app.py:15 - 0.8 pkg/cart.py:tax",
            ]
        );
        assert!(p.callers("join").is_empty(), "join comes from os.path");
        assert_eq!(p.store.code_unlinked("p", "join").unwrap(), 1);
    }

    #[test]
    fn javascript_functions_objects_and_modules() {
        let mut p = Project::new(&[
            (
                "lib/api.js",
                "const { load } = require('./load');\nexport const get = async (url) => {\n  return load(url);\n};\nexport const client = {\n  send(x) { return get(x); },\n  stop: function () { this.send(1); },\n};\nfunction Old() {}\nOld.prototype.run = function () {};\nexport default class Page extends Base {\n  #tick = () => 1;\n  static make() { return new Page(); }\n  render() { const draw = () => {}; draw(); super.render(); return <Page a={get(1)}/>; }\n}\n",
            ),
            ("lib/load.js", "exports.load = function (u) { function load() {} return fetch(u); };\n"),
            ("other/load.js", "export function load() {}\n"),
            ("main.mjs", "import Page, { client as c, get } from './lib/api.js';\nimport * as api from './lib/api.js';\nc.send();\napi.get();\nPage.make();\nJSON.stop();\n"),
        ]);
        assert_eq!(p.index().partial, 0);
        assert_eq!(
            p.outline("lib/api.js"),
            [
                "function get 2-4",
                "const client 5-8",
                "method client.send 6-6",
                "method client.stop 7-7",
                "function Old 9-9",
                "method Old.run 10-10",
                "class Page 11-15",
                "method Page.#tick 12-12",
                "method Page.make 13-13",
                "method Page.render 14-14",
                "function Page.render.draw 14-14",
            ]
        );
        assert_eq!(p.callers("lib/load.js/load"), ["lib/api.js:3 get 0.8 lib/load.js:load"]);
        assert_eq!(p.callers("send"), ["lib/api.js:7 client.stop 0.9 lib/api.js:client.send", "main.mjs:3 - 0.8 lib/api.js:client.send"]);
        assert_eq!(p.callers("get").len(), 3);
        assert_eq!(p.callers("Page").len(), 2, "new Page() and <Page/>");
        assert_eq!(p.callers("make"), ["main.mjs:5 - 0.8 lib/api.js:Page.make"]);
        assert_eq!(p.callers("draw").len(), 1);
        assert!(p.callers("stop").is_empty());
    }

    #[test]
    fn typescript_types_overloads_and_tsx() {
        let mut p = Project::new(&[
            (
                "src/shape.ts",
                "export interface Shape { area(): number; name: string }\nexport type Id = string | number;\nexport enum Color { Red }\nexport function make(a: string): Shape;\nexport function make(a: number): Shape;\nexport function make(a: any): Shape { return build<Shape>(a); }\nabstract class Box<T> implements Shape {\n  private scale = (n: number) => n;\n  abstract area(): number;\n  grow(by: number): void { this.scale(by); this.area(); }\n}\nnamespace geo { export const unit = 1; export function build<T>(a: T) {} }\n",
            ),
            ("src/view.tsx", "import { make } from '@/shape';\nexport const View = ({ id }: { id: number }) => <div onClick={() => make(id)}><Icon/></div>;\nfunction Icon() { return null; }\n"),
        ]);
        assert_eq!(p.index().partial, 0);
        assert_eq!(
            p.outline("shape.ts"),
            [
                "interface Shape 1-1",
                "method Shape.area 1-1",
                "type Id 2-2",
                "enum Color 3-3",
                "function make 6-6",
                "class Box 7-11",
                "method Box.scale 8-8",
                "method Box.area 9-9",
                "method Box.grow 10-10",
                "module geo 12-12",
                "const geo.unit 12-12",
                "function geo.build 12-12",
            ]
        );
        assert_eq!(p.callers("make"), ["src/view.tsx:2 View 0.8 src/shape.ts:make"]);
        assert_eq!(p.callers("Icon"), ["src/view.tsx:2 View 0.9 src/view.tsx:Icon"]);
        assert_eq!(p.callers("Box.area"), ["src/shape.ts:10 Box.grow 0.9 src/shape.ts:Box.area"]);
        assert_eq!(p.callers("build"), ["src/shape.ts:6 make 0.5 src/shape.ts:geo.build"], "not in scope there");
    }

    #[test]
    fn unclear_calls_keep_every_target_and_outside_names_get_none() {
        let mut p = Project::new(&[
            ("a.rs", "pub struct A;\nimpl A { pub fn new() -> A { A }\n pub fn run(&self) {} }\n"),
            ("b.rs", "pub struct B;\nimpl B { pub fn new() -> B { B }\n pub fn run(&self) {} }\npub fn read() {}\n"),
            (
                "c.rs",
                "use std::fs::read;\nfn go(x: &A, f: fn()) {\n    x.run();\n    let v = Vec::new();\n    B::new();\n    read(\"p\");\n    std::fs::read(\"p\");\n    let run = || 1;\n    run();\n    f();\n    v.len();\n}\nfn f() {}\n",
            ),
            ("d.py", "def read():\n    pass\n"),
        ]);
        let r = p.index();
        assert_eq!(p.callers("A::run"), ["c.rs:3 go 0.2 a.rs:A::run b.rs:B::run"]);
        assert_eq!(p.callers("new"), ["c.rs:5 go 0.8 b.rs:B::new"], "Vec::new is not ours");
        assert!(p.callers("read").is_empty(), "both are std::fs::read");
        assert!(p.callers("f").is_empty(), "f is a parameter");
        assert_eq!((r.calls, r.linked, r.ambiguous), (6, 2, 1));
        assert_eq!(p.store.code_similar("p", "ru", 9).unwrap(), ["A::run", "B::run"]);
    }

    #[test]
    fn an_exact_path_beats_a_longer_one() {
        let mut p = Project::new(&[
            ("cart.py", "class Cart:\n    def total(self):\n        pass\n\ndef total(items):\n    pass\n"),
            ("app.py", "from cart import total\n\ndef run():\n    total([])\n"),
            ("src/store/mod.rs", "pub struct Store;\nimpl Store { pub fn open() {} }\npub fn open() {}\n"),
            ("src/main.rs", "mod store;\nfn main() { store::open(); }\n"),
        ]);
        p.index();
        assert_eq!(p.callers("total"), ["app.py:4 run 0.8 cart.py:total"]);
        assert_eq!(p.callers("open"), ["src/main.rs:2 main 0.8 src/store/mod.rs:open"]);
    }

    #[test]
    fn crate_and_super_do_not_mean_the_file_of_the_call() {
        let mut p = Project::new(&[
            ("src/main.rs", "mod net;\npub fn log(s: &str) {}\npub fn scrub(s: &str) {}\n"),
            (
                "src/net.rs",
                "use crate::scrub;\nfn log(s: &str) { crate::log(s) }\npub fn send() { super::log(\"x\"); self::log(\"x\"); }\n\
                 struct Db;\nimpl Db { fn scrub(&self) { scrub(\"x\") } }\n\
                 mod tests {\n    use super::send;\n    fn t() { send(); super::log(\"x\"); crate::net::log(\"x\"); }\n}\n",
            ),
            ("tests/it.rs", "fn setup() {}\nfn one() { crate::setup(); }\n"),
            ("tests/other.rs", "fn setup() {}\n"),
            ("lib.rs", "pub fn top() { crate::low(); }\npub fn low() {}\n"),
        ]);
        p.index();
        let (main, net) = ("0.8 src/main.rs:log", "0.9 src/net.rs:log");
        assert_eq!(p.callers("main.rs/log"), [format!("src/net.rs:2 log {main}"), format!("src/net.rs:3 send {main}")]);
        assert_eq!(p.callers("net.rs/log"), [format!("src/net.rs:3 send {net}"), format!("src/net.rs:8 tests::t {net}"), format!("src/net.rs:8 tests::t {net}")]);
        assert_eq!(p.callers("scrub"), ["src/net.rs:5 Db::scrub 0.8 src/main.rs:scrub"]);
        assert_eq!(p.callers("send"), ["src/net.rs:8 tests::t 0.9 src/net.rs:send"]);
        assert_eq!(p.callers("setup"), ["tests/it.rs:2 one 0.9 tests/it.rs:setup"]);
        assert_eq!(p.callers("low"), ["lib.rs:1 top 0.9 lib.rs:low"]);
    }

    #[test]
    fn calls_into_a_crate_are_found_by_its_name() {
        let mut p = Project::new(&[
            ("Cargo.toml", "[package]\nname = \"my-tool\" # not the folder\n"),
            ("src/lib.rs", "pub mod store;\npub fn launch() {}\n"),
            ("src/store.rs", "pub struct Store;\nimpl Store { pub fn open() {} }\npub fn wipe() {}\n"),
            ("src/main.rs", "use my_tool::store::{Store, wipe};\nfn main() {\n    my_tool::launch();\n    Store::open();\n    wipe();\n    other::launch();\n}\n"),
            ("tests/it.rs", "use my_tool::launch;\nfn t() { launch(); }\n"),
        ]);
        p.index();
        assert_eq!(p.callers("launch"), ["src/main.rs:3 main 0.8 src/lib.rs:launch", "tests/it.rs:2 t 0.8 src/lib.rs:launch"]);
        assert_eq!(p.callers("Store::open"), ["src/main.rs:4 main 0.8 src/store.rs:Store::open"]);
        assert_eq!(p.callers("wipe"), ["src/main.rs:5 main 0.8 src/store.rs:wipe"]);
        // Only the manifest changes here, so the calls have to be linked again.
        p.write("Cargo.toml", "[package]\nname = \"tool\"\n[lib]\nname = \"other\"\n");
        assert_eq!(p.index().updated, 0);
        assert_eq!(p.callers("launch"), ["src/main.rs:6 main 0.8 src/lib.rs:launch"]);
    }

    #[test]
    fn imports_count_only_in_their_own_scope() {
        let mut p = Project::new(&[
            (
                "cli.py",
                "def json_cmd(x):\n    from as_json import render\n    render(x)\n\ndef text_cmd(x):\n    from as_text import render\n    render(x)\n\n\
                 try:\n    from fast import load\nexcept ImportError:\n    from slow import load\nload()\n",
            ),
            ("as_json.py", "def render(x):\n    pass\n"),
            ("as_text.py", "def render(x):\n    pass\n"),
            ("fast.py", "def load():\n    pass\n"),
            ("slow.py", "def load():\n    pass\n"),
            ("src/fake.rs", "pub fn read() {}\n"),
            ("src/work.rs", "fn read() {}\npub fn run() { read(); }\nmod tests {\n    use crate::fake::read;\n    fn t() { read(); }\n}\n"),
        ]);
        p.index();
        assert_eq!(p.callers("as_json.render"), ["cli.py:3 json_cmd 0.8 as_json.py:render"]);
        assert_eq!(p.callers("as_text.render"), ["cli.py:7 text_cmd 0.8 as_text.py:render"]);
        assert_eq!(p.callers("fast.load"), ["cli.py:13 - 0.8 fast.py:load"]);
        assert_eq!(p.callers("slow.load"), ["cli.py:13 - 0.8 slow.py:load"]);
        assert_eq!(p.callers("work::read"), ["src/work.rs:2 run 0.9 src/work.rs:read"]);
        assert_eq!(p.callers("fake::read"), ["src/work.rs:5 tests::t 0.8 src/fake.rs:read"]);
    }

    #[test]
    fn methods_of_a_shared_object_are_linked_by_name() {
        let mut p = Project::new(&[
            ("server.py", "class Session:\n    def commit(self):\n        pass\n\n    def dumps(self):\n        pass\n\nsession = Session()\n"),
            ("main.py", "import json\nfrom server import session\n\nlocal = session\nlocal.commit()\n\ndef go():\n    session.commit()\n    json.dumps({})\n"),
            ("log.ts", "class Logger { info(s: string) {} }\nexport const logger = new Logger();\n"),
            ("use.ts", "import { logger } from './log';\nlogger.info('x');\nMath.info();\n"),
        ]);
        p.index();
        let commit = |line: &str| format!("main.py:{line} 0.5 server.py:Session.commit");
        assert_eq!(p.callers("commit"), [commit("5 -"), commit("8 go")]);
        assert!(p.callers("dumps").is_empty(), "json is not from this project");
        assert_eq!(p.callers("info"), ["use.ts:2 - 0.5 log.ts:Logger.info"]);
        // The object can come and go without a change to the method or the call.
        let text = "class Logger { info(s: string) {} }\n";
        p.write("log.ts", "export const other = 1;\n");
        p.write("types.ts", text);
        p.index();
        assert!(p.callers("info").is_empty());
        p.write("log.ts", "export const logger = make();\n");
        p.index();
        assert_eq!(p.callers("info"), ["use.ts:2 - 0.5 types.ts:Logger.info"]);
    }

    #[test]
    fn default_exports_are_found_under_any_name() {
        let mut p = Project::new(&[
            ("server.js", "export default function createServer() {}\nexport function other() {}\n"),
            ("thing.js", "module.exports = function buildThing() {};\n"),
            ("lib/index.js", "class Lib { static make() {} }\nmodule.exports = Lib;\n"),
            ("late.ts", "const start = () => 1;\nexport { start as default };\n"),
            (
                "main.js",
                "import serve, { other } from './server.js';\nimport begin from './late';\nserve();\nother();\nbegin();\n\
                 const thing = require('./thing');\nconst Kit = require('./lib');\nthing();\nnew Kit();\nKit.make();\n",
            ),
        ]);
        p.index();
        assert_eq!(p.outline("thing.js"), ["function buildThing 1-1"]);
        assert_eq!(p.callers("createServer"), ["main.js:3 - 0.8 server.js:createServer"]);
        assert_eq!(p.callers("other"), ["main.js:4 - 0.8 server.js:other"]);
        assert_eq!(p.callers("start"), ["main.js:5 - 0.8 late.ts:start"]);
        assert_eq!(p.callers("buildThing"), ["main.js:8 - 0.8 thing.js:buildThing"]);
        assert_eq!(p.callers("Lib"), ["main.js:9 - 0.8 lib/index.js:Lib"]);
        assert_eq!(p.callers("make"), ["main.js:10 - 0.8 lib/index.js:Lib.make"]);
        p.write("server.js", "function a() {}\nexport default function b() {}\n");
        p.index();
        assert_eq!(p.callers("b"), ["main.js:3 - 0.8 server.js:b"], "main.js was not read again");
    }

    #[test]
    fn decorators_are_calls() {
        let mut p = Project::new(&[
            ("a.py", "def cached(f):\n    return f\n\n@cached\ndef one():\n    pass\n\n@cached(size=1)\ndef two():\n    pass\n"),
            ("b.py", "import a\n\n@a.cached\ndef three():\n    pass\n"),
            ("c.ts", "function Input(t: any) {}\nclass Page {\n  @Input name = 1;\n  @Input() size = 2;\n}\n"),
        ]);
        p.index();
        let cached = |at: &str| format!("{at} a.py:cached");
        assert_eq!(p.callers("cached"), ["a.py:4 - 0.9", "a.py:8 - 0.9", "b.py:3 - 0.8"].map(cached));
        assert_eq!(p.callers("Input"), ["c.ts:3 Page 0.9 c.ts:Input", "c.ts:4 Page 0.9 c.ts:Input"]);
    }

    #[test]
    fn a_name_is_not_local_before_it_is_bound() {
        let mut p = Project::new(&[
            (
                "a.rs",
                "fn port() -> Option<u8> { None }\nfn a() { if let Some(port) = port() { port(); } }\nfn b() { while let Some(port) = port() {} }\n\
                 fn items() -> Vec<u8> { vec![] }\nfn c() { for items in items() { items(); } }\n",
            ),
            ("b.ts", "function url() {}\nfunction go(load: (url: string) => void, make: new (url: string) => any) { load(url()); }\n"),
        ]);
        p.index();
        assert_eq!(p.callers("port"), ["a.rs:2 a 0.9 a.rs:port", "a.rs:3 b 0.9 a.rs:port"]);
        assert_eq!(p.callers("items"), ["a.rs:5 c 0.9 a.rs:items"]);
        assert_eq!(p.callers("url"), ["b.ts:2 go 0.9 b.ts:url"]);
    }

    #[test]
    fn super_and_builtins_do_not_lead_back_to_the_project() {
        let mut p = Project::new(&[
            ("a.py", "class A(Base):\n    def save(self):\n        super().save()\n        super().load()\n\ndef open(p):\n    pass\n\nopen(1)\n"),
            ("b.py", "class Base:\n    def load(self):\n        pass\n\ndef f():\n    open('x')\n"),
            ("c.py", "from a import *\nopen('x')\n"),
            ("d.js", "class P extends Q { draw() { super.draw(); } }\n"),
        ]);
        p.index();
        assert!(p.callers("save").is_empty() && p.callers("draw").is_empty());
        assert_eq!(p.callers("load"), ["a.py:4 A.save 0.5 b.py:Base.load"]);
        assert_eq!(p.callers("open"), ["a.py:9 - 0.9 a.py:open", "c.py:2 - 0.5 a.py:open"]);
        assert_eq!(p.store.code_unlinked("p", "open").unwrap(), 1);
    }

    #[test]
    fn dotted_namespaces_and_nested_objects_keep_their_path() {
        let mut p = Project::new(&[(
            "a.ts",
            "namespace A.B { export function inner() {} }\nconst routes = { users: { list() { this.one(); }, one() {} }, posts: { list() {} } };\n\
             A.B.inner();\nroutes.users.list();\n",
        )]);
        p.index();
        assert_eq!(p.callers("A.B.inner"), ["a.ts:3 - 0.9 a.ts:A.B.inner"]);
        assert_eq!(p.callers("users.list"), ["a.ts:4 - 0.9 a.ts:routes.users.list"]);
        assert_eq!(p.callers("one"), ["a.ts:2 routes.users.list 0.9 a.ts:routes.users.one"]);
        assert!(p.callers("posts.list").is_empty());
    }

    #[test]
    fn updates_follow_content_and_relink_unchanged_callers() {
        let mut p = Project::new(&[
            ("a.py", "from b import go\n\ndef main():\n    go()\n"),
            ("b.py", "def go():\n    pass\n"),
        ]);
        assert_eq!(p.index().updated, 2);
        assert_eq!(p.callers("go"), ["a.py:4 main 0.8 b.py:go"]);
        p.write("b.py", "def go():\n    pass\n");
        assert_eq!(p.index().updated, 0, "same content");

        p.write("b.py", "X = 1\n\ndef gone():\n    pass\n");
        let r = p.index();
        assert_eq!((r.updated, r.linked), (1, 0));
        assert!(p.store.code_symbols("p", "go").unwrap().is_empty());
        p.write("b.py", "X = 1\n\n\ndef go():\n    pass\n");
        p.index();
        assert_eq!(p.callers("go"), ["a.py:4 main 0.8 b.py:go"], "a.py was not read again");

        std::fs::remove_file(p.dir.path().join("b.py")).unwrap();
        let r = p.index();
        assert_eq!((r.files, r.removed, r.symbols, r.linked), (1, 1, 1, 0));
        assert!(p.store.code_outline("p", "b.py").is_err());
        p.write("sub/b.py", "def go():\n    pass\n");
        assert_eq!(p.index().linked, 1, "a new file can answer an old call");
    }

    #[test]
    fn broken_and_unwanted_files_do_not_stop_the_run() {
        let mut p = Project::new(&[
            ("good.rs", "fn good() {}\n"),
            ("bad.rs", "fn before() {}\nfn broken( {{{ let = ;\nstruct Late;\n"),
            ("node_modules/x.js", "function hidden() {}"),
            ("sub/target/y.rs", "fn hidden() {}"),
            ("sub/Cargo.toml", "[workspace]\n"),
            ("dist/z.js", "function hidden() {}"),
            ("src/target/spec.rs", "fn spec() {}"),
            ("notes.txt", "fn hidden() {}"),
        ]);
        p.write("latin.py", b"def caf\xe9(): pass");
        p.write("big.js", format!("function big() {{}}\n//{}", "x".repeat(1 << 20)));
        p.write("big.ts", format!("function big() {{}}\n//{}", "x".repeat(256 << 10)));
        p.write("large.js", format!("function large() {{}}\n//{}", "x".repeat(256 << 10)));
        p.write("deep.js", "(".repeat(100_000) + "f(");
        p.write("deep.rs", "mod a { fn f() { f(|| ".repeat(5_000));
        p.write("empty.ts", "");
        let r = p.index();
        assert_eq!((r.files, r.partial), (7, 3));
        assert_eq!(r.skipped, ["big.js", "big.ts", "latin.py"]);
        assert!(p.store.code_symbols("p", "hidden").unwrap().is_empty());
        assert_eq!(p.store.code_symbols("p", "spec").unwrap().len(), 1);
        assert_eq!(p.store.code_symbols("p", "good").unwrap().len(), 1);
        let bad = p.store.code_outline("p", "bad.rs").unwrap();
        assert!(bad.partial && bad.symbols[0].name == "before", "{bad:?}");
        p.write("good.rs", b"\xff\xfe");
        assert!(p.index().files == 6 && p.store.code_symbols("p", "good").unwrap().is_empty());
        assert!(p.store.index_workspace("p", &p.dir.path().join("missing")).is_err());
        assert_eq!(p.index().files, 6, "a missing folder must not empty the index");
    }

    #[test]
    fn an_edit_links_only_the_calls_it_can_change() {
        let users: Vec<_> = (0..9).map(|i| (format!("u{i}.py"), "from lib import run\nrun()\n".to_owned())).collect();
        let mut files: Vec<(&str, &str)> = users.iter().map(|(p, t)| (p.as_str(), t.as_str())).collect();
        files.push(("lib.py", "def run():\n    pass\n"));
        let mut p = Project::new(&files);
        p.index();
        let written = |p: &mut Project, text: &str| {
            p.write("lib.py", text);
            let before = p.store.conn.total_changes();
            p.index();
            assert_eq!(p.callers("run").len(), 9);
            p.store.conn.total_changes() - before
        };
        assert!(written(&mut p, "# moved\n\ndef run():\n    pass\n") < 9, "the calls stay linked");
        assert_eq!(p.callers("run")[0], "u0.py:2 - 0.8 lib.py:run");
        assert_eq!(p.store.code_symbols("p", "run").unwrap()[0].start_line, 3);
        assert!(written(&mut p, "def other():\n    pass\n\ndef run():\n    pass\n") < 9);
        assert!(written(&mut p, "class run:\n    pass\n") > 18, "a changed definition");
        p.write("lib.py", "class A:\n    def run():\n        pass\n");
        p.index();
        assert_eq!(p.callers("run")[0], "u0.py:2 - 0.8 lib.py:A.run");
    }

    #[test]
    fn many_definitions_of_one_name_are_not_all_compared() {
        // Comparing each call with each definition would take 400 million steps.
        let mut p = Project::new(&[("a.rs", &"fn a() { a(); A::a(); x.a(); }\n".repeat(20_000))]);
        let start = std::time::Instant::now();
        assert_eq!(p.index().linked, 0);
        assert!(start.elapsed().as_secs() < 30, "{:?}", start.elapsed());
    }

    #[test]
    fn ignored_folders_and_python_environments_are_left_out() {
        let py = "def connect():\n    pass\n";
        let mut p = Project::new(&[
            (".gitignore", "# output\nbuild/\n/out\nlogs/*\ngen\n!gen/\nsrc/made/\n"),
            ("src/.gitignore", "local\n!build\n"),
            ("env3/pyvenv.cfg", "home = x\n"),
        ]);
        for hidden in ["build", "app/build", "out", "src/made", "src/local/deep", "env3/Lib/site-packages"] {
            p.write(&format!("{hidden}/a.py"), py);
        }
        let seen = ["app/out/a.py", "app/src/made/a.py", "gen/a.py", "local/a.py", "logs/a.py", "src/build/a.py"];
        seen.iter().for_each(|path| p.write(path, py));
        p.index();
        let found = p.store.code_symbols("p", "connect").unwrap();
        assert_eq!(found.iter().map(|s| s.path.as_str()).collect::<Vec<_>>(), seen);
        // It follows the file, so nothing has to be cleared by hand.
        p.write(".gitignore", "app\n");
        assert_eq!(p.index().removed, 2);
    }

    #[test]
    fn unchanged_files_are_not_read_again() {
        let mut p = Project::new(&[("a.py", "def one():\n    pass\n")]);
        let set = |p: &Project, seconds: u64| {
            let f = std::fs::File::options().write(true).open(p.dir.path().join("a.py")).unwrap();
            f.set_modified(SystemTime::now() - std::time::Duration::from_secs(seconds)).unwrap();
            f.metadata().unwrap().modified().unwrap()
        };
        // A file that is still new could change again without a new time, so read it.
        p.index();
        p.write("a.py", "def two():\n    pass\n");
        assert_eq!(p.index().updated, 1);
        // Later the time is trusted. Only a change that hides itself is missed.
        let time = set(&p, 100);
        assert_eq!(p.index().updated, 0);
        p.write("a.py", "def six():\n    pass\n");
        let f = std::fs::File::options().write(true).open(p.dir.path().join("a.py")).unwrap();
        f.set_modified(time).unwrap();
        drop(f);
        assert_eq!(p.index().updated, 0, "same size and time");
        set(&p, 50);
        assert_eq!(p.index().updated, 1);
        assert_eq!(p.store.code_symbols("p", "six").unwrap().len(), 1);
    }

    #[test]
    fn queries_work_while_another_process_updates_the_index() {
        let dir = tempfile::tempdir().unwrap();
        let open = || Store::open(&dir.path().join("m.db"), &HashEmbedder::new(64)).unwrap();
        let root = dir.path().join("src");
        std::fs::create_dir(&root).unwrap();
        let write = |i: usize| {
            let calls = (0..1500).map(|n| format!("def f{n}_{i}():\n    go()\n")).collect::<String>();
            std::fs::write(root.join("a.py"), format!("def go():\n    pass\n{calls}")).unwrap();
            // Without a second file that changes, the new calls would get the ids of the old ones.
            std::fs::write(root.join("b.py"), format!("def f{i}():\n    x()\n")).unwrap();
        };
        write(0);
        let (mut one, two) = (open(), open());
        one.index_workspace("p", &root).unwrap();
        let done = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|s| {
            s.spawn(|| {
                for i in 1..15 {
                    write(i);
                    one.index_workspace("p", &root).unwrap();
                }
                done.store(true, std::sync::atomic::Ordering::Relaxed);
            });
            while !done.load(std::sync::atomic::Ordering::Relaxed) {
                let calls = two.code_callers("p", "go").unwrap();
                assert!(calls.is_empty() || calls.len() == 1500, "{}", calls.len());
            }
        });
    }

    #[test]
    fn more_calls_than_one_batch_are_all_linked() {
        let many = format!("fn f() {{\n{}}}\nfn g() {{}}\n", "g();\n".repeat(LINK_BATCH + 9));
        let mut p = Project::new(&[("a.rs", &many)]);
        assert_eq!(p.index().linked, LINK_BATCH + 9);
        p.write("a.rs", many.replace("fn g", "fn h"));
        assert_eq!(p.index().linked, 0);
    }

    #[test]
    fn secrets_are_removed_before_text_is_cut_or_split() {
        let key = format!("ghp_{}", "aB3dE6gH9jK2mN5pQ8sT1vW4aB3dE6gH9jK2");
        let mut p = Project::new(&[
            // The signature is cut 11 characters into the key.
            ("a.py", &format!("def f({}, x=\"{key}\"):\n    pass\n", "a".repeat(136))),
            ("b.js", &format!("import run from 'https://u:hunter2hunter2@example.com/run.js';\nrun();\nconst t = {{ '{key}': () => 1, '{key}': {{ go() {{}} }} }};\nt.{key}();\n")),
        ]);
        p.index();
        let all = "SELECT group_concat(name || qualified || signature) || (SELECT group_concat(path || name) FROM code_calls) FROM code_symbols";
        let stored: String = p.store.conn.query_row(all, [], |r| r.get(0)).unwrap();
        assert!(!stored.contains("ghp_") && !stored.contains("hunter2"), "{stored}");
        assert!(stored.contains("t.[REDACTED].go") && stored.contains("example.com/run"), "{stored}");
    }

    #[test]
    fn projects_are_separate_and_an_old_index_is_rebuilt() {
        let mut p = Project::new(&[("a.rs", "const KEY: &str = \"sk-aaaaaaaaaaaaaaaaaaaaaaaa\";\nfn one() { one() }\n")]);
        p.index();
        let key = &p.store.code_symbols("p", "KEY").unwrap()[0];
        assert_eq!(key.signature, "const KEY: &str = \"[REDACTED]\"");
        p.write("b.rs", "pub const DB_PASSWORD: &str = \"correcthorse\";\n");
        p.index();
        assert_eq!(p.store.code_symbols("p", "DB_PASSWORD").unwrap()[0].signature, "pub const DB_PASSWORD: &str = \"[REDACTED]\"");
        std::fs::remove_file(p.dir.path().join("b.rs")).unwrap();
        p.index();
        assert!(p.store.code_symbols("q", "one").unwrap().is_empty());
        let empty = tempfile::tempdir().unwrap();
        assert_eq!(p.store.index_workspace("q", empty.path()).unwrap(), IndexReport::default());
        assert_eq!(p.callers("one").len(), 1);
        p.store.conn.execute("UPDATE meta SET value = '0' WHERE key = 'code_index'", []).unwrap();
        assert!(p.store.code_symbols("p", "one").unwrap().is_empty());
        assert_eq!(p.index().updated, 1);
    }
}
