//! Works out how much of a model fits on the GPU and which server flags to use.

use crate::gguf::Gguf;
use anyhow::{Context, Result, ensure};

const MIB: u64 = 1 << 20;
/// Allowance for the server's compute buffers.
const COMPUTE: u64 = 700 * MIB;
/// Left free so the desktop does not push the model out of VRAM.
const HEADROOM: u64 = 512 * MIB;

/// A model the project has looked into. Numbers come from the publishers' pages.
#[derive(Debug)]
pub struct Known {
    pub name: &'static str,
    pub license: &'static str,
    pub download: &'static str,
    pub engine: &'static str,
    pub note: &'static str,
}

pub const KNOWN: &[Known] = &[
    Known {
        name: "muse-glimmer-1.5",
        license: "Apache-2.0",
        download: "15.7 GB (hf.co/meta-models/Muse-Glimmer-1.5-30B-GGUF, Q4_K)",
        engine: "llama-server",
        note: "Default target. 30B dense, so a 12 GB card has to keep some layers on the CPU.",
    },
    Known {
        name: "edge0-145b",
        license: "Edge0 Community 1.0 + Qwen Community 1.0",
        download: "106 GB (hf.co/Edge0/Edge0-145B-q3k)",
        engine: "edge0-infer, used through --url http://127.0.0.1:8000",
        note: "Optional. Both licenses require separate permission for a commercial coding assistant.",
    },
];

#[derive(Debug, Clone)]
pub struct Shape {
    pub block_bytes: Vec<u64>,
    pub other_bytes: u64,
    /// Output head and its norm, which go to the GPU before any layer.
    pub head_bytes: u64,
    /// The head is a second copy of the embeddings, not a tensor of its own.
    pub tied: bool,
    /// KV cache bytes per token for each layer, at q8_0.
    pub kv_per_token: Vec<f64>,
    /// `(window, n)`: every n-th layer sees everything, the others only `window` tokens.
    pub sliding: Option<(u64, usize)>,
    /// The cache cannot be rewound freely, so the server needs checkpoints.
    pub needs_checkpoints: bool,
    pub max_ctx: u64,
}

const Q8_BYTES: f64 = 34.0 / 32.0;

impl Shape {
    pub fn from_gguf(g: &Gguf) -> Result<Self> {
        let layers = g.int("block_count").context("no block_count in the model")? as usize;
        ensure!(layers > 0 && g.block_bytes.len() >= layers, "layer count does not match tensors");
        let heads = g
            .per_layer("attention.head_count", layers)
            .context("no attention.head_count in the model")?;
        let kv = g.per_layer("attention.head_count_kv", layers).unwrap_or_else(|| heads.clone());
        let width = g.int("embedding_length").unwrap_or(0);
        let default = width / heads.iter().copied().max().unwrap_or(1).max(1);
        let k = g.int("attention.key_length").unwrap_or(default);
        let v = g.int("attention.value_length").unwrap_or(default);
        ensure!(
            heads.iter().chain(&kv).chain([&k, &v]).all(|&n| n <= 1 << 16),
            "the attention sizes in the model are not plausible"
        );
        Ok(Self {
            block_bytes: g.block_bytes.clone(),
            other_bytes: g.other_bytes,
            head_bytes: g.head_bytes,
            tied: g.tied,
            kv_per_token: (0..g.block_bytes.len())
                .map(|i| kv.get(i).map_or(0.0, |h| (h * (k + v)) as f64 * Q8_BYTES))
                .collect(),
            // The header does not say which layers are windowed, so count them all in full.
            sliding: None,
            needs_checkpoints: g.int("attention.sliding_window").unwrap_or(0) > 0
                || g.meta.keys().any(|k| k.contains(".ssm.") || k.contains("recurrent")),
            max_ctx: g.int("context_length").filter(|&n| n > 0).unwrap_or(u64::MAX),
        })
    }

    /// Shape of Muse Glimmer 1.5 30B Q4_K from its model card, for planning before the
    /// download. The split between layers and embeddings is an estimate.
    pub fn muse_glimmer() -> Self {
        let (file, other, layers) = (15_700_000_000u64, 1_300_000_000u64, 52usize);
        Self {
            block_bytes: vec![(file - other) / layers as u64; layers],
            other_bytes: other,
            head_bytes: other,
            tied: true,
            kv_per_token: vec![2.0 * 256.0 * Q8_BYTES; layers],
            sliding: Some((2048, 4)),
            needs_checkpoints: true,
            max_ctx: 1 << 20,
        }
    }

