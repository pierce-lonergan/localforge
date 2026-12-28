//! Embedding interface plus a dependency-free fallback.

use crate::Result;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbedKind {
    Query,
    Document,
}

pub trait Embedder {
    /// Stable id saved with the store. Changing it means re-embedding.
    fn id(&self) -> &str;
    fn dims(&self) -> usize;
    /// Must return an L2-normalized vector of length `dims`.
    fn embed(&self, text: &str, kind: EmbedKind) -> Result<Vec<f32>>;
}

/// Feature-hashed words and character trigrams.
///
/// This matches shared spelling, not meaning. It exists so the engine runs with no
/// model loaded; use a real embedding model for semantic recall.
#[derive(Debug, Clone)]
pub struct HashEmbedder {
    dims: usize,
    id: String,
}

impl HashEmbedder {
    pub fn new(dims: usize) -> Self {
        assert!(dims > 0, "dims must be positive");
        Self { dims, id: format!("lexical-hash-v1-{dims}") }
    }

    fn add(&self, v: &mut [f32], feature: &str, weight: f32) {
        let h = blake3::hash(feature.as_bytes());
        let b = h.as_bytes();
        let slot = u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize % self.dims;
        v[slot] += if b[4] & 1 == 0 { weight } else { -weight };
    }
}

impl Embedder for HashEmbedder {
    fn id(&self) -> &str {
        &self.id
    }

    fn dims(&self) -> usize {
        self.dims
    }

    fn embed(&self, text: &str, kind: EmbedKind) -> Result<Vec<f32>> {
        let mut v = vec![0f32; self.dims];
        let lower = text.to_lowercase();
        for word in lower.split(|c: char| !c.is_alphanumeric()).filter(|w| w.len() > 1) {
            // Only the query side, so stored vectors stay valid and the id does not change.
            if kind == EmbedKind::Query && is_common(word) {
                continue;
            }
            self.add(&mut v, word, 1.0);
            let chars: Vec<char> = word.chars().collect();
            for tri in chars.windows(3) {
                self.add(&mut v, &format!("#{}", tri.iter().collect::<String>()), 0.35);
            }
        }
        normalize(&mut v);
        Ok(v)
    }
}

/// Words that say nothing about the topic. "not", "no" and "never" are left out on purpose.
pub(crate) fn is_common(word: &str) -> bool {
    const WORDS: &str = " a about after all also an and any are as at be because been before but by can \
        could did do does for from had has have how i if in into is it its just like me my now of on or our \
        out please should so some than that the their them then there these they this to us was we were what \
        when where which while who why will with would you your ";
    WORDS.contains(&format!(" {word} "))
}

/// Scale to unit length. A zero vector becomes the first basis vector so that every
/// stored embedding is valid input for the geometry code.
pub fn normalize(v: &mut [f32]) {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 1e-12 && norm.is_finite() {
        v.iter_mut().for_each(|x| *x /= norm);
    } else if let Some((first, rest)) = v.split_first_mut() {
        *first = 1.0;
        rest.fill(0.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::dot;

    #[test]
    fn related_text_scores_higher_and_vectors_are_unit() {
        let e = HashEmbedder::new(256);
        let q = e.embed("run the auth tests", EmbedKind::Query).unwrap();
        let near = e.embed("auth tests run with cargo test auth", EmbedKind::Document).unwrap();
        let far = e.embed("frontend uses tailwind colors", EmbedKind::Document).unwrap();
        assert!(dot(&q, &near) > dot(&q, &far) + 0.2);
        assert!((dot(&near, &near) - 1.0).abs() < 1e-5);
        let empty = e.embed("", EmbedKind::Query).unwrap();
        assert!((dot(&empty, &empty) - 1.0).abs() < 1e-6);
    }
}
