//! Convex-geometry helpers for deciding which memories are worth their tokens.
//!
//! * [`cone_distance`]: how far a vector is from the cone spanned by vectors already in
//!   context. Near zero means the new note is a blend of notes the model can already see.
//!   Recall compares words instead, because such a blend can still say something new.
//! * [`Probes`] and [`WidthState`]: a Monte Carlo estimate of the mean width of a set,
//!   used as a diversity score with diminishing returns.
//! * [`pack`]: budgeted selection that mixes relevance with that diversity score.

pub fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// Result of projecting a vector onto a cone.
#[derive(Debug, Clone)]
pub struct ConeFit {
    pub distance: f32,
    /// Non-negative weight per active vector.
    pub weights: Vec<f32>,
}

/// `min ||v - sum(a_i * s_i)||` over `a_i >= 0`, by coordinate descent on the Gram matrix.
///
/// Every iterate is feasible, so stopping early can only over-estimate the distance.
/// Solver error therefore keeps a memory; it never drops one.
pub fn cone_distance(v: &[f32], active: &[&[f32]]) -> ConeFit {
    let k = active.len();
    let vv = dot(v, v) as f64;
    let mut a = vec![0f64; k];
    if k == 0 {
        return ConeFit { distance: vv.sqrt() as f32, weights: vec![] };
    }
    let b: Vec<f64> = active.iter().map(|s| dot(s, v) as f64).collect();
    let mut gram = vec![0f64; k * k];
    for i in 0..k {
        for j in i..k {
            let g = dot(active[i], active[j]) as f64;
            gram[i * k + j] = g;
            gram[j * k + i] = g;
        }
    }
    for _ in 0..500 {
        let mut change = 0f64;
        for i in 0..k {
            let gii = gram[i * k + i];
            if gii <= 1e-12 {
                continue;
            }
            let others: f64 = (0..k).filter(|&j| j != i).map(|j| gram[i * k + j] * a[j]).sum();
            let next = ((b[i] - others) / gii).max(0.0);
            change = change.max((next - a[i]).abs());
            a[i] = next;
        }
        if change < 1e-7 {
            break;
        }
    }
    let mut r2 = vv;
    for i in 0..k {
        r2 -= 2.0 * a[i] * b[i];
        for j in 0..k {
            r2 += a[i] * a[j] * gram[i * k + j];
        }
    }
    ConeFit {
        distance: r2.max(0.0).sqrt() as f32,
        weights: a.into_iter().map(|x| x as f32).collect(),
    }
}

/// Fixed Gaussian directions, reproducible from a seed.
#[derive(Debug, Clone)]
pub struct Probes {
    dims: usize,
    rows: Vec<f32>,
}

impl Probes {
    pub fn new(count: usize, dims: usize, seed: u64) -> Self {
        let mut rng = SplitMix(seed);
        let rows = (0..count * dims).map(|_| rng.gaussian() as f32).collect();
        Self { dims, rows }
    }

    /// Project a vector on every probe. Cache this per atom.
    pub fn project(&self, v: &[f32]) -> Vec<f32> {
        self.rows.chunks_exact(self.dims).map(|g| dot(g, v)).collect()
    }
}

/// Running max and min per probe for a set of projected points.
#[derive(Debug, Clone)]
pub struct WidthState {
    max: Vec<f32>,
    min: Vec<f32>,
}

impl WidthState {
    pub fn anchored(projection: &[f32]) -> Self {
        Self { max: projection.to_vec(), min: projection.to_vec() }
    }

    /// Mean width, scaled so that a segment's width is its length.
    pub fn width(&self) -> f32 {
        scale(self.max.iter().zip(&self.min).map(|(h, l)| (h - l) as f64).sum(), self.max.len())
    }

    /// Extra width from adding a point, without adding it.
    pub fn gain(&self, p: &[f32]) -> f32 {
        let sum = p
            .iter()
            .zip(self.max.iter().zip(&self.min))
            .map(|(&x, (&h, &l))| ((x - h).max(0.0) + (l - x).max(0.0)) as f64)
            .sum();
        scale(sum, self.max.len())
    }