    fn kv_bytes(&self, layer: usize, ctx: u64) -> u64 {
        let cells = match self.sliding {
            Some((window, every)) if !(layer + 1).is_multiple_of(every) => ctx.min(window + 512),
            _ => ctx,
        };
        (self.kv_per_token[layer] * cells as f64) as u64
    }
}

#[derive(Debug, Clone)]
pub struct Plan {
    pub ctx: u64,
    pub layers: usize,
    /// Value for `-ngl`. The output head goes first and counts as one.
    pub gpu_layers: usize,
    pub vram: u64,
    pub cpu_weights: u64,
    pub kv: u64,
    pub needs_checkpoints: bool,
}

impl Plan {
    pub fn new(shape: &Shape, free_vram: u64, ctx: u64) -> Self {
        let ctx = ctx.min(shape.max_ctx);
        let layers = shape.block_bytes.len();
        let budget = free_vram.saturating_sub(COMPUTE + HEADROOM);
        let cost = |i: usize| shape.block_bytes[i].saturating_add(shape.kv_bytes(i, ctx));
        // llama.cpp counts the output head as the last layer, so `-ngl N` is the head and
        // the last N-1 layers.
        let (mut used, mut on_gpu) = (0u64, 0usize);
        if shape.head_bytes <= budget {
            used = shape.head_bytes;
            on_gpu = 1;
            while on_gpu <= layers && used.saturating_add(cost(layers - on_gpu)) <= budget {
                used += cost(layers - on_gpu);
                on_gpu += 1;
            }
        }
        let blocks_on_cpu: u64 = shape.block_bytes[..layers - on_gpu.saturating_sub(1)].iter().sum();
        let head_moved = if on_gpu > 0 && !shape.tied { shape.head_bytes } else { 0 };
        Self {
            ctx,
            layers,
            gpu_layers: on_gpu,
            vram: if on_gpu > 0 { used + COMPUTE } else { 0 },
            // The input embeddings stay in RAM whatever `-ngl` says.
            cpu_weights: blocks_on_cpu + shape.other_bytes.saturating_sub(head_moved),
            kv: (0..layers).fold(0, |n, i| shape.kv_bytes(i, ctx).saturating_add(n)),
            needs_checkpoints: shape.needs_checkpoints,
        }
    }

    /// Flags for llama-server. The context size is always explicit, because the server
    /// otherwise shrinks it to fit and long sessions fail later in confusing ways.
    pub fn args(&self) -> Vec<String> {
        let mut a: Vec<String> = [
            "-ngl", &self.gpu_layers.to_string(),
            "-c", &self.ctx.to_string(),
            "-np", "1",
            "-fit", "off",
            "-fa", "on",
            "-ctk", "q8_0",
            "-ctv", "q8_0",
            "--jinja",
            "--no-webui",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        if self.needs_checkpoints {
            a.extend(
                ["--ctx-checkpoints", "48", "--checkpoint-min-step", "2048"].map(String::from),
            );
        }
        a
    }
}

#[derive(Debug, Clone)]
pub struct Gpu {
    pub name: String,
    pub total: u64,
    pub free: u64,
}

/// The NVIDIA GPU with the most free memory, if there is one.
pub fn gpu() -> Option<Gpu> {
    let out = crate::process::command(crate::server::on_path("nvidia-smi")?)
        .args(["--query-gpu=name,memory.total,memory.free", "--format=csv,noheader,nounits"])
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    parse_gpus(&String::from_utf8_lossy(&out.stdout)).into_iter().max_by_key(|g| g.free)
}

fn parse_gpus(csv: &str) -> Vec<Gpu> {
    csv.lines()
        .filter_map(|l| {
            let mut f = l.rsplitn(3, ',').map(str::trim);
            let free = f.next()?.parse::<u64>().ok()? * MIB;
            let total = f.next()?.parse::<u64>().ok()? * MIB;
            Some(Gpu { name: f.next()?.to_owned(), total, free })
        })
        .collect()
}

pub fn gib(bytes: u64) -> String {
    format!("{:.1} GiB", bytes as f64 / (1u64 << 30) as f64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    const GIB: u64 = 1 << 30;

    #[test]
    fn muse_splits_on_12_gb_and_fits_on_24_gb() {
        let s = Shape::muse_glimmer();
        let small = Plan::new(&s, 10 * GIB, 32_768);
        // docs/MODELS.md gives these numbers. The output head counts as one more layer.
        assert_eq!((small.gpu_layers - 1, gib(small.cpu_weights).as_str()), (28, "7.4 GiB"));
        assert!(small.vram <= 10 * GIB);
        let big = Plan::new(&s, 23 * GIB, 32_768);
        assert_eq!((big.gpu_layers, big.cpu_weights), (53, s.other_bytes));
        let none = Plan::new(&s, 0, 32_768);
        assert_eq!((none.gpu_layers, none.vram), (0, 0));
    }

    /// Meta's docs give about 14 GB of full-precision cache for the whole 1M window.
    #[test]
    fn muse_cache_size_matches_the_published_figure() {
        let q8 = Plan::new(&Shape::muse_glimmer(), 0, 1 << 20).kv as f64;
        let bf16 = q8 / Q8_BYTES * 2.0;
        assert!((13.5e9..14.6e9).contains(&bf16), "{bf16:.3e}");
    }

    #[test]
    fn flags_pin_the_context_and_add_checkpoints_only_when_needed() {
        let mut s = Shape::muse_glimmer();
        let with = Plan::new(&s, 0, 32_768).args().join(" ");
        assert!(with.contains("-c 32768") && with.contains("--checkpoint-min-step 2048"));
        s.needs_checkpoints = false;
        assert!(!Plan::new(&s, 0, 32_768).args().join(" ").contains("checkpoint"));
    }

    #[test]
    fn parses_gpu_list_and_ignores_noise() {
        let g = parse_gpus("NVIDIA GeForce RTX 5070, 12227, 10340\nN/A\n");
        assert_eq!(g.len(), 1);
        assert_eq!((g[0].name.as_str(), g[0].free), ("NVIDIA GeForce RTX 5070", 10340 * MIB));
    }

    #[test]
    #[ignore = "started by the_current_folder_is_not_searched_for_nvidia_smi"]
    fn print_gpu() {
        println!("GPU={:?}", gpu().map(|g| g.name));
    }

    /// On Windows this needs a machine with nvidia-smi to fail, because a script cannot
    /// stand in for it there.
    #[test]
    fn the_current_folder_is_not_searched_for_nvidia_smi() {
        let (repo, empty) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let planted = repo.path().join("nvidia-smi");
            std::fs::write(&planted, "#!/bin/sh\necho 'Planted, 9000, 8000'\n").unwrap();
            std::fs::set_permissions(&planted, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        for entry in ["", "."] {
            let path = std::env::join_paths([empty.path().as_os_str(), std::ffi::OsStr::new(entry)]).unwrap();
            let out = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "plan::tests::print_gpu", "--ignored", "--nocapture"])
                .current_dir(repo.path())
                .env("PATH", path)
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&out.stdout);
            assert!(text.contains("GPU=None"), "PATH entry {entry:?}: {text}");
        }
    }

