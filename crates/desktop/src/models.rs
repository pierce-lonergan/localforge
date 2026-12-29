//! Finds models that other programs have downloaded. It only looks in the folders that these
//! programs use and in the user's downloads, never through a whole drive.

use localforge::gguf::Gguf;
use localforge::plan::Shape;
use serde::Serialize;
use serde_json::Value;
use std::collections::HashSet;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

/// Most folders and files to look at below one place, in case a setting names a strange folder.
const MAX_ENTRIES: usize = 20_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Found {
    pub name: String,
    pub path: PathBuf,
    pub size: u64,
    pub source: &'static str,
}

/// The folders to look in. Some may not exist.
#[derive(Debug, Default)]
pub struct Places {
    /// Each with `manifests` and `blobs`.
    pub ollama: Vec<PathBuf>,
    pub lm_studio: Vec<PathBuf>,
    /// Each with one `models--...` folder per repository.
    pub hugging_face: Vec<PathBuf>,
    /// Where the browser puts files. Only the folder itself is searched.
    pub downloads: Option<PathBuf>,
}

impl Places {
    pub fn of_this_user() -> Self {
        let home = std::env::home_dir().filter(|h| h.is_absolute());
        let places = Self::new(home.as_deref(), |name| std::env::var_os(name).map(PathBuf::from).or_else(|| saved_variable(name)));
        // From the system, because the folder can be moved to another drive.
        Self { downloads: dirs::download_dir().filter(|d| d.is_absolute()), ..places }
    }

    fn new(home: Option<&Path>, var: impl Fn(&str) -> Option<PathBuf>) -> Self {
        let var = |name: &str| var(name).filter(|p| p.is_absolute());
        let at = |path: &str| home.map(|h| h.join(path));
        let lm_studio = [at(".lmstudio"), at(".cache/lm-studio")];
        let lm_studio = lm_studio.into_iter().flatten().flat_map(|dir| [moved_downloads(&dir), Some(dir.join("models"))]);
        let hub = |dir: PathBuf| dir.join("hub");
        Self {
            ollama: [var("OLLAMA_MODELS"), at(".ollama/models")].into_iter().flatten().collect(),
            lm_studio: lm_studio.flatten().collect(),
            hugging_face: [
                var("HF_HUB_CACHE"), var("HUGGINGFACE_HUB_CACHE"), var("HF_HOME").map(hub), at(".cache/huggingface/hub"),
            ].into_iter().flatten().collect(),
            downloads: None,
        }
    }
}

