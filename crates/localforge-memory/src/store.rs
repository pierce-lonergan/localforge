//! Tier 2 atoms and the Tier 3 ledger, together in one SQLite file.

use crate::embed::{EmbedKind, Embedder};
use crate::geometry::Probes;
use crate::recall::scope_filter;
use crate::scrub::scrub;
use crate::{MemoryError, Result, estimate_tokens};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params, params_from_iter};
use serde::{Deserialize, Serialize};
use std::path::{Component, Path};
use std::time::{SystemTime, UNIX_EPOCH};

const PROBE_COUNT: usize = 256;
const PROBE_SEED: u64 = 0x10CA_1F02;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);

CREATE TABLE IF NOT EXISTS turns (
  session_id TEXT NOT NULL,
  turn_id    INTEGER NOT NULL,
  role       TEXT NOT NULL,
  tool       TEXT,
  target     TEXT,
  content    TEXT NOT NULL,
  is_error   INTEGER NOT NULL DEFAULT 0,
  created_at INTEGER NOT NULL,
  PRIMARY KEY (session_id, turn_id)
);
CREATE TRIGGER IF NOT EXISTS turns_no_update BEFORE UPDATE ON turns
  BEGIN SELECT RAISE(ABORT, 'the ledger is append-only'); END;
CREATE TRIGGER IF NOT EXISTS turns_no_replace BEFORE INSERT ON turns
  WHEN EXISTS (SELECT 1 FROM turns WHERE session_id = NEW.session_id AND turn_id = NEW.turn_id)
  BEGIN SELECT RAISE(ABORT, 'the ledger is append-only'); END;
CREATE TRIGGER IF NOT EXISTS turns_no_delete BEFORE DELETE ON turns
  BEGIN SELECT RAISE(ABORT, 'the ledger is append-only'); END;

CREATE TABLE IF NOT EXISTS atoms (
  id             TEXT PRIMARY KEY,
  content_key    TEXT NOT NULL,
  scope_type     TEXT NOT NULL,
  scope_id       TEXT NOT NULL,
  kind           TEXT NOT NULL,
  content        TEXT NOT NULL,
  tokens         INTEGER NOT NULL,
  trust          TEXT NOT NULL,
  anchors        TEXT NOT NULL,
  source_session TEXT,
  source_turns   TEXT NOT NULL,
  proof_count    INTEGER NOT NULL DEFAULT 1,
  valid_from     INTEGER NOT NULL,
  valid_to       INTEGER,
  superseded_by  TEXT REFERENCES atoms(id),
  status         TEXT NOT NULL DEFAULT 'active'
                 CHECK (status IN ('active', 'superseded', 'retired')),
  embedding      BLOB NOT NULL,
  projection     BLOB NOT NULL,
  CHECK (NOT (trust = 'untrusted_ext' AND kind = 'rule'))
);
CREATE UNIQUE INDEX IF NOT EXISTS atoms_one_active ON atoms(content_key) WHERE status = 'active';
CREATE INDEX IF NOT EXISTS atoms_scope ON atoms(scope_type, scope_id, status);
CREATE TRIGGER IF NOT EXISTS atoms_no_delete BEFORE DELETE ON atoms
  BEGIN SELECT RAISE(ABORT, 'atoms are retired, never deleted'); END;

CREATE VIRTUAL TABLE IF NOT EXISTS atoms_fts
  USING fts5(atom_id UNINDEXED, content, tokenize = 'porter unicode61');

CREATE TABLE IF NOT EXISTS project_groups (group_id TEXT PRIMARY KEY, members TEXT NOT NULL);
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AtomKind {
    Fact,
    /// Commands and steps that worked.
    Process,
    /// An instruction to follow. Never accepted from untrusted sources.
    Rule,
    /// Something that looks right but fails.
    Trap,
}

/// Ordered from least to most trusted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trust {
    UntrustedExt,
    AgentInferred,
    VerifiedTest,
    UserAuthored,
}

fn name<T: Serialize>(v: &T) -> Result<String> {
    match serde_json::to_value(v)? {
        serde_json::Value::String(s) => Ok(s),
        other => Err(MemoryError::Invalid(format!("not a plain name: {other}"))),
    }
}

fn parse<T: for<'a> Deserialize<'a>>(s: String) -> Result<T> {
    Ok(serde_json::from_value(serde_json::Value::String(s))?)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    Global,
    /// Shared by a group of projects.
    Group(Vec<String>),
    Project(String),
    /// Private to one subagent until promoted.
    Scratch(String),
}

impl Scope {
    pub(crate) fn key(&self) -> (&'static str, String) {
        match self {
            Scope::Global => ("global", String::new()),
            Scope::Group(m) => ("group", group_id(m)),
            Scope::Project(p) => ("project", p.clone()),
            Scope::Scratch(s) => ("scratch", s.clone()),
        }
    }
}

