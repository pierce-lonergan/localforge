//! The notes of a project, for the user to read and add to.

use anyhow::Result;
use localforge_memory::embed::Embedder;
use localforge_memory::store::{AtomDraft, AtomKind, Scope, Store, Trust};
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

/// Notes with all words of `query` in their text or file names, newest first. The start of a
/// word is enough, so that a list can follow the typing.
pub fn list(store: &Store, project: &str, root: &Path, query: Option<&str>) -> Result<Vec<Note>> {
    let words: Vec<String> = query.unwrap_or_default().to_lowercase().split_whitespace().map(str::to_owned).collect();
    let mut notes = Vec::new();
    for a in store.notes(&store.scopes_for(project)?)? {
        let files: Vec<String> = a.anchors.iter().map(|f| f.path.clone()).collect();
        let text = format!("{}\n{}", a.content, files.join("\n")).to_lowercase();
        if !words.iter().all(|w| text.contains(w)) {
            continue;
        }
        notes.push(Note {
            stale: a.anchors.iter().any(|f| !f.is_fresh(root)),
            trust: match a.trust {
                Trust::UserAuthored => "you",
                Trust::VerifiedTest => "verified",
                Trust::AgentInferred => "agent",
                Trust::UntrustedExt => "external",
            },
            id: a.id,
            kind: a.kind,
            content: a.content,
            files,
        });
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
}