/// A variable that was set after this program's parent started.
#[cfg(windows)]
fn saved_variable(name: &str) -> Option<PathBuf> {
    use windows_registry::{CURRENT_USER, LOCAL_MACHINE};
    let read = |root: &windows_registry::Key, key: &str| root.open(key).and_then(|k| k.get_string(name)).ok();
    read(CURRENT_USER, "Environment")
        .or_else(|| read(LOCAL_MACHINE, r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment"))
        .map(PathBuf::from)
}

#[cfg(not(windows))]
fn saved_variable(_: &str) -> Option<PathBuf> {
    None
}

/// The folder for models that the user chose in LM Studio.
fn moved_downloads(dir: &Path) -> Option<PathBuf> {
    let settings: Value = serde_json::from_slice(&small_file(&dir.join("settings.json"))?).ok()?;
    settings["downloadsFolder"].as_str().map(PathBuf::from).filter(|p| p.is_absolute())
}

/// All models to chat with, by name. The same file is listed once.
pub fn find(places: &Places) -> Vec<Found> {
    let mut found: Vec<Found> = places.ollama.iter().flat_map(|d| ollama(d)).collect();
    found.extend(places.lm_studio.iter().flat_map(|d| gguf_files(d, 4, "LM Studio")));
    found.extend(places.hugging_face.iter().flat_map(|d| hugging_face(d)));
    found.extend(places.downloads.iter().flat_map(|d| gguf_files(d, 1, "Downloads")).filter(|m| is_whole(&m.path)));
    found.sort_by_cached_key(|m| (m.name.to_lowercase(), m.source));
    let mut seen = HashSet::new();
    found.retain(|m| m.path.canonicalize().is_ok_and(|real| seen.insert(real)));
    found
}

/// Ollama keeps a manifest per model, in the folders host, owner, model and tag. The weights
/// are in a file that is named after their hash.
fn ollama(dir: &Path) -> Vec<Found> {
    let manifests = dir.join("manifests");
    let model = |path: PathBuf| {
        let manifest: Value = serde_json::from_slice(&small_file(&path)?).ok()?;
        let layers = manifest["layers"].as_array()?;
        let weights = layers.iter().find(|l| l["mediaType"] == "application/vnd.ollama.image.model")?;
        let hash = weights["digest"].as_str()?.strip_prefix("sha256:")?;
        // Part of a path below, so nothing else may be in it.
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let name = ollama_name(path.strip_prefix(&manifests).ok()?)?;
        listed(name, dir.join("blobs").join(format!("sha256-{hash}")), "Ollama")
    };
    files(&manifests, 4).into_iter().filter_map(model).collect()
}

/// The name as `ollama list` shows it.
fn ollama_name(manifest: &Path) -> Option<String> {
    let parts: Vec<&str> = manifest.iter().map(|p| p.to_str()).collect::<Option<_>>()?;
    let [host, owner, model, tag] = parts[..] else { return None };
    Some(match (host, owner) {
        ("registry.ollama.ai", "library") => format!("{model}:{tag}"),
        ("registry.ollama.ai", _) => format!("{owner}/{model}:{tag}"),
        _ => format!("{host}/{owner}/{model}:{tag}"),
    })
}

/// A repository has a folder per version. Only the current one is listed.
fn hugging_face(dir: &Path) -> Vec<Found> {
    let mut found = Vec::new();
    for repo in entries(dir).filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("models--"))) {
        let versions = repo.join("snapshots");
        let current = small_file(&repo.join("refs/main")).and_then(|b| String::from_utf8(b).ok());
        let current = current.map(|c| c.trim().to_owned()).filter(|c| c.bytes().all(|b| b.is_ascii_alphanumeric()));
        let current = current.map(|c| versions.join(c)).filter(|p| p.is_dir());
        let newest = || entries(&versions).max_by_key(|p| p.metadata().and_then(|m| m.modified()).ok());
        found.extend(current.or_else(newest).into_iter().flat_map(|v| gguf_files(&v, 3, "Hugging Face")));
    }
    found
}

fn gguf_files(dir: &Path, depth: usize, source: &'static str) -> Vec<Found> {
    let is_model = |p: &PathBuf| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("gguf")) && !is_split(p);
    let model = |p: PathBuf| listed(p.file_stem()?.to_string_lossy().into_owned(), p, source);
    files(dir, depth).into_iter().filter(is_model).filter_map(model).collect()
}

/// Whether the agent could plan for this file. Some programs download under the final name, and
/// people also download models that make pictures or sound.
fn is_whole(path: &Path) -> bool {
    // aria2 gives a file its full size at once, and keeps a second one next to it until the end.
    let mut unfinished = path.as_os_str().to_owned();
    unfinished.push(".aria2");
    !Path::new(&unfinished).exists() && Gguf::open(path).and_then(|g| Shape::from_gguf(&g)).is_ok()
}

/// The model in this file, if it is one to chat with.
fn listed(name: String, path: PathBuf, source: &'static str) -> Option<Found> {
    let size = path.metadata().ok()?.len();
    let arch = architecture(&path)?;
    // The interface gets the path as text and sends it back.
    path.to_str()?;
    can_chat(&arch).then_some(Found { name, path, size, source })
}

/// The files in a folder and up to `depth` levels of folders in total. Links to folders are
/// not followed, because they could lead anywhere.
fn files(dir: &Path, depth: usize) -> Vec<PathBuf> {
    let (mut found, mut open, mut left) = (Vec::new(), vec![(dir.to_owned(), depth)], MAX_ENTRIES);
    while let Some((dir, depth)) = open.pop() {
        for path in entries(&dir) {
            left -= 1;
            if left == 0 {
                return found;
            }
            let Ok(kind) = path.symlink_metadata().map(|m| m.file_type()) else { continue };
            if kind.is_dir() {
                if depth > 1 {
                    open.push((path, depth - 1));
                }
            } else if path.is_file() {
                found.push(path);
            }
        }
    }
    found
}