    pub fn add(&mut self, p: &[f32]) {
        for (i, &x) in p.iter().enumerate() {
            self.max[i] = self.max[i].max(x);
            self.min[i] = self.min[i].min(x);
        }
    }
}

fn scale(sum: f64, n: usize) -> f32 {
    ((std::f64::consts::PI / 2.0).sqrt() * sum / n.max(1) as f64) as f32
}

#[derive(Debug, Clone)]
pub struct PackItem<'a> {
    pub relevance: f32,
    pub tokens: usize,
    pub projection: &'a [f32],
}

/// Pick items under a token budget, maximizing
/// `lambda * relevance + (1 - lambda) * width gain`.
///
/// Compares greedy-by-density with the best single item and returns the better one.
/// For a monotone submodular objective that is within `(1 - 1/e) / 2` of optimal; plain
/// density greedy has no such bound. `admit` can veto an item given the picks so far,
/// and the bound does not cover vetoes.
pub fn pack(
    items: &[PackItem],
    anchor: &[f32],
    budget: usize,
    lambda: f32,
    mut admit: impl FnMut(&[usize], usize) -> bool,
) -> Vec<usize> {
    let value = |state: &WidthState, it: &PackItem| {
        lambda * it.relevance + (1.0 - lambda) * state.gain(it.projection)
    };
    let start = WidthState::anchored(anchor);
    let mut state = start.clone();
    let mut left: Vec<usize> = (0..items.len()).collect();
    let mut picked = Vec::new();
    let (mut used, mut total) = (0usize, 0f32);
    loop {
        left.retain(|&i| used + items[i].tokens <= budget);
        let density = |i: usize| value(&state, &items[i]) / items[i].tokens.max(1) as f32;
        let Some(pos) = (0..left.len())
            .max_by(|&a, &b| density(left[a]).total_cmp(&density(left[b])).then(b.cmp(&a)))
        else {
            break;
        };
        let i = left.remove(pos);
        if !admit(&picked, i) {
            continue;
        }
        total += value(&state, &items[i]);
        state.add(items[i].projection);
        used += items[i].tokens;
        picked.push(i);
    }
    let single = (0..items.len())
        .filter(|&i| items[i].tokens <= budget && admit(&[], i))
        .map(|i| (i, value(&start, &items[i])))
        .max_by(|a, b| a.1.total_cmp(&b.1).then(b.0.cmp(&a.0)));
    match single {
        Some((i, v)) if v > total => vec![i],
        _ => picked,
    }
}

pub(crate) struct SplitMix(pub u64);

impl SplitMix {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    pub fn uniform(&mut self) -> f64 {
        ((self.next() >> 11) as f64 + 0.5) / (1u64 << 53) as f64
    }

