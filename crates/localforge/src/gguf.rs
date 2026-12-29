//! Reads the header of a GGUF file: metadata and tensor sizes, never the weights.
//! Model files are untrusted input, so every length is checked before it is used.

use anyhow::{Context, Result, bail, ensure};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufReader, Read, Seek};
use std::path::Path;

const MAX_STRING: u64 = 16 << 20;
const MAX_ITEMS: u64 = 4 << 20;
/// Bytes of the header to keep in memory. Real ones need well under a tenth of this, because
/// vocabularies are skipped. A file made to fill the memory would end the whole program.
const MAX_KEPT: u64 = 64 << 20;

#[derive(Debug, Clone, PartialEq)]
pub enum Meta {
    Int(u64),
    Str(String),
    Ints(Vec<u64>),
    /// Present, but not a kind the planner needs.
    Other,
}

#[derive(Debug)]
pub struct Gguf {
    pub arch: String,
    pub meta: BTreeMap<String, Meta>,
    /// Weight bytes per transformer block.
    pub block_bytes: Vec<u64>,
    /// Embeddings, output head and norms.
    pub other_bytes: u64,
    /// The part of it that `-ngl` moves to the GPU: the output head and its norm.
    pub head_bytes: u64,
    /// There is no head in the file, so the embeddings are used a second time.
    pub tied: bool,
}

impl Gguf {
    pub fn open(path: &Path) -> Result<Self> {
        let file = File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
        let len = file.metadata()?.len();
        parse(BufReader::with_capacity(1 << 20, file), len)
            .with_context(|| format!("cannot read {}", path.display()))
    }

    /// Integer stored under `<arch>.<key>`.
    pub fn int(&self, key: &str) -> Option<u64> {
        match self.meta.get(&format!("{}.{key}", self.arch))? {
            Meta::Int(n) => Some(*n),
            _ => None,
        }
    }

    /// A per-layer value, which GGUF stores either once or as an array.
    pub fn per_layer(&self, key: &str, layers: usize) -> Option<Vec<u64>> {
        match self.meta.get(&format!("{}.{key}", self.arch))? {
            Meta::Int(n) => Some(vec![*n; layers]),
            Meta::Ints(v) if v.len() == layers => Some(v.clone()),
            _ => None,
        }
    }
}

struct Input<R> {
    inner: R,
    len: u64,
    kept: u64,
}

impl<R: Read + Seek> Input<R> {
    fn bytes<const N: usize>(&mut self) -> Result<[u8; N]> {
        let mut b = [0u8; N];
        self.inner.read_exact(&mut b)?;
        Ok(b)
    }

    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.bytes()?))
    }

    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.bytes()?))
    }

    fn keep(&mut self, bytes: u64) -> Result<()> {
        self.kept += bytes;
        ensure!(self.kept <= MAX_KEPT, "the header is too large to be plausible");
        Ok(())
    }

    fn string(&mut self) -> Result<String> {
        let n = self.u64()?;
        ensure!(n <= MAX_STRING && n <= self.len, "string length {n} is not plausible");
        // Also counts what an entry takes without its text.
        self.keep(n + 64)?;
        let mut b = vec![0u8; n as usize];
        self.inner.read_exact(&mut b)?;
        Ok(String::from_utf8_lossy(&b).into_owned())
    }

    fn skip(&mut self, n: u64) -> Result<()> {
        let end = self.inner.stream_position()?.checked_add(n).context("length overflow")?;
        ensure!(end <= self.len, "value runs past the end of the file");
        // Unlike `seek`, this keeps the read buffer. Vocabularies need it once per token.
        self.inner.seek_relative(n.try_into()?)?;
        Ok(())
    }

    fn int(&mut self, ty: u32) -> Result<Option<u64>> {
        Ok(Some(match ty {
            0 | 7 => self.bytes::<1>()?[0] as u64,
            1 => i8::from_le_bytes(self.bytes()?).max(0) as u64,
            2 => u16::from_le_bytes(self.bytes()?) as u64,
            3 => i16::from_le_bytes(self.bytes()?).max(0) as u64,
            4 => self.u32()? as u64,
            5 => i32::from_le_bytes(self.bytes()?).max(0) as u64,
            10 => self.u64()?,
            11 => i64::from_le_bytes(self.bytes()?).max(0) as u64,
            _ => return Ok(None),
        }))
    }

    fn value(&mut self, ty: u32) -> Result<Meta> {
        if let Some(n) = self.int(ty)? {
            return Ok(Meta::Int(n));
        }
        match ty {
            6 => self.skip(4)?,
            12 => self.skip(8)?,
            8 => return Ok(Meta::Str(self.string()?)),
            9 => {
                let item = self.u32()?;
                let n = self.u64()?;
                ensure!(n <= MAX_ITEMS, "array of {n} items is not plausible");
                match item {
                    // Per-layer settings are short; token tables are long and not needed.
                    0..=5 | 7 | 10 | 11 if n <= 4096 => {
                        self.keep(n * 8)?;
                        let mut v = Vec::with_capacity(n as usize);
                        for _ in 0..n {
                            v.extend(self.int(item)?);
                        }
                        return Ok(Meta::Ints(v));
                    }
                    0 | 1 | 7 => self.skip(n)?,
                    2 | 3 => self.skip(n * 2)?,
                    4..=6 => self.skip(n * 4)?,
                    10..=12 => self.skip(n * 8)?,
                    8 => {
                        for _ in 0..n {
                            let len = self.u64()?;
                            self.skip(len)?;
                        }
                    }
                    other => bail!("unsupported array item type {other}"),
                }
            }
            other => bail!("unsupported value type {other}"),
        }
        Ok(Meta::Other)
    }
}

