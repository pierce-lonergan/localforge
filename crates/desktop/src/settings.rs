//! The settings of the app, one JSON file in the data folder.

use anyhow::{Context, Result, bail, ensure};
use localforge::llm::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::Write;
use std::path::{Path, PathBuf};

const MAX_RECENT: usize = 10;
const MIN_CTX: u64 = 4096;
const MAX_CTX: u64 = 1 << 20;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: Theme,
    pub project: Option<PathBuf>,
    /// Folders that were open before, the latest first.
    pub recent: Vec<PathBuf>,
    pub model: Option<Model>,
    pub ctx: u64,
    pub temperature: f32,
    /// llama-server, if it is not found by itself.
    pub server: Option<PathBuf>,
    pub auto_update: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    System,
    Light,
    Dark,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Model {
    File { file: PathBuf },
    /// A model server that already runs on this computer.
    Url { url: String, name: String },
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: Theme::System,
            project: None,
            recent: Vec::new(),
            model: None,
            ctx: 32_768,
            temperature: 0.2,
            server: None,
            auto_update: true,
        }
    }
}

impl Settings {
    /// Read the file. A damaged one is put aside, so that it is not lost with the next save.
    pub fn load(file: &Path) -> Self {
        let Ok(bytes) = std::fs::read(file) else { return Self::default() };
        match serde_json::from_slice(&bytes) {
            Ok(Value::Object(saved)) => Self::from_parts(saved).tidy(),
            _ => {
                let _ = std::fs::rename(file, file.with_extension("damaged.json"));
                Self::default()
            }
        }
    }

    /// Take each value that can be used, and the default for the others.
    fn from_parts(saved: serde_json::Map<String, Value>) -> Self {
        let mut settings = Self::default();
        for (key, value) in saved {
            let Ok(mut next) = serde_json::to_value(&settings) else { continue };
            next[key] = value;
            settings = serde_json::from_value(next).unwrap_or(settings);
        }
        settings
    }

    /// Write to a new file first, so that a crash leaves either the old or the new settings.
    pub fn save(&self, file: &Path) -> Result<()> {
        let dir = file.parent().context("the settings have no folder")?;
        let write = || -> Result<()> {
            std::fs::create_dir_all(dir)?;
            let temp = file.with_extension(format!("{}.tmp", std::process::id()));
            let mut out = std::fs::File::create(&temp)?;
            out.write_all(&serde_json::to_vec_pretty(self)?)?;
            out.sync_all()?;
            Ok(std::fs::rename(&temp, file)?)
        };
        write().context("the settings could not be saved")
    }

    /// Bring numbers into range and put the open project at the top of the recent ones.
    pub fn tidy(mut self) -> Self {
        // "Copy as path" in Windows puts quotes around it.
        let unquoted = |p: &Path| p.to_str().and_then(|s| Some(PathBuf::from(s.trim().strip_prefix('"')?.strip_suffix('"')?)));
        self.server = self.server.map(|p| unquoted(&p).unwrap_or(p));
        self.ctx = self.ctx.clamp(MIN_CTX, MAX_CTX);
        self.temperature = if self.temperature.is_finite() { self.temperature.clamp(0.0, 2.0) } else { 0.2 };
        let mut recent: Vec<PathBuf> = Vec::new();
        for path in self.project.iter().chain(&self.recent) {
            if path.is_absolute() && !recent.contains(path) && recent.len() < MAX_RECENT {
                recent.push(path.clone());
            }
        }
        self.recent = recent;
        self
    }

    /// Check what differs from the settings in use. Something old that is gone by now must not
    /// keep the user from changing the theme.
    pub fn check(&self, old: &Self) -> Result<()> {
        if let Some(project) = self.project.as_ref().filter(|_| self.project != old.project) {
            project_dir(project)?;
        }
        if let Some(model) = self.model.as_ref().filter(|_| self.model != old.model) {
            model.check()?;
        }
        if let Some(server) = self.server.as_ref().filter(|_| self.server != old.server) {
            ensure!(server.is_absolute() && server.is_file(), "llama-server was not found at {}", server.display());
        }
        Ok(())
    }
}

impl Model {
    fn check(&self) -> Result<()> {
        match self {
            Model::File { file } => check_model(file),
            Model::Url { url, name } => {
                ensure!(name.chars().count() <= 200, "the model name is too long");
                if Client::new(url, None, false).is_err() {
                    bail!("the address must be of a server on this computer, such as http://127.0.0.1:8080");
                }
                Ok(())
            }
        }
    }
}

/// The real path of a project folder.
pub fn project_dir(path: &Path) -> Result<PathBuf> {
    ensure!(path.is_absolute(), "choose a project folder first");
    let real = path.canonicalize().ok().filter(|p| p.is_dir());
    real.with_context(|| format!("the project folder was not found: {}", path.display()))
}

