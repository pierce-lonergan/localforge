//! Where the user's notes and conversations are kept.

use anyhow::{Context, Result};
use localforge_memory::embed::{Embedder, HashEmbedder};
use localforge_memory::store::Store;
use std::path::{Path, PathBuf};

pub fn embedder() -> HashEmbedder {
    HashEmbedder::new(256)
}

/// Where this user's notes live. Not in the project, because a cloned repository could
/// bring its own database with notes that claim to be the user's.
pub fn data_dir() -> Result<PathBuf> {
    let var = |k: &str| std::env::var_os(k).map(PathBuf::from).filter(|p| p.is_absolute());
    let base = if cfg!(windows) {
        var("LOCALAPPDATA")
    } else {
        var("XDG_DATA_HOME").or_else(|| Some(var("HOME")?.join(".local/share")))
    };
    Ok(base.context("no user data folder: set LOCALAPPDATA or HOME")?.join("localforge"))
}

/// The database of the project in this folder. It is created if there is none.
pub fn open_store(root: &Path, e: &dyn Embedder) -> Result<Store> {
    let id = localforge_memory::store::workspace_id(&root.canonicalize()?);
    Ok(Store::open(&data_dir()?.join("projects").join(id).join("localforge.db"), e)?)
}

/// The name that notes of this project are filed under.
pub fn project_name(root: &Path) -> String {
    root.file_name().map_or("root".into(), |n| n.to_string_lossy().into_owned())
}