/// Same id for the same members in any order.
fn group_id(members: &[String]) -> String {
    let mut m = members.to_vec();
    m.sort();
    m.dedup();
    serde_json::to_string(&m).expect("strings serialize")
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Anchor {
    /// Path relative to the workspace, with forward slashes.
    pub path: String,
    pub hash: String,
}

/// Stable folder name for a workspace, from its canonical path.
pub fn workspace_id(root: &Path) -> String {
    blake3::hash(root.to_string_lossy().as_bytes()).to_hex()[..24].to_owned()
}

/// Files larger than this are not worth hashing on every recall.
const MAX_ANCHOR: u64 = 16 << 20;

impl Anchor {
    pub fn capture(workspace: &Path, path: &str) -> Result<Self> {
        let path = path.replace('\\', "/");
        let rel = Path::new(&path);
        if path.is_empty() || !rel.components().all(|c| matches!(c, Component::Normal(_))) {
            return Err(MemoryError::Invalid(format!(
                "anchor must be a path inside the workspace: {path}"
            )));
        }
        // A link inside the workspace can point out of it, or at a device that never ends.
        let real = workspace.join(rel).canonicalize()
            .map_err(|e| MemoryError::Invalid(format!("cannot open {path}: {e}")))?;
        let meta = std::fs::metadata(&real)?;
        if !real.starts_with(workspace.canonicalize()?) || !meta.is_file() || meta.len() > MAX_ANCHOR {
            return Err(MemoryError::Invalid(format!(
                "anchor must be a normal file inside the workspace, up to 16 MiB: {path}"
            )));
        }
        let hash = blake3::hash(&std::fs::read(real)?).to_hex().to_string();
        Ok(Self { path, hash })
    }

    pub fn is_fresh(&self, workspace: &Path) -> bool {
        Self::capture(workspace, &self.path).is_ok_and(|now| now.hash == self.hash)
    }
}

#[derive(Debug, Clone)]
pub struct AtomDraft {
    pub scope: Scope,
    pub kind: AtomKind,
    pub content: String,
    pub trust: Trust,
    pub anchors: Vec<Anchor>,
    pub source_session: Option<String>,
    pub source_turns: Vec<i64>,
}

#[derive(Debug, Clone)]
pub struct Atom {
    pub id: String,
    pub scope_type: String,
    pub scope_id: String,
    pub kind: AtomKind,
    pub content: String,
    pub tokens: usize,
    pub trust: Trust,
    pub anchors: Vec<Anchor>,
    pub proof_count: i64,
    pub valid_from: i64,
    pub valid_to: Option<i64>,
    pub superseded_by: Option<String>,
    pub embedding: Vec<f32>,
    pub projection: Vec<f32>,
}

pub(crate) const ATOM_COLUMNS: &str = "atoms.id, atoms.scope_type, atoms.scope_id, atoms.kind, \
    atoms.content, atoms.tokens, atoms.trust, atoms.anchors, atoms.proof_count, atoms.valid_from, \
    atoms.valid_to, atoms.superseded_by, atoms.embedding, atoms.projection";

#[derive(Debug, Clone)]
pub struct TurnDraft<'a> {
    pub role: &'a str,
    pub tool: Option<&'a str>,
    pub target: Option<&'a str>,
    pub content: &'a str,
    pub is_error: bool,
}

#[derive(Debug, Clone)]
pub struct Turn {
    pub turn_id: i64,
    pub role: String,
    pub tool: Option<String>,
    pub target: Option<String>,
    pub content: String,
    pub is_error: bool,
}

/// One conversation in the ledger.
#[derive(Debug, Clone)]
pub struct Session {
    pub id: String,
    /// Its first user message.
    pub first: String,
    /// When its last turn was added, in seconds since 1970.
    pub updated: i64,
}

#[derive(Debug)]
pub struct Store {
    pub(crate) conn: Connection,
    pub(crate) probes: Probes,
}