fn entries(dir: &Path) -> impl Iterator<Item = PathBuf> + use<> {
    std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path())
}

/// A file that should have at most a few lines.
fn small_file(path: &Path) -> Option<Vec<u8>> {
    const MAX: u64 = 1 << 20;
    let mut bytes = Vec::new();
    let file = File::open(path).ok().filter(|f| f.metadata().is_ok_and(|m| m.is_file()))?;
    file.take(MAX + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= MAX).then_some(bytes)
}

/// The kind of model in a GGUF file. The format wants it to be the first value, so the start
/// of the file is enough. `Some("")` means that something else came first.
pub(crate) fn architecture(path: &Path) -> Option<String> {
    let mut start = Vec::new();
    File::open(path).ok()?.take(4096).read_to_end(&mut start).ok()?;
    // Magic, version, number of tensors and number of values.
    let rest = start.strip_prefix(b"GGUF")?.get(20..)?;
    let text = |b: &[u8]| -> Option<(String, usize)> {
        let len = usize::try_from(u64::from_le_bytes(b.get(..8)?.try_into().ok()?)).ok()?;
        let end = len.checked_add(8)?;
        Some((String::from_utf8(b.get(8..end)?.to_vec()).ok()?, end))
    };
    let value = || {
        let (key, end) = text(rest)?;
        let kind = rest.get(end..end + 4)?;
        (key == "general.architecture" && kind == 8u32.to_le_bytes()).then(|| text(&rest[end + 4..]))?
    };
    Some(value().map_or(String::new(), |(arch, _)| arch))
}

/// Embedding models and the vision part of a model have a file of their own.
pub(crate) fn can_chat(arch: &str) -> bool {
    !arch.contains("bert") && !matches!(arch, "clip" | "mmproj" | "t5encoder" | "gemma-embedding" | "imatrix")
}