/// Whether this can be a model for llama-server.
pub fn check_model(path: &Path) -> Result<()> {
    ensure!(path.is_absolute() && path.is_file(), "the model file was not found: {}", path.display());
    let arch = crate::models::architecture(path).context("this is not a GGUF model file")?;
    ensure!(crate::models::can_chat(&arch), "this file is a part or a helper of a model, not one to chat with");
    // The plan would only count the layers in the first file and overfill the GPU.
    ensure!(!crate::models::is_split(path), "models that are split into several files do not work yet");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::tests::gguf;
    use serde_json::json;

    #[test]
    fn settings_have_the_shape_of_the_contract() {
        assert_eq!(serde_json::to_value(Settings { temperature: 0.5, ..Settings::default() }).unwrap(), json!({
            "theme": "system", "project": null, "recent": [], "model": null, "ctx": 32768,
            "temperature": 0.5, "server": null, "auto_update": true}));
        let from = |v: Value| serde_json::from_value::<Settings>(json!({"model": v})).map(|s| s.model.unwrap());
        assert_eq!(from(json!({"file": "m.gguf"})).unwrap(), Model::File { file: "m.gguf".into() });
        assert_eq!(from(json!({"url": "u", "name": "n"})).unwrap(), Model::Url { url: "u".into(), name: "n".into() });
        assert!(from(json!({"name": "n"})).is_err());
    }

    #[test]
    fn saved_settings_come_back_and_a_damaged_file_does_not_stop_the_app() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("new/settings.json");
        assert_eq!(Settings::load(&file), Settings::default());
        let mine = Settings { theme: Theme::Dark, ctx: 8192, project: Some(dir.path().into()), ..Settings::default() }.tidy();
        mine.save(&file).unwrap();
        mine.save(&file).unwrap();
        assert_eq!(Settings::load(&file), mine);
        assert_eq!(std::fs::read_dir(file.parent().unwrap()).unwrap().count(), 1, "the temporary file is still there");

        // One bad value costs only itself.
        std::fs::write(&file, r#"{"theme": "dark", "ctx": "many", "model": 3, "auto_update": false, "later": 1}"#).unwrap();
        assert_eq!(Settings::load(&file), Settings { theme: Theme::Dark, auto_update: false, ..Settings::default() });
        for bad in ["", "{\"theme\": \"da", "[1]", "\u{0}\u{0}"] {
            std::fs::write(&file, bad).unwrap();
            assert_eq!(Settings::load(&file), Settings::default());
            assert_eq!(std::fs::read_to_string(file.with_extension("damaged.json")).unwrap(), bad);
        }
    }

    #[test]
    fn values_are_brought_into_range() {
        let dir = std::env::temp_dir();
        let many: Vec<PathBuf> = (0..30).map(|i| dir.join(i.to_string())).collect();
        let recent = [vec![dir.clone(), "relative".into()], many].concat();
        let s = Settings { ctx: 1, temperature: 9.0, project: Some(dir.join("7")), recent, ..Settings::default() }.tidy();
        assert_eq!((s.ctx, s.temperature, s.recent.len()), (MIN_CTX, 2.0, MAX_RECENT));
        assert_eq!(s.recent[..3], [dir.join("7"), dir.clone(), dir.join("0")]);
        assert_eq!(s.clone().tidy(), s);
        let server = |path: &str| Settings { server: Some(path.into()), ..Settings::default() }.tidy().server.unwrap();
        assert_eq!(server(" \"C:\\a b\\llama-server.exe\" "), Path::new("C:\\a b\\llama-server.exe"));
        assert_eq!(server("/opt/llama-server"), Path::new("/opt/llama-server"));
    }

    #[test]
    fn only_changed_values_are_checked() {
        let dir = tempfile::tempdir().unwrap();
        let (good, text) = (dir.path().join("good.gguf"), dir.path().join("text.gguf"));
        std::fs::write(&good, gguf("llama")).unwrap();
        std::fs::write(&text, "hello").unwrap();
        let with = |change: fn(&mut Settings, PathBuf), path: &Path| {
            let mut s = Settings::default();
            change(&mut s, path.to_owned());
            s
        };
        let project = |s: &mut Settings, p| s.project = Some(p);
        let model = |s: &mut Settings, p| s.model = Some(Model::File { file: p });
        let server = |s: &mut Settings, p| s.server = Some(p);
        let old = Settings::default();
        for ok in [with(project, dir.path()), with(model, &good), with(server, &text)] {
            ok.check(&old).unwrap();
        }
        let gone = dir.path().join("gone");
        for bad in [
            with(project, &gone), with(project, &good), with(project, Path::new(".")), with(model, &gone),
            with(model, &text), with(model, dir.path()), with(server, &gone), with(server, Path::new("Cargo.toml")),
        ] {
            assert!(bad.check(&old).is_err(), "{bad:?}");
            Settings { theme: Theme::Light, ..bad.clone() }.check(&bad).unwrap();
        }
        let url = |url: &str| Settings { model: Some(Model::Url { url: url.into(), name: "m".into() }), ..old.clone() }.check(&old);
        url("http://127.0.0.1:8080/v1").unwrap();
        for bad in ["http://example.com", "https://127.0.0.1", "http://127.0.0.1@example.com", "file:///c:/x", ""] {
            assert!(url(bad).is_err(), "{bad}");
        }
    }
}