    pub fn gaussian(&mut self) -> f64 {
        (-2.0 * self.uniform().ln()).sqrt() * (std::f64::consts::TAU * self.uniform()).cos()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::embed::normalize;

    fn unit(rng: &mut SplitMix, d: usize) -> Vec<f32> {
        let mut v: Vec<f32> = (0..d).map(|_| rng.gaussian() as f32).collect();
        normalize(&mut v);
        v
    }

    fn blend(parts: &[&[f32]]) -> Vec<f32> {
        let mut v = vec![0f32; parts[0].len()];
        for p in parts {
            v.iter_mut().zip(*p).for_each(|(a, b)| *a += b);
        }
        normalize(&mut v);
        v
    }

    #[test]
    fn width_of_a_segment_is_its_length_and_triangle_is_half_perimeter() {
        let probes = Probes::new(200_000, 2, 7);
        let h = 3f32.sqrt() / 2.0;
        let mut s = WidthState::anchored(&probes.project(&[0.0, 0.0]));
        s.add(&probes.project(&[1.0, 0.0]));
        assert!((s.width() - 1.0).abs() < 0.01, "{}", s.width());
        s.add(&probes.project(&[0.5, h]));
        assert!((s.width() - 1.5).abs() < 0.01, "{}", s.width());
        // A point inside the hull adds nothing.
        assert!(s.gain(&probes.project(&[0.5, h / 3.0])) < 1e-6);
    }

    #[test]
    fn width_gain_has_diminishing_returns() {
        let mut rng = SplitMix(1);
        let probes = Probes::new(256, 32, 2);
        for _ in 0..200 {
            let pts: Vec<_> = (0..6).map(|_| probes.project(&unit(&mut rng, 32))).collect();
            let mut small = WidthState::anchored(&pts[0]);
            small.add(&pts[1]);
            let mut big = small.clone();
            pts[2..5].iter().for_each(|p| big.add(p));
            assert!(small.gain(&pts[5]) + 1e-6 >= big.gain(&pts[5]));
        }
    }

    /// Checks the design doc's claim on its own kind of synthetic data. It says nothing
    /// about real embeddings, where 0.32 still has to be calibrated.
    #[test]
    fn cone_gate_catches_blends_that_pairwise_cosine_misses() {
        let mut rng = SplitMix(3);
        let (mut pairwise_caught, mut novel_dropped) = (0, 0);
        for _ in 0..200 {
            let set: Vec<Vec<f32>> = (0..12).map(|_| unit(&mut rng, 24)).collect();
            let refs: Vec<&[f32]> = set.iter().map(Vec::as_slice).collect();
            for v in [blend(&refs[..2]), blend(&refs[..3])] {
                assert!(cone_distance(&v, &refs).distance < 0.05);
                pairwise_caught += refs.iter().any(|s| dot(s, &v) > 0.85) as usize;
            }
            novel_dropped += (cone_distance(&unit(&mut rng, 24), &refs).distance < 0.32) as usize;
        }
        assert!(pairwise_caught < 40, "pairwise caught {pairwise_caught} of 400");
        assert_eq!(novel_dropped, 0);
    }

    #[test]
    fn cone_handles_empty_duplicate_and_opposite_vectors() {
        let e = [1.0f32, 0.0];
        assert!((cone_distance(&e, &[]).distance - 1.0).abs() < 1e-6);
        assert!(cone_distance(&e, &[&e, &e, &e]).distance < 1e-3);
        // Weights must stay non-negative, so the opposite direction cannot explain v.
        assert!((cone_distance(&e, &[&[-1.0, 0.0]]).distance - 1.0).abs() < 1e-6);
    }

    #[test]
    fn pack_respects_budget_and_meets_its_bound_against_brute_force() {
        let mut rng = SplitMix(9);
        let probes = Probes::new(64, 8, 4);
        for _ in 0..60 {
            let anchor = probes.project(&unit(&mut rng, 8));
            let proj: Vec<_> = (0..9).map(|_| probes.project(&unit(&mut rng, 8))).collect();
            let items: Vec<PackItem> = proj
                .iter()
                .map(|p| PackItem {
                    relevance: rng.uniform() as f32,
                    tokens: 10 + (rng.next() % 90) as usize,
                    projection: p,
                })
                .collect();
            let score = |set: &[usize]| {
                let mut s = WidthState::anchored(&anchor);
                set.iter().for_each(|&i| s.add(&proj[i]));
                0.5 * set.iter().map(|&i| items[i].relevance).sum::<f32>() + 0.5 * s.width()
            };
            let cost = |set: &[usize]| set.iter().map(|&i| items[i].tokens).sum::<usize>();
            let best = (0u32..512)
                .map(|m| (0..9).filter(|i| m >> i & 1 == 1).collect::<Vec<_>>())
                .filter(|s| cost(s) <= 150)
                .map(|s| score(&s))
                .fold(0f32, f32::max);
            let got = pack(&items, &anchor, 150, 0.5, |_, _| true);
            assert!(cost(&got) <= 150);
            assert!(score(&got) >= 0.316 * best, "{} vs {best}", score(&got));
        }
    }

    #[test]
    fn a_large_best_item_beats_many_dense_crumbs() {
        let p = vec![0f32; 4];
        let it = |relevance, tokens| PackItem { relevance, tokens, projection: &p };
        let items = [it(0.02, 1), it(1.0, 100)];
        assert_eq!(pack(&items, &p, 100, 1.0, |_, _| true), vec![1]);
    }
}