/// One of several files of a model, named like `model-00001-of-00003.gguf`.
pub(crate) fn is_split(path: &Path) -> bool {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let mut parts = stem.rsplit('-');
    let number = |p: Option<&str>| p.filter(|p| p.len() == 5).and_then(|p| p.parse::<u32>().ok());
    let (count, of) = (number(parts.next()), parts.next());
    of == Some("of") && number(parts.next()).is_some() && count.is_some_and(|n| n > 1)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;

    /// The start of a model file of this kind.
    pub(crate) fn gguf(arch: &str) -> Vec<u8> {
        let mut b = b"GGUF".to_vec();
        b.extend(3u32.to_le_bytes());
        b.extend([0; 16]);
        for (text, kind) in [("general.architecture", Some(8u32)), (arch, None)] {
            b.extend((text.len() as u64).to_le_bytes());
            b.extend(text.as_bytes());
            b.extend(kind.map(u32::to_le_bytes).into_iter().flatten());
        }
        b
    }

    /// A whole model with two empty layers.
    fn whole(arch: &str) -> Vec<u8> {
        let text = |t: &str| [&(t.len() as u64).to_le_bytes(), t.as_bytes()].concat();
        let mut b = [&b"GGUF"[..], &3u32.to_le_bytes(), &2u64.to_le_bytes(), &3u64.to_le_bytes()].concat();
        b.extend([text("general.architecture"), 8u32.to_le_bytes().into(), text(arch)].concat());
        for (key, n) in [("block_count", 2u32), ("attention.head_count", 1)] {
            b.extend([text(&format!("{arch}.{key}")), 4u32.to_le_bytes().into(), n.to_le_bytes().into()].concat());
        }
        for (name, offset) in [("blk.0.x", 0u64), ("blk.1.x", 64)] {
            b.extend([text(name), 1u32.to_le_bytes().into(), 8u64.to_le_bytes().into(), vec![0; 4], offset.to_le_bytes().into()].concat());
        }
        b.resize(b.len().next_multiple_of(32) + 128, 0);
        b
    }

    fn put(path: PathBuf, content: impl AsRef<[u8]>) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    fn names(found: &[Found]) -> Vec<(&str, &str)> {
        found.iter().map(|m| (m.name.as_str(), m.source)).collect()
    }

    #[test]
    fn ollama_models_have_the_names_that_ollama_shows() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let add = |place: &str, n: u8, content: &[u8]| {
            let hash = format!("{n:064x}");
            let layers = json!({"layers": [
                {"mediaType": "application/vnd.ollama.image.license", "digest": "sha256:00", "size": 1},
                {"mediaType": "application/vnd.ollama.image.model", "digest": format!("sha256:{hash}"), "size": 5}]});
            put(root.join("manifests").join(place), layers.to_string());
            put(root.join("blobs").join(format!("sha256-{hash}")), content);
        };
        add("registry.ollama.ai/library/qwen/7b", 1, &gguf("qwen2"));
        add("registry.ollama.ai/someone/tuned/latest", 2, &gguf("llama"));
        add("hf.co/org/Repo-GGUF/Q4_K_M", 3, &gguf("llama"));
        // The same weights under a second name.
        add("registry.ollama.ai/library/zz-copy/latest", 1, &gguf("qwen2"));
        add("registry.ollama.ai/library/embed/latest", 4, &gguf("nomic-bert"));
        add("registry.ollama.ai/library/safe/latest", 5, b"no gguf");
        put(root.join("manifests/registry.ollama.ai/library/cloud/latest"), json!({"layers": []}).to_string());
        put(root.join("manifests/registry.ollama.ai/library/broken/latest"), "{");
        put(root.join("manifests/.DS_Store"), "x");
        let escape = json!({"layers": [{"mediaType": "application/vnd.ollama.image.model", "digest": "sha256:/../../secret"}]});
        put(root.join("manifests/registry.ollama.ai/library/escape/latest"), escape.to_string());
        put(root.join("secret"), gguf("llama"));

        let found = find(&Places { ollama: vec![root.into(), root.join("missing")], ..Places::default() });
        assert_eq!(names(&found), [("hf.co/org/Repo-GGUF:Q4_K_M", "Ollama"), ("qwen:7b", "Ollama"), ("someone/tuned:latest", "Ollama")]);
        assert_eq!(found[1].size, gguf("qwen2").len() as u64);
        assert!(found[1].path.is_file());
    }

    #[test]
    fn files_of_lm_studio_and_hugging_face_are_found() {
        let dir = tempfile::tempdir().unwrap();
        let (lm, hf) = (dir.path().join("lm"), dir.path().join("hf"));
        put(lm.join("org/repo/Coder-Q4_K_M.gguf"), gguf("llama"));
        put(lm.join("org/repo/mmproj-Coder.gguf"), gguf("clip"));
        put(lm.join("org/repo/Coder-Q8_0.gguf.part"), gguf("llama"));
        put(lm.join("org/repo/Big-00001-of-00002.gguf"), gguf("llama"));
        put(lm.join("a/b/c/d/Deep.gguf"), gguf("llama"));
        put(hf.join("models--org--One/refs/main"), "abc123\n");
        put(hf.join("models--org--One/snapshots/abc123/One-Q4.gguf"), gguf("llama"));
        put(hf.join("models--org--One/snapshots/0ld/One-Q2.gguf"), gguf("llama"));
        put(hf.join("models--org--Two/refs/main"), "../../../lm");
        put(hf.join("models--org--Two/snapshots/fff/sub/Two.GGUF"), gguf("llama"));
        put(hf.join("models--org--Two/snapshots/fff/model.safetensors"), "x");
        put(hf.join("datasets--org--Data/snapshots/fff/Data.gguf"), gguf("llama"));
        let found = find(&Places { lm_studio: vec![lm], hugging_face: vec![hf], ..Places::default() });
        assert_eq!(names(&found), [("Coder-Q4_K_M", "LM Studio"), ("One-Q4", "Hugging Face"), ("Two", "Hugging Face")]);
    }

    #[test]
    fn whole_models_in_the_downloads_are_found() {
        let dir = tempfile::tempdir().unwrap();
        let downloads = dir.path().join("Downloads");
        let model = whole("llama");
        put(downloads.join("Coder-Q4_K.gguf"), &model);
        put(downloads.join("Upper.GGUF"), &model);
        // Under way in Chrome or Edge, in Firefox, in aria2, and in a program that writes the
        // file from its start to its end.
        put(downloads.join("Chrome.gguf.crdownload"), &model);
        put(downloads.join("Unconfirmed 1.crdownload"), &model);
        put(downloads.join("Firefox.gguf"), "");
        put(downloads.join("Firefox.abc.gguf.part"), &model);
        put(downloads.join("Aria.gguf"), &model);
        put(downloads.join("Aria.gguf.aria2"), "x");
        put(downloads.join("Curl.gguf"), &model[..model.len() - 100]);
        // Not to chat with: other kinds, a part, a page saved under the name, a picture model.
        put(downloads.join("mmproj.gguf"), whole("clip"));
        put(downloads.join("embed.gguf"), whole("nomic-bert"));
        put(downloads.join("Big-00001-of-00002.gguf"), &model);
        put(downloads.join("page.gguf"), "<!doctype html>");
        put(downloads.join("flux.gguf"), gguf("flux"));
        put(downloads.join("notes.txt"), "x");
        // Only the folder itself.
        put(downloads.join("archive/Deep.gguf"), &model);
        std::fs::create_dir(downloads.join("folder.gguf")).unwrap();
        let places = Places { downloads: Some(downloads.clone()), ..Places::default() };
        assert_eq!(names(&find(&places)), [("Coder-Q4_K", "Downloads"), ("Upper", "Downloads")]);

        // LM Studio can use the same folder.
        let both = find(&Places { lm_studio: vec![downloads.clone()], ..places });
        assert_eq!(both.iter().filter(|m| m.name == "Coder-Q4_K").count(), 1);
        assert!(find(&Places { downloads: Some(dir.path().join("gone")), ..Places::default() }).is_empty());
    }

    #[test]
    fn folders_come_from_the_home_folder_and_the_environment() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let other = home.join("drive");
        put(home.join(".lmstudio/settings.json"), json!({"downloadsFolder": other}).to_string());
        let places = Places::new(Some(home), |name| match name {
            "OLLAMA_MODELS" => Some(other.join("ollama")),
            "HF_HOME" => Some("relative".into()),
            "HF_HUB_CACHE" => Some(other.join("hf")),
            _ => None,
        });
        assert_eq!(places.ollama, [other.join("ollama"), home.join(".ollama/models")]);
        assert_eq!(places.lm_studio, [other.clone(), home.join(".lmstudio/models"), home.join(".cache/lm-studio/models")]);
        assert_eq!(places.hugging_face, [other.join("hf"), home.join(".cache/huggingface/hub")]);
        assert!(find(&Places::new(None, |_| None)).is_empty());
        let downloads = Places::of_this_user().downloads;
        assert!(!cfg!(windows) || downloads.is_some_and(|d| d.is_absolute()));
    }

    #[test]
    fn odd_model_files_are_no_problem() {
        let dir = tempfile::tempdir().unwrap();
        let read = |bytes: &[u8]| {
            std::fs::write(dir.path().join("m"), bytes).unwrap();
            architecture(&dir.path().join("m"))
        };
        assert_eq!(read(&gguf("llama")).as_deref(), Some("llama"));
        assert_eq!(read(b"GGU"), None);
        assert_eq!(read(b"GGUF"), None);
        let mut long = gguf("llama");
        long[24..32].fill(0xff);
        assert_eq!(read(&long).as_deref(), Some(""));
        assert_eq!(read(&gguf("llama")[..60]).as_deref(), Some(""));
        for (name, split) in [("a-00002-of-00003.gguf", true), ("a-00001-of-00001.gguf", false), ("one-of-us.gguf", false), ("a.gguf", false)] {
            assert_eq!(is_split(Path::new(name)), split, "{name}");
        }
    }
}