fn parse(inner: impl Read + Seek, len: u64) -> Result<Gguf> {
    let mut r = Input { inner, len, kept: 0 };
    ensure!(&r.bytes::<4>()? == b"GGUF", "not a GGUF file");
    let version = r.u32()?;
    ensure!((2..=3).contains(&version), "GGUF version {version} is not supported");
    let (tensors, pairs) = (r.u64()?, r.u64()?);
    ensure!(tensors <= MAX_ITEMS && pairs <= MAX_ITEMS, "header counts are not plausible");

    let mut meta = BTreeMap::new();
    for _ in 0..pairs {
        let key = r.string()?;
        let ty = r.u32()?;
        let value = r.value(ty).with_context(|| format!("in metadata key '{key}'"))?;
        meta.insert(key, value);
    }
    let int = |k: &str| match meta.get(k) {
        Some(Meta::Int(n)) => Some(*n),
        _ => None,
    };
    ensure!(int("split.count").unwrap_or(1) <= 1, "split GGUF files are not supported yet");
    let align = int("general.alignment").unwrap_or(32);
    ensure!(align.is_power_of_two() && align <= 1 << 20, "bad alignment {align}");
    let arch = match meta.get("general.architecture") {
        Some(Meta::Str(s)) => s.clone(),
        _ => bail!("the file does not name its architecture"),
    };

    let mut infos = Vec::new();
    for _ in 0..tensors {
        let name = r.string()?;
        let dims = r.u32()?;
        ensure!(dims <= 8, "tensor '{name}' has {dims} dimensions");
        r.skip(dims as u64 * 8 + 4)?;
        infos.push((r.u64()?, name));
    }
    let data = r.inner.stream_position()?.next_multiple_of(align);
    let data_len = len.checked_sub(data).context("the file ends before its tensor data")?;
    infos.sort();

    let mut block_bytes = Vec::new();
    let (mut other_bytes, mut head_bytes) = (0, 0);
    // Without its own head, a model gets a second copy of the embeddings as its head.
    let tied = !infos.iter().any(|(_, name)| name == "output.weight");
    for (i, (offset, name)) in infos.iter().enumerate() {
        let end = infos.get(i + 1).map_or(data_len, |next| next.0);
        ensure!(end <= data_len && *offset <= end, "tensor '{name}' lies outside the file");
        let size = end - offset;
        let block = name
            .strip_prefix("blk.")
            .and_then(|s| s.split('.').next())
            .and_then(|s| s.parse::<usize>().ok());
        match block {
            Some(b) => {
                ensure!(b < 4096, "block number {b} is not plausible");
                if block_bytes.len() <= b {
                    block_bytes.resize(b + 1, 0);
                }
                block_bytes[b] += size;
            }
            None => {
                other_bytes += size;
                if name.starts_with("output") || (tied && name == "token_embd.weight") {
                    head_bytes += size;
                }
            }
        }
    }
    Ok(Gguf { arch, meta, block_bytes, other_bytes, head_bytes, tied })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::{Cursor, SeekFrom};

    fn s(out: &mut Vec<u8>, text: &str) {
        out.extend((text.len() as u64).to_le_bytes());
        out.extend(text.as_bytes());
    }

    pub(crate) fn sample() -> Vec<u8> {
        let mut b = b"GGUF".to_vec();
        b.extend(3u32.to_le_bytes());
        b.extend(3u64.to_le_bytes());
        b.extend(4u64.to_le_bytes());
        s(&mut b, "general.architecture");
        b.extend(8u32.to_le_bytes());
        s(&mut b, "toy");
        s(&mut b, "toy.block_count");
        b.extend(4u32.to_le_bytes());
        b.extend(2u32.to_le_bytes());
        s(&mut b, "toy.attention.head_count_kv");
        b.extend(9u32.to_le_bytes());
        b.extend(5u32.to_le_bytes());
        b.extend(2u64.to_le_bytes());
        b.extend(4i32.to_le_bytes());
        b.extend(8i32.to_le_bytes());
        s(&mut b, "tokenizer.ggml.tokens");
        b.extend(9u32.to_le_bytes());
        b.extend(8u32.to_le_bytes());
        b.extend(2u64.to_le_bytes());
        s(&mut b, "a");
        s(&mut b, "bc");
        for (name, offset) in [("token_embd.weight", 0u64), ("blk.0.x", 64), ("blk.1.x", 96)] {
            s(&mut b, name);
            b.extend(1u32.to_le_bytes());
            b.extend(8u64.to_le_bytes());
            b.extend(0u32.to_le_bytes());
            b.extend(offset.to_le_bytes());
        }
        b.resize(b.len().next_multiple_of(32) + 160, 0);
        b
    }

    fn read(b: Vec<u8>) -> Result<Gguf> {
        let len = b.len() as u64;
        parse(Cursor::new(b), len)
    }

    #[test]
    fn reads_metadata_and_tensor_sizes() {
        let g = read(sample()).unwrap();
        assert_eq!((g.arch.as_str(), g.int("block_count")), ("toy", Some(2)));
        assert_eq!(g.per_layer("attention.head_count_kv", 2), Some(vec![4, 8]));
        assert_eq!((g.other_bytes, g.block_bytes), (64, vec![32, 64]));
    }

    #[test]
    fn the_output_head_is_its_own_tensor_or_the_embeddings() {
        assert_eq!(read(sample()).unwrap().head_bytes, 64);
        let (mut old, mut new) = (vec![], vec![]);
        s(&mut old, "blk.0.x");
        s(&mut new, "output.weight");
        let b = sample();
        let at = b.windows(old.len()).position(|w| w == old).unwrap();
        let g = read([&b[..at], &new, &b[at + old.len()..]].concat()).unwrap();
        assert_eq!((g.other_bytes, g.head_bytes), (96, 32));
    }

    #[test]
    fn damaged_files_give_errors_not_panics() {
        let good = sample();
        for cut in 0..good.len() - 160 {
            assert!(read(good[..cut].to_vec()).is_err(), "accepted a file cut at {cut}");
        }
        // Flip every header byte to a hostile value. Any result is fine except a panic.
        for i in 0..good.len() - 160 {
            for v in [0u8, 0x7f, 0xff] {
                let mut b = good.clone();
                b[i] = v;
                let _ = read(b);
            }
        }
    }

    #[test]
    fn a_header_that_would_fill_the_memory_is_refused() {
        let header = |pairs: u64| {
            let mut b = b"GGUF".to_vec();
            b.extend(3u32.to_le_bytes());
            b.extend(0u64.to_le_bytes());
            b.extend(pairs.to_le_bytes());
            s(&mut b, "general.architecture");
            b.extend(8u32.to_le_bytes());
            s(&mut b, "toy");
            b
        };
        // 80 long texts, and small numbers that take eight times the space in memory.
        let mut texts = header(81);
        let mut numbers = header(3001);
        for i in 0..80 {
            s(&mut texts, &format!("k{i}"));
            texts.extend(8u32.to_le_bytes());
            s(&mut texts, &"x".repeat(1 << 20));
        }
        for i in 0..3000 {
            s(&mut numbers, &format!("k{i}"));
            numbers.extend(9u32.to_le_bytes());
            numbers.extend(0u32.to_le_bytes());
            numbers.extend(4096u64.to_le_bytes());
            numbers.extend([1; 4096]);
        }
        for b in [texts, numbers] {
            let error = format!("{:#}", read(b).unwrap_err());
            assert!(error.contains("too large"), "{error}");
        }
    }

    struct Counting(Cursor<Vec<u8>>, std::rc::Rc<std::cell::Cell<u64>>);

    impl Read for Counting {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.0.read(buf)?;
            self.1.set(self.1.get() + n as u64);
            Ok(n)
        }
    }

    impl Seek for Counting {
        fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
            self.0.seek(to)
        }
    }

    #[test]
    fn a_long_vocabulary_is_read_only_once() {
        let mut b = b"GGUF".to_vec();
        b.extend(3u32.to_le_bytes());
        b.extend(0u64.to_le_bytes());
        b.extend(2u64.to_le_bytes());
        s(&mut b, "general.architecture");
        b.extend(8u32.to_le_bytes());
        s(&mut b, "toy");
        s(&mut b, "tokenizer.ggml.tokens");
        b.extend(9u32.to_le_bytes());
        b.extend(8u32.to_le_bytes());
        b.extend(2000u64.to_le_bytes());
        for i in 0..2000 {
            s(&mut b, &format!("token{i}"));
        }
        b.resize(b.len().next_multiple_of(32), 0);
        let len = b.len() as u64;
        let read = std::rc::Rc::new(std::cell::Cell::new(0));
        parse(BufReader::with_capacity(1 << 20, Counting(Cursor::new(b), read.clone())), len).unwrap();
        assert!(read.get() <= 2 * len, "read {} bytes from a {len}-byte file", read.get());
    }
}