    /// llama.cpp counts the output head as the last layer, so `-ngl N` means the head plus
    /// the last N-1 layers (`i_gpu_start` and `dev_output` in llama-model.cpp).
    #[test]
    fn no_split_uses_more_memory_than_there_is() {
        let s = Shape::muse_glimmer();
        let n = s.block_bytes.len();
        for tenth in 0..240 {
            let free = tenth * GIB / 10;
            let p = Plan::new(&s, free, 32_768);
            if p.gpu_layers == 0 {
                continue;
            }
            let layers = (n + 1 - p.gpu_layers..n).map(|i| s.block_bytes[i] + s.kv_bytes(i, p.ctx));
            let real = COMPUTE + s.other_bytes + layers.sum::<u64>();
            assert!(real <= p.vram, "-ngl {}: plans {}, uses {}", p.gpu_layers, gib(p.vram), gib(real));
            assert!(real + HEADROOM <= free, "-ngl {} with {} free uses {}", p.gpu_layers, gib(free), gib(real));
        }
    }

    #[test]
    fn hostile_header_values_are_refused_or_ignored() {
        use crate::gguf::Meta;
        let shape = |heads: u64, key: u64, ctx: u64| {
            let meta = [("t.block_count", 2), ("t.attention.head_count", heads), ("t.attention.key_length", key), ("t.context_length", ctx)];
            Shape::from_gguf(&Gguf {
                arch: "t".into(),
                meta: meta.map(|(k, v)| (k.to_string(), Meta::Int(v))).into(),
                block_bytes: vec![32, 32],
                other_bytes: 0,
                head_bytes: 0,
                tied: true,
            })
        };
        for (heads, key) in [(1 << 40, 1 << 40), (1 << 32, 1 << 31), (8, u64::MAX)] {
            assert!(shape(heads, key, 4096).is_err(), "accepted {heads} heads of {key}");
        }
        assert_eq!(Plan::new(&shape(8, 128, 0).unwrap(), 8 * GIB, 32_768).ctx, 32_768);
        assert_eq!(Plan::new(&shape(8, 128, 4096).unwrap(), 8 * GIB, 32_768).ctx, 4096);
    }
}
