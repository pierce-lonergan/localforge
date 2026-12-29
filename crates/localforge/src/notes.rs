//! The notes of a project, for the user to read, add to and forget.

use anyhow::{Result, bail, ensure};
use localforge_memory::embed::Embedder;
use localforge_memory::store::{Atom, AtomDraft, AtomKind, Scope, Store, Trust};
use serde::Serialize;
use std::path::Path;

#[derive(Debug, Clone, Serialize)]
pub struct Note {
    pub id: String,
    pub kind: AtomKind,
    /// Who it comes from: "you", "verified", "agent" or "external".
    pub trust: &'static str,
    pub content: String,
    pub files: Vec<String>,
    /// A file it describes has changed or is gone, so the agent does not use it.
    pub stale: bool,
}

impl Note {
    fn new(a: Atom, root: &Path) -> Self {
        Self {
            stale: a.anchors.iter().any(|f| !f.is_fresh(root)),
            trust: match a.trust {
                Trust::UserAuthored => "you",
                Trust::VerifiedTest => "verified",
                Trust::AgentInferred => "agent",
                Trust::UntrustedExt => "external",
            },
            files: a.anchors.into_iter().map(|f| f.path).collect(),
            id: a.id,
            kind: a.kind,
            content: a.content,
        }
    }
}

/// Notes with all words of `query` in their text or file names, newest first. The start of a
/// word is enough, so that a list can follow the typing.
pub fn list(store: &Store, project: &str, root: &Path, query: Option<&str>) -> Result<Vec<Note>> {
    let words: Vec<String> = query.unwrap_or_default().to_lowercase().split_whitespace().map(str::to_owned).collect();
    let mut notes = Vec::new();
    for a in store.notes(&store.scopes_for(project)?)? {
        let files: Vec<&str> = a.anchors.iter().map(|f| f.path.as_str()).collect();
        let text = format!("{}\n{}", a.content, files.join("\n")).to_lowercase();
        if words.iter().all(|w| text.contains(w)) {
            notes.push(Note::new(a, root));
        }
    }
    Ok(notes)
}

#[derive(Debug, Clone, Serialize)]
pub struct Added {
    pub id: String,
    /// Parts that looked like secrets were removed.
    pub redacted: bool,
}

/// Save a note that the user vouches for.
pub fn add(store: &mut Store, project: &str, root: &Path, kind: AtomKind, content: &str, e: &dyn Embedder) -> Result<Added> {
    let draft = AtomDraft {
        scope: Scope::Project(project.to_owned()),
        kind,
        content: content.to_owned(),
        trust: Trust::UserAuthored,
        anchors: vec![],
        source_session: None,
        source_turns: vec![],
    };
    let id = store.record(&draft, e)?;
    // The agent may have saved the same note, tied to files that changed since.
    store.refresh_anchors(&id, root)?;
    let redacted = store.atom(&id)?.content.contains("[REDACTED]");
    Ok(Added { id, redacted })
}

/// Stop using a note. Only the user can save the same one again. Every folder has its own
/// database, so a note of a wider scope goes away for this folder and for no other.
pub fn forget(store: &mut Store, project: &str, id: &str) -> Result<()> {
    store.forget(project, id)?;
    Ok(())
}

/// Take that back. Returns the note as it is in use now.
pub fn restore(store: &mut Store, project: &str, root: &Path, id: &str) -> Result<Note> {
    let id = store.restore(project, id)?;
    Ok(Note::new(store.atom(&id)?, root))
}

/// The note whose id starts like this. A listed id is cut to 8 characters, and with fewer a
/// slip of the finger could name another note.
pub fn find(store: &Store, project: &str, start: &str) -> Result<Atom> {
    ensure!(start.len() >= 8, "give at least the 8 characters that `memory recall` shows for a note");
    let mut found = store.notes(&store.scopes_for(project)?)?;
    found.retain(|a| a.id.starts_with(start));
    match found.len() {
        0 => bail!("no note of this project has an id that starts with {start}"),
        1 => Ok(found.remove(0)),
        n => bail!("{n} notes have an id that starts with {start}, so give more of it"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use localforge_memory::store::Anchor;

    #[test]
    fn notes_are_listed_and_searched_with_their_state() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("auth.rs"), "v1").unwrap();
        let e = crate::data::embedder();
        let mut store = Store::in_memory(&e).unwrap();
        let yours = add(&mut store, "p", dir.path(), AtomKind::Rule, "Never push to main", &e).unwrap();
        assert!(!yours.redacted);
        assert!(add(&mut store, "p", dir.path(), AtomKind::Fact, "the admin password: correcthorse99", &e).unwrap().redacted);
        add(&mut store, "other", dir.path(), AtomKind::Fact, "a note of another project", &e).unwrap();
        let draft = AtomDraft {
            scope: Scope::Project("p".into()), kind: AtomKind::Fact, trust: Trust::AgentInferred,
            content: "tokens expire in UTC".into(), anchors: vec![Anchor::capture(dir.path(), "auth.rs").unwrap()],
            source_session: None, source_turns: vec![],
        };
        store.record(&draft, &e).unwrap();

        let find = |q: Option<&str>| list(&store, "p", dir.path(), q).unwrap();
        assert_eq!(find(None).len(), 3);
        assert_eq!(serde_json::to_value(find(Some("PUSH nev"))).unwrap(), serde_json::json!([
            {"id": yours.id, "kind": "rule", "trust": "you", "content": "Never push to main", "files": [], "stale": false}]));
        // The file name is searched as well.
        let note = find(Some("auth utc")).remove(0);
        assert!(note.trust == "agent" && note.files == ["auth.rs"] && !note.stale);
        std::fs::write(dir.path().join("auth.rs"), "v2").unwrap();
        assert!(find(Some("utc"))[0].stale);
        assert!(find(Some("nothing like this")).is_empty());
    }

    #[test]
    fn a_forgotten_note_is_not_listed_until_it_is_taken_back() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("auth.rs"), "v1").unwrap();
        let e = crate::data::embedder();
        let mut store = Store::in_memory(&e).unwrap();
        let draft = AtomDraft {
            scope: Scope::Project("p".into()), kind: AtomKind::Trap, trust: Trust::AgentInferred,
            content: "tokens expire in UTC".into(), anchors: vec![Anchor::capture(dir.path(), "auth.rs").unwrap()],
            source_session: None, source_turns: vec![],
        };
        let id = store.record(&draft, &e).unwrap();
        add(&mut store, "p", dir.path(), AtomKind::Rule, "Never push to main", &e).unwrap();
        let before = serde_json::to_value(list(&store, "p", dir.path(), None).unwrap()).unwrap();

        assert!(forget(&mut store, "other", &id).is_err());
        assert_eq!(find(&store, "p", &id[..8]).unwrap().id, id);
        assert!(find(&store, "p", &id[..7]).is_err() && find(&store, "other", &id).is_err());
        forget(&mut store, "p", &id).unwrap();
        assert!(find(&store, "p", &id).is_err());
        let left = list(&store, "p", dir.path(), None).unwrap();
        assert!(left.len() == 1 && left[0].content == "Never push to main");
        // A file that changed in the meantime counts, as it would have without this.
        std::fs::write(dir.path().join("auth.rs"), "v2").unwrap();
        let back = restore(&mut store, "p", dir.path(), &id).unwrap();
        assert!(back.stale && back.trust == "agent" && back.files == ["auth.rs"] && back.id == id);
        std::fs::write(dir.path().join("auth.rs"), "v1").unwrap();
        assert_eq!(serde_json::to_value(list(&store, "p", dir.path(), None).unwrap()).unwrap(), before);
    }
}