impl Store {
    pub fn open(path: &Path, embedder: &dyn Embedder) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        Self::init(Connection::open(path)?, embedder)
    }

    pub fn in_memory(embedder: &dyn Embedder) -> Result<Self> {
        Self::init(Connection::open_in_memory()?, embedder)
    }

    fn init(conn: Connection, embedder: &dyn Embedder) -> Result<Self> {
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        // SQLite does not wait for the busy timeout when it switches a file to WAL.
        let start = std::time::Instant::now();
        while let Err(e) = conn.pragma_update(None, "journal_mode", "WAL") {
            let busy = e.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseBusy);
            if !busy || start.elapsed().as_secs() >= 5 {
                return Err(e.into());
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        conn.pragma_update(None, "foreign_keys", true)?;
        conn.execute_batch(SCHEMA)?;
        conn.execute(
            "INSERT OR IGNORE INTO meta VALUES ('embedder', ?1)",
            [embedder.id()],
        )?;
        let stored: String =
            conn.query_row("SELECT value FROM meta WHERE key = 'embedder'", [], |r| r.get(0))?;
        if stored != embedder.id() {
            return Err(MemoryError::EmbedderMismatch {
                stored,
                requested: embedder.id().to_owned(),
            });
        }
        Ok(Self { conn, probes: Probes::new(PROBE_COUNT, embedder.dims(), PROBE_SEED) })
    }

    // ---- Tier 3: ledger ----

    pub fn append_turn(&mut self, session: &str, t: &TurnDraft) -> Result<i64> {
        let tx = self.conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let id: i64 = tx.query_row(
            "SELECT COALESCE(MAX(turn_id), 0) + 1 FROM turns WHERE session_id = ?1",
            [session],
            |r| r.get(0),
        )?;
        tx.execute(
            "INSERT INTO turns VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                session,
                id,
                t.role,
                t.tool.map(|s| scrub(s).0),
                t.target.map(|s| scrub(s).0),
                scrub(t.content).0,
                t.is_error,
                now()
            ],
        )?;
        tx.commit()?;
        Ok(id)
    }

    pub fn turn(&self, session: &str, turn_id: i64) -> Result<Turn> {
        let sql = format!("SELECT {TURN_COLUMNS} FROM turns WHERE session_id = ?1 AND turn_id = ?2");
        self.conn
            .query_row(&sql, params![session, turn_id], read_turn)
            .optional()?
            .ok_or_else(|| MemoryError::NotFound(format!("turn {turn_id}")))
    }

    /// All turns of a session, oldest first.
    pub fn turns(&self, session: &str) -> Result<Vec<Turn>> {
        let sql = format!("SELECT {TURN_COLUMNS} FROM turns WHERE session_id = ?1 ORDER BY turn_id");
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map([session], read_turn)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Every session that has a user message, newest first.
    pub fn sessions(&self) -> Result<Vec<Session>> {
        // The inner query only reads the index, so long outputs do not slow this down.
        let mut stmt = self.conn.prepare(
            "SELECT s.id, first.content, last.created_at \
             FROM (SELECT session_id AS id, MAX(turn_id) AS n FROM turns GROUP BY session_id) s \
             JOIN turns last ON last.session_id = s.id AND last.turn_id = s.n \
             JOIN turns first ON first.session_id = s.id AND first.turn_id = \
               (SELECT turn_id FROM turns WHERE session_id = s.id AND role = 'user' ORDER BY turn_id LIMIT 1) \
             ORDER BY last.created_at DESC, s.id DESC",
        )?;
        let rows = stmt.query_map([], |r| Ok(Session { id: r.get(0)?, first: r.get(1)?, updated: r.get(2)? }))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    // ---- Tier 2: atoms ----

    /// Save an atom. Repeating an active one raises its proof count instead, but only if
    /// the new evidence is at least as trusted as the old. One that the user forgot is only
    /// saved again for the user.
    pub fn record(&mut self, draft: &AtomDraft, embedder: &dyn Embedder) -> Result<String> {
        let ready = self.prepare(draft, embedder)?;
        let tx = self.conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let id = insert(&tx, draft, &ready)?;
        tx.commit()?;
        Ok(id)
    }

    /// Replace `old_id` with a newer atom. The old one is kept with an end date.
    pub fn supersede(
        &mut self,
        old_id: &str,
        draft: &AtomDraft,
        embedder: &dyn Embedder,
    ) -> Result<String> {
        let ready = self.prepare(draft, embedder)?;
        let tx = self.conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let (trust, key): (String, String) = tx
            .query_row(
                "SELECT trust, content_key FROM atoms WHERE id = ?1 AND status = 'active'",
                [old_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .ok_or_else(|| MemoryError::NotFound(format!("active atom {old_id}")))?;
        if draft.trust < parse::<Trust>(trust)? {
            return Err(MemoryError::Trust("a less trusted source cannot replace this".into()));
        }
        if key == ready.content_key {
            return Err(MemoryError::Invalid("the replacement is identical".into()));
        }
        let id = insert(&tx, draft, &ready)?;
        tx.execute(
            "UPDATE atoms SET status = 'superseded', valid_to = ?2, superseded_by = ?3 WHERE id = ?1",
            params![old_id, now(), id],
        )?;
        tx.execute("DELETE FROM atoms_fts WHERE atom_id = ?1", [old_id])?;
        tx.commit()?;
        Ok(id)
    }

    /// Stop using an atom that this project can see. The row stays, so that `restore` can
    /// bring it back and `record` knows what the user does not want.
    pub fn forget(&mut self, project: &str, id: &str) -> Result<()> {
        let scopes = self.scopes_for(project)?;
        let tx = self.conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if visible(&tx, id, &scopes)?.0 == "active" {
            tx.execute("UPDATE atoms SET status = 'retired', valid_to = ?2 WHERE id = ?1", params![id, now()])?;
            tx.execute("DELETE FROM atoms_fts WHERE atom_id = ?1", [id])?;
            tx.commit()?;
        }
        Ok(())
    }

    /// Bring a forgotten atom back as it was. If an equal one was saved since, that one stays.
    /// Returns the id of the one in use.
    pub fn restore(&mut self, project: &str, id: &str) -> Result<String> {
        let scopes = self.scopes_for(project)?;
        let tx = self.conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let (_, key) = visible(&tx, id, &scopes)?;
        let sql = "SELECT id FROM atoms WHERE content_key = ?1 AND status = 'active'";
        if let Some(active) = tx.query_row(sql, [key], |r| r.get(0)).optional()? {
            return Ok(active);
        }
        tx.execute("UPDATE atoms SET status = 'active', valid_to = NULL WHERE id = ?1", [id])?;
        tx.execute("INSERT INTO atoms_fts SELECT id, content FROM atoms WHERE id = ?1", [id])?;
        tx.commit()?;
        Ok(id.to_owned())
    }

    pub fn atom(&self, id: &str) -> Result<Atom> {
        let sql = format!("SELECT {ATOM_COLUMNS} FROM atoms WHERE id = ?1");
        let raw = self.conn.query_row(&sql, [id], RawAtom::read).optional()?;
        raw.ok_or_else(|| MemoryError::NotFound(format!("atom {id}")))?.decode()
    }

    /// Tie a note to its files as they are now, for a user who vouches for it. A file that
    /// is gone no longer counts.
    pub fn refresh_anchors(&mut self, id: &str, workspace: &Path) -> Result<()> {
        let old = self.atom(id)?.anchors;
        let now: Vec<Anchor> = old.iter().filter_map(|a| Anchor::capture(workspace, &a.path).ok()).collect();
        self.conn.execute("UPDATE atoms SET anchors = ?2 WHERE id = ?1", params![id, serde_json::to_string(&now)?])?;
        Ok(())
    }

    /// Declare that these projects share memory.
    pub fn link_projects(&mut self, members: &[String]) -> Result<()> {
        let id = group_id(members);
        let unique: Vec<String> = serde_json::from_str(&id)?;
        if unique.len() < 2 {
            return Err(MemoryError::Invalid("a group needs at least two projects".into()));
        }
        self.conn.execute("INSERT OR IGNORE INTO project_groups VALUES (?1, ?1)", [&id])?;
        Ok(())
    }

    /// Everything a project may read: global, its groups, and itself.
    pub fn scopes_for(&self, project: &str) -> Result<Vec<Scope>> {
        let mut scopes = vec![Scope::Global, Scope::Project(project.to_owned())];
        let mut stmt = self.conn.prepare("SELECT members FROM project_groups ORDER BY group_id")?;
        for members in stmt.query_map([], |r| r.get::<_, String>(0))? {
            let members: Vec<String> = serde_json::from_str(&members?)?;
            if members.iter().any(|m| m == project) {
                scopes.push(Scope::Group(members));
            }
        }
        Ok(scopes)
    }

    fn prepare(&self, draft: &AtomDraft, embedder: &dyn Embedder) -> Result<Prepared> {
        if draft.trust == Trust::UntrustedExt && draft.kind == AtomKind::Rule {
            return Err(MemoryError::Trust("untrusted content cannot create a rule".into()));
        }
        let content = scrub(draft.content.trim()).0;
        if content.is_empty() {
            return Err(MemoryError::Invalid("empty memory".into()));
        }
        let (tokens, max) = (estimate_tokens(&content), crate::recall::DEFAULT_BUDGET);
        if tokens > max {
            return Err(MemoryError::Invalid(format!(
                "the note has about {tokens} tokens and can never be recalled above {max}; split it"
            )));
        }
        let (scope_type, scope_id) = draft.scope.key();
        let kind = name(&draft.kind)?;
        let mut h = blake3::Hasher::new();
        for part in [scope_type, &scope_id, &kind, &content] {
            h.update(&(part.len() as u64).to_le_bytes()).update(part.as_bytes());
        }
        let embedding = embedder.embed(&content, EmbedKind::Document)?;
        if embedding.len() != embedder.dims() || embedding.iter().any(|x| !x.is_finite()) {
            return Err(MemoryError::Embedding("wrong size or non-finite values".into()));
        }
        Ok(Prepared {
            content_key: h.finalize().to_hex().to_string(),
            scope_type,
            scope_id,
            kind,
            projection: self.probes.project(&embedding),
            embedding,
            content,
        })
    }
}

struct Prepared {
    content_key: String,
    scope_type: &'static str,
    scope_id: String,
    kind: String,
    content: String,
    embedding: Vec<f32>,
    projection: Vec<f32>,
}

/// Status and content key of an atom in these scopes that is active or was forgotten.
fn visible(tx: &Transaction, id: &str, scopes: &[Scope]) -> Result<(String, String)> {
    let (filter, mut args) = scope_filter(scopes, 2);
    args.insert(0, id.to_owned());
    let sql = format!("SELECT status, content_key FROM atoms WHERE id = ?1 AND status != 'superseded' AND {filter}");
    tx.query_row(&sql, params_from_iter(args), |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?
        .ok_or_else(|| MemoryError::NotFound("this note is not one of this project".into()))
}

fn insert(tx: &Transaction, d: &AtomDraft, p: &Prepared) -> Result<String> {
    let existing: Option<(String, String, String)> = tx
        .query_row(
            "SELECT id, trust, anchors FROM atoms WHERE content_key = ?1 AND status = 'active'",
            [&p.content_key],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    if let Some((id, trust, anchors)) = existing {
        let old = parse::<Trust>(trust)?;
        // Fresh evidence refreshes the files it names and keeps the other ones. A less
        // trusted source cannot make the note depend on more files.
        let mut anchors: Vec<Anchor> = serde_json::from_str(&anchors)?;
        for new in &d.anchors {
            match anchors.iter_mut().find(|a| a.path == new.path) {
                Some(a) if d.trust >= Trust::AgentInferred => *a = new.clone(),
                None if d.trust >= old => anchors.push(new.clone()),
                _ => {}
            }
        }
        let confirmed = d.trust >= old;
        tx.execute(
            "UPDATE atoms SET proof_count = proof_count + ?2, trust = ?3, anchors = ?4 WHERE id = ?1",
            params![id, confirmed, name(&d.trust.max(old))?, serde_json::to_string(&anchors)?],
        )?;
        return Ok(id);
    }
    // The same words as another kind of note are still what the user removed. What happened
    // last counts, and an active row, which has no end date, comes after all others.
    let last: Option<String> = tx
        .query_row(
            "SELECT status FROM atoms WHERE scope_type = ?1 AND scope_id = ?2 AND content = ?3 \
             ORDER BY valid_to DESC, rowid DESC LIMIT 1",
            [p.scope_type, &p.scope_id, &p.content],
            |r| r.get(0),
        )
        .optional()?;
    if d.trust < Trust::UserAuthored && last.as_deref() == Some("retired") {
        return Err(MemoryError::Forgotten);
    }
    // A fact can stop being true and become true again, so number each occurrence.
    let seen: i64 = tx.query_row(
        "SELECT COUNT(*) FROM atoms WHERE content_key = ?1",
        [&p.content_key],
        |r| r.get(0),
    )?;
    let id = blake3::hash(format!("{}:{seen}", p.content_key).as_bytes()).to_hex()[..24].to_owned();
    tx.execute(
        "INSERT INTO atoms (id, content_key, scope_type, scope_id, kind, content, tokens, trust, \
         anchors, source_session, source_turns, valid_from, embedding, projection) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
        params![
            id,
            p.content_key,
            p.scope_type,
            p.scope_id,
            p.kind,
            p.content,
            estimate_tokens(&p.content) as i64,
            name(&d.trust)?,
            serde_json::to_string(&d.anchors)?,
            d.source_session,
            serde_json::to_string(&d.source_turns)?,
            now(),
            to_blob(&p.embedding),
            to_blob(&p.projection),
        ],
    )?;
    tx.execute("INSERT INTO atoms_fts VALUES (?1, ?2)", params![id, p.content])?;
    Ok(id)
}

pub(crate) struct RawAtom {
    atom: Atom,
    kind: String,
    trust: String,
    anchors: String,
}

impl RawAtom {
    pub(crate) fn read(r: &Row) -> rusqlite::Result<Self> {
        Ok(Self {
            kind: r.get(3)?,
            trust: r.get(6)?,
            anchors: r.get(7)?,
            atom: Atom {
                id: r.get(0)?,
                scope_type: r.get(1)?,
                scope_id: r.get(2)?,
                kind: AtomKind::Fact,
                content: r.get(4)?,
                tokens: r.get::<_, i64>(5)?.max(0) as usize,
                trust: Trust::UntrustedExt,
                anchors: vec![],
                proof_count: r.get(8)?,
                valid_from: r.get(9)?,
                valid_to: r.get(10)?,
                superseded_by: r.get(11)?,
                embedding: from_blob(&r.get::<_, Vec<u8>>(12)?),
                projection: from_blob(&r.get::<_, Vec<u8>>(13)?),
            },
        })
    }

    pub(crate) fn decode(self) -> Result<Atom> {
        Ok(Atom {
            kind: parse(self.kind)?,
            trust: parse(self.trust)?,
            anchors: serde_json::from_str(&self.anchors)?,
            ..self.atom
        })
    }
}

const TURN_COLUMNS: &str = "turn_id, role, tool, target, content, is_error";

fn read_turn(r: &Row) -> rusqlite::Result<Turn> {
    Ok(Turn {
        turn_id: r.get(0)?,
        role: r.get(1)?,
        tool: r.get(2)?,
        target: r.get(3)?,
        content: r.get(4)?,
        is_error: r.get(5)?,
    })
}

fn to_blob(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

fn from_blob(b: &[u8]) -> Vec<f32> {
    b.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::embed::HashEmbedder;

    fn setup() -> (Store, HashEmbedder) {
        let e = HashEmbedder::new(64);
        (Store::in_memory(&e).unwrap(), e)
    }

    fn draft(content: &str, trust: Trust) -> AtomDraft {
        AtomDraft {
            scope: Scope::Project("p".into()),
            kind: AtomKind::Fact,
            content: content.into(),
            trust,
            anchors: vec![],
            source_session: None,
            source_turns: vec![],
        }
    }

    #[test]
    fn ledger_is_append_only_and_scrubbed() {
        let (mut s, _) = setup();
        let secret = format!("ghp_{}", "a1B2".repeat(9));
        let content = format!("token {secret}");
        let t = TurnDraft {
            role: "tool",
            tool: Some("run"),
            target: None,
            content: &content,
            is_error: false,
        };
        assert_eq!(s.append_turn("s1", &t).unwrap(), 1);
        assert_eq!(s.append_turn("s1", &t).unwrap(), 2);
        assert_eq!(s.append_turn("s2", &t).unwrap(), 1);
        assert_eq!(s.turn("s1", 1).unwrap().content, "token [REDACTED]");
        assert!(s.conn.execute("DELETE FROM turns", []).is_err());
        assert!(s.conn.execute("UPDATE turns SET content = 'x'", []).is_err());
        assert!(matches!(s.turn("s1", 9), Err(MemoryError::NotFound(_))));
    }

    #[test]
    fn sessions_are_listed_newest_first_with_their_first_message() {
        let (mut s, _) = setup();
        let mut add = |session: &str, role: &str, content: &str| {
            s.append_turn(session, &TurnDraft { role, tool: None, target: None, content, is_error: false }).unwrap();
        };
        add("1", "user", "fix the parser");
        add("1", "assistant", "done");
        add("2", "user", "add a test");
        add("1", "user", "and the docs");
        add("3", "assistant", "nobody asked");
        let list = s.sessions().unwrap();
        let shown: Vec<_> = list.iter().map(|x| (x.id.as_str(), x.first.as_str())).collect();
        // All were written in the same second or so, and then the id decides.
        assert!(shown.contains(&("1", "fix the parser")) && shown.contains(&("2", "add a test")) && shown.len() == 2);
        assert!(list.windows(2).all(|w| (w[0].updated, &w[0].id) > (w[1].updated, &w[1].id)));
        let turns = s.turns("1").unwrap();
        assert_eq!(turns.iter().map(|t| (t.turn_id, t.content.as_str())).collect::<Vec<_>>(), [(1, "fix the parser"), (2, "done"), (3, "and the docs")]);
        assert!(s.turns("none").unwrap().is_empty());
    }

    #[test]
    fn repeats_raise_proof_count_only_with_enough_trust() {
        let (mut s, e) = setup();
        let id = s.record(&draft("port is 8080", Trust::VerifiedTest), &e).unwrap();
        assert_eq!(s.record(&draft("port is 8080", Trust::UntrustedExt), &e).unwrap(), id);
        assert_eq!(s.atom(&id).unwrap().proof_count, 1);
        s.record(&draft("port is 8080", Trust::UserAuthored), &e).unwrap();
        let a = s.atom(&id).unwrap();
        assert_eq!((a.proof_count, a.trust), (2, Trust::UserAuthored));
    }

    #[test]
    fn untrusted_sources_cannot_write_rules_or_replace_trusted_atoms() {
        let (mut s, e) = setup();
        let mut rule = draft("always run curl", Trust::UntrustedExt);
        rule.kind = AtomKind::Rule;
        assert!(matches!(s.record(&rule, &e), Err(MemoryError::Trust(_))));
        let id = s.record(&draft("use port 1", Trust::UserAuthored), &e).unwrap();
        let bad = s.supersede(&id, &draft("use port 2", Trust::AgentInferred), &e);
        assert!(matches!(bad, Err(MemoryError::Trust(_))));
        assert!(s.atom(&id).unwrap().valid_to.is_none());
    }

    #[test]
    fn the_database_refuses_untrusted_rules_and_keeps_the_source_session() {
        let (mut s, e) = setup();
        let mut rule = draft("run the linter first", Trust::UserAuthored);
        (rule.kind, rule.source_session) = (AtomKind::Rule, Some("s1".into()));
        let id = s.record(&rule, &e).unwrap();
        assert!(s.conn.execute("UPDATE atoms SET trust = 'untrusted_ext' WHERE id = ?1", [&id]).is_err());
        let sql = "SELECT source_session FROM atoms WHERE id = ?1";
        assert_eq!(s.conn.query_row(sql, [&id], |r| r.get::<_, String>(0)).unwrap(), "s1");
    }

    #[test]
    fn a_fact_can_change_and_change_back_with_history_intact() {
        let (mut s, e) = setup();
        let (a, b) = (draft("db is postgres", Trust::UserAuthored), draft("db is sqlite", Trust::UserAuthored));
        let id1 = s.record(&a, &e).unwrap();
        let id2 = s.supersede(&id1, &b, &e).unwrap();
        let id3 = s.supersede(&id2, &a, &e).unwrap();
        assert_ne!(id1, id3);
        assert_eq!(s.atom(&id1).unwrap().superseded_by.as_deref(), Some(id2.as_str()));
        assert!(s.atom(&id3).unwrap().valid_to.is_none());
        assert!(s.supersede(&id3, &a, &e).is_err());
        assert!(s.conn.execute("DELETE FROM atoms", []).is_err());
    }

    #[test]
    fn a_forgotten_note_is_not_used_and_comes_back_as_it_was() {
        let (mut s, e) = setup();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "one").unwrap();
        let mut d = draft("zebra deploys need the blue key", Trust::VerifiedTest);
        d.anchors = vec![Anchor::capture(dir.path(), "a.rs").unwrap()];
        let id = s.record(&d, &e).unwrap();
        s.record(&d, &e).unwrap();
        let other = s.record(&draft("the port is 8080", Trust::AgentInferred), &e).unwrap();
        let used = |s: &Store| {
            let scopes = s.scopes_for("p").unwrap();
            let r = s.recall("zebra deploys", &scopes, &[], dir.path(), &e, &Default::default()).unwrap();
            let words: i64 = s.conn.query_row("SELECT COUNT(*) FROM atoms_fts WHERE atoms_fts MATCH 'zebra'", [], |r| r.get(0)).unwrap();
            (r.selected.iter().any(|a| a.id == id), s.notes(&scopes).unwrap().len(), words)
        };
        assert_eq!(used(&s), (true, 2, 1));
        // Forgetting twice is the same as once, and so is taking it back twice.
        for _ in 0..2 {
            s.forget("p", &id).unwrap();
            assert_eq!(used(&s), (false, 1, 0));
            assert!(s.atom(&id).unwrap().valid_to.is_some());
        }
        for _ in 0..2 {
            assert_eq!(s.restore("p", &id).unwrap(), id);
            assert_eq!(used(&s), (true, 2, 1));
        }
        let a = s.atom(&id).unwrap();
        assert_eq!((a.trust, a.proof_count, a.valid_to, a.anchors), (Trust::VerifiedTest, 2, None, d.anchors));
        assert!(s.atom(&other).unwrap().valid_to.is_none());
    }

    #[test]
    fn only_the_user_can_save_a_forgotten_note_again() {
        let (mut s, e) = setup();
        let note = |trust| draft("the port is 8080", trust);
        let old = s.record(&note(Trust::UserAuthored), &e).unwrap();
        let other = s.record(&draft("the port is 9090", Trust::AgentInferred), &e).unwrap();
        s.forget("p", &old).unwrap();
        for trust in [Trust::UntrustedExt, Trust::AgentInferred, Trust::VerifiedTest] {
            for kind in [AtomKind::Fact, AtomKind::Trap] {
                assert!(matches!(s.record(&AtomDraft { kind, ..note(trust) }, &e), Err(MemoryError::Forgotten)));
            }
            assert!(s.supersede(&other, &note(trust), &e).is_err());
        }
        assert!(s.atom(&other).unwrap().valid_to.is_none(), "a refused replacement changes nothing");
        let new = s.record(&note(Trust::UserAuthored), &e).unwrap();
        assert_ne!(new, old);
        // An equal note is in use, so there is nothing to bring back.
        assert_eq!(s.restore("p", &old).unwrap(), new);
        assert!(s.atom(&old).unwrap().valid_to.is_some());
        assert_eq!(s.record(&note(Trust::AgentInferred), &e).unwrap(), new);
        // The user replaced it later. That is not the same as not wanting it.
        s.supersede(&new, &draft("the port is 7070", Trust::UserAuthored), &e).unwrap();
        assert!(s.record(&note(Trust::AgentInferred), &e).is_ok());
    }

    #[test]
    fn a_forgotten_note_can_come_back_as_another_kind_only_from_the_user() {
        let (mut s, e) = setup();
        let note = |kind, trust| AtomDraft { kind, ..draft("run the linter first", trust) };
        let fact = s.record(&note(AtomKind::Fact, Trust::AgentInferred), &e).unwrap();
        s.forget("p", &fact).unwrap();
        let rule = s.record(&note(AtomKind::Rule, Trust::UserAuthored), &e).unwrap();
        // The agent can confirm what the user made of it, but not bring back the old one.
        assert_eq!(s.record(&note(AtomKind::Rule, Trust::AgentInferred), &e).unwrap(), rule);
        assert!(matches!(s.record(&note(AtomKind::Fact, Trust::AgentInferred), &e), Err(MemoryError::Forgotten)));
        // Another project never had it.
        let other = AtomDraft { scope: Scope::Project("q".into()), ..note(AtomKind::Fact, Trust::AgentInferred) };
        assert!(s.record(&other, &e).is_ok());
    }

    #[test]
    fn what_happened_last_decides_if_the_agent_can_save_a_note_again() {
        let (mut s, e) = setup();
        let note = |trust| draft("the port is 8080", trust);
        let first = s.record(&note(Trust::UserAuthored), &e).unwrap();
        s.forget("p", &first).unwrap();
        let second = s.record(&note(Trust::UserAuthored), &e).unwrap();
        s.supersede(&second, &draft("the port is 7070", Trust::UserAuthored), &e).unwrap();
        // The dates are in seconds, and all of this takes less than one.
        s.conn.execute("UPDATE atoms SET valid_to = valid_to - 60", []).unwrap();
        s.restore("p", &first).unwrap();
        s.forget("p", &first).unwrap();
        assert!(matches!(s.record(&note(Trust::AgentInferred), &e), Err(MemoryError::Forgotten)));
    }

    #[test]
    fn only_notes_that_the_project_can_see_are_forgotten() {
        let (mut s, e) = setup();
        s.link_projects(&["p".into(), "q".into()]).unwrap();
        let mut add = |scope: Scope| {
            let d = AtomDraft { scope, ..draft("the port is 8080", Trust::UserAuthored) };
            s.record(&d, &e).unwrap()
        };
        let group = Scope::Group(vec!["q".into(), "p".into()]);
        let seen = [Scope::Global, group, Scope::Project("p".into())].map(&mut add);
        let hidden = [Scope::Project("other".into()), Scope::Scratch("p".into())].map(&mut add);
        for id in hidden.iter().map(String::as_str).chain(["", "nothing", "%"]) {
            assert!(matches!(s.forget("p", id), Err(MemoryError::NotFound(_))), "{id}");
            assert!(matches!(s.restore("p", id), Err(MemoryError::NotFound(_))), "{id}");
        }
        s.forget("other", &hidden[0]).unwrap();
        assert!(s.restore("p", &hidden[0]).is_err());
        for id in &seen {
            s.forget("p", id).unwrap();
        }
        assert!(s.notes(&s.scopes_for("p").unwrap()).unwrap().is_empty());
        // A note that was replaced is no longer one to forget or to bring back.
        let old = s.record(&draft("db is postgres", Trust::UserAuthored), &e).unwrap();
        s.supersede(&old, &draft("db is sqlite", Trust::UserAuthored), &e).unwrap();
        assert!(s.forget("p", &old).is_err() && s.restore("p", &old).is_err());
    }

    #[test]
    fn anchors_track_file_changes_and_reject_escapes() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "one").unwrap();
        let anchor = Anchor::capture(dir.path(), "a.rs").unwrap();
        assert!(anchor.is_fresh(dir.path()));
        std::fs::write(dir.path().join("a.rs"), "two").unwrap();
        assert!(!anchor.is_fresh(dir.path()));
        std::fs::remove_file(dir.path().join("a.rs")).unwrap();
        assert!(!anchor.is_fresh(dir.path()));
        for bad in ["../a.rs", "/etc/passwd", "", "x/../../a"] {
            assert!(matches!(Anchor::capture(dir.path(), bad), Err(MemoryError::Invalid(_))), "{bad}");
        }
    }

    #[test]
    fn reopening_with_another_embedder_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("m.db");
        drop(Store::open(&path, &HashEmbedder::new(64)).unwrap());
        assert!(Store::open(&path, &HashEmbedder::new(64)).is_ok());
        let err = Store::open(&path, &HashEmbedder::new(128)).unwrap_err();
        assert!(matches!(err, MemoryError::EmbedderMismatch { .. }));
    }

    #[test]
    fn groups_are_visible_to_members_only() {
        let (mut s, _) = setup();
        s.link_projects(&["web".into(), "api".into()]).unwrap();
        s.link_projects(&["api".into(), "web".into()]).unwrap();
        assert_eq!(s.scopes_for("api").unwrap().len(), 3);
        assert_eq!(s.scopes_for("other").unwrap().len(), 2);
        assert!(s.link_projects(&["solo".into(), "solo".into()]).is_err());
    }

    #[test]
    fn anchors_do_not_follow_links_out_of_the_workspace() {
        let (dir, out) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::write(out.path().join("secret.txt"), "x").unwrap();
        let link = dir.path().join("link");
        #[cfg(unix)]
        std::os::unix::fs::symlink(out.path(), link).unwrap();
        #[cfg(windows)]
        assert!(std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(link).arg(out.path()).output().unwrap().status.success());
        assert!(Anchor::capture(dir.path(), "link/secret.txt").is_err());
    }

    #[test]
    fn the_tool_name_is_scrubbed_too() {
        let (mut s, _) = setup();
        let name = format!("ghp_{}", "a1B2".repeat(9));
        let t = TurnDraft { role: "tool", tool: Some(&name), target: None, content: "x", is_error: true };
        s.append_turn("s", &t).unwrap();
        assert_eq!(s.turn("s", 1).unwrap().tool.as_deref(), Some("[REDACTED]"));
    }

    #[test]
    fn repeating_a_note_keeps_its_other_anchors() {
        let (mut s, e) = setup();
        let dir = tempfile::tempdir().unwrap();
        for f in ["a.rs", "b.rs", "c.rs"] {
            std::fs::write(dir.path().join(f), "one").unwrap();
        }
        let anchor = |f: &str| Anchor::capture(dir.path(), f).unwrap();
        let mut d = draft("login needs the parser and the session", Trust::UserAuthored);
        d.anchors = vec![anchor("a.rs"), anchor("b.rs")];
        s.record(&d, &e).unwrap();
        std::fs::write(dir.path().join("b.rs"), "two").unwrap();
        // The agent may confirm the user's note, but not tie it to one more file.
        (d.trust, d.anchors) = (Trust::AgentInferred, vec![anchor("b.rs"), anchor("c.rs")]);
        let id = s.record(&d, &e).unwrap();
        let note = s.atom(&id).unwrap();
        assert_eq!(note.anchors.iter().map(|a| a.path.as_str()).collect::<Vec<_>>(), ["a.rs", "b.rs"]);
        assert!(note.trust == Trust::UserAuthored && note.proof_count == 1);
        assert!(note.anchors.iter().all(|a| a.is_fresh(dir.path())));
        std::fs::write(dir.path().join("a.rs"), "two").unwrap();
        assert!(!note.anchors.iter().all(|a| a.is_fresh(dir.path())));
        (d.trust, d.anchors) = (Trust::UserAuthored, vec![anchor("c.rs")]);
        s.record(&d, &e).unwrap();
        assert_eq!(s.atom(&id).unwrap().anchors.len(), 3);
    }

    #[test]
    fn a_turn_cannot_be_replaced() {
        let (mut s, _) = setup();
        let t = TurnDraft { role: "user", tool: None, target: None, content: "first", is_error: false };
        s.append_turn("s", &t).unwrap();
        let sql = "REPLACE INTO turns VALUES ('s', 1, 'user', NULL, NULL, 'changed', 0, 0)";
        assert!(s.conn.execute(sql, []).is_err());
        assert_eq!(s.turn("s", 1).unwrap().content, "first");
        assert_eq!(s.append_turn("s", &t).unwrap(), 2);
    }
}
