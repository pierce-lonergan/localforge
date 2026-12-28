//! Each test pins a rule that the unit tests do not cover.

use localforge_memory::context::*;
use localforge_memory::embed::{EmbedKind, Embedder, HashEmbedder, normalize};
use localforge_memory::geometry::*;
use localforge_memory::prefix::{self, PrefixInput, ToolSpec};
use localforge_memory::recall::*;
use localforge_memory::scrub::scrub;
use localforge_memory::store::*;
use serde_json::json;

/// One step: a 4-token call and a tool result of exactly `tokens` tokens.
fn step(ctx: &mut WorkingContext, n: i64, tokens: usize) {
    ctx.push(Message::new(n * 2, Role::Assistant, ""));
    let mut m = Message::new(n * 2 + 1, Role::Tool, format!("{n:07}").repeat((tokens - 4) / 2));
    (m.tool, m.target) = (Some("read_file".into()), Some(format!("f{n}")));
    ctx.push(m);
}

/// Step and reason of every sweep, with 1000-token outputs after a first message.
fn sweeps(n_ctx: usize, prefix: usize, first: usize, steps: i64) -> Vec<(i64, SweepReason)> {
    let mut ctx = WorkingContext::new(prefix, SweepPolicy::for_window(n_ctx));
    ctx.push(Message::new(0, Role::User, "x".repeat((first - 4) / 2 * 7)));
    let mut out = Vec::new();
    for n in 1..=steps {
        step(&mut ctx, n, 1000);
        if let Some(r) = ctx.maybe_sweep() {
            // Everything after the first folded output has to be processed again.
            let kept = prefix + first + (r.folded[0] as usize / 2) * 4;
            let stubs = ctx.messages().filter(|m| m.content.starts_with("[FOLDED") && m.turn < r.folded[0]);
            let stubs: usize = stubs.map(|m| localforge_memory::estimate_tokens(&m.content) + 4).sum();
            assert_eq!(r.tokens_to_reprocess, ctx.tokens() - kept - stubs);
            out.push((n, r.reason));
        }
    }
    out
}

#[test]
fn rent_and_pressure_fire_on_the_right_step() {
    use SweepReason::*;
    // After n steps, n - 6 outputs are dead, so the rent is 40 (n - 6)(n - 5). It passes the
    // live tail of 6000 + 4 (n - 1) at step 18, then starts again from zero.
    assert_eq!(sweeps(65_536, 1000, 4, 42), [(18, Rent), (30, Rent), (42, Rent)]);
    // Far over the watermark, a sweep still waits for 4000 dead tokens.
    assert_eq!(sweeps(65_536, 1000, 34_000, 10), [(10, Pressure)]);
    // The prefix counts: 1000 + 20000 + 12 * 1004 is the first total above 32768.
    assert_eq!(sweeps(65_536, 1000, 20_000, 12), [(12, Pressure)]);
    // A bigger window does not raise the watermark, a smaller one lowers it.
    assert_eq!(sweeps(262_144, 1000, 20_000, 12), [(12, Pressure)]);
    assert_eq!(sweeps(16_384, 1000, 4, 12), [(12, Pressure)]);
}

#[test]
fn a_little_dead_text_is_never_worth_a_sweep() {
    let mut ctx = WorkingContext::new(1000, SweepPolicy::for_window(65_536));
    (1..4).for_each(|n| step(&mut ctx, n, 1000));
    for n in 0..200 {
        ctx.push(Message::new(100 + n, Role::Assistant, ""));
        assert!(ctx.maybe_sweep().is_none());
    }
    assert_eq!(ctx.dead_tokens(), 3000);
}

#[test]
fn small_outputs_stay_calls_are_counted_and_old_twins_are_not_pointed_to() {
    let policy = SweepPolicy { strategy: Strategy::EveryStep, ..SweepPolicy::for_window(65_536) };
    let mut ctx = WorkingContext::new(0, policy);
    step(&mut ctx, 1, 100);
    let mut m = Message::new(9, Role::Assistant, "");
    m.tool_calls = Some(json!("x".repeat(6998)));
    ctx.push(m);
    assert_eq!(ctx.tokens(), 4 + 100 + 2004);
    (10..20).for_each(|n| ctx.push(Message::new(n, Role::Assistant, "")));
    assert!(ctx.maybe_sweep().is_none());

    let mut ctx = WorkingContext::new(0, SweepPolicy::for_window(65_536));
    step(&mut ctx, 1, 1000);
    let text = ctx.messages().last().unwrap().content.clone();
    (10..16).for_each(|n| ctx.push(Message::new(n, Role::Assistant, "")));
    ctx.push(Message::new(20, Role::Tool, text.clone()));
    assert_eq!(ctx.messages().last().unwrap().content, text);
}

#[test]
fn long_errors_fold_like_other_output_and_short_ones_do_not() {
    for (tokens, folds) in [(1500, true), (900, false)] {
        let mut ctx = WorkingContext::new(1000, SweepPolicy::for_window(65_536));
        let mut swept = false;
        for n in 1..=25 {
            ctx.push(Message::new(n * 2, Role::Assistant, ""));
            let mut m = Message::new(n * 2 + 1, Role::Tool, format!("{n:07}").repeat(tokens / 2));
            m.is_error = true;
            ctx.push(m);
            swept |= ctx.maybe_sweep().is_some();
        }
        assert_eq!(swept, folds, "errors of {tokens} tokens");
    }
}

#[test]
fn the_prefix_covers_tools_caps_bytes_and_flags_uuids() {
    let make = |description: &str| {
        let tool = ToolSpec { id: 1, name: "t".into(), description: description.into(), parameters: json!({}) };
        let index = format!("{}\n", "x".repeat(1000)).repeat(100);
        let preamble = "run 123e4567-e89b-12d3-a456-426614174000".into();
        prefix::build(PrefixInput { preamble, tools: vec![tool], memory_index: index, ..Default::default() })
    };
    let (a, b) = (make("d"), make(&"d".repeat(701)));
    assert_ne!(a.hash, b.hash);
    assert_eq!(b.tokens - a.tokens, 200);
    assert_eq!(a.volatile, ["123e4567-e89b-12d3-a456-426614174000"]);
    assert!(a.system.contains("index truncated") && a.system.len() < 26 * 1024);
}

#[test]
fn packing_prefers_density_and_variety() {
    let (x, y, zero) = (vec![4.0f32, 0.0], vec![0.0f32, -4.0], vec![0.0f32; 2]);
    let it = |relevance, tokens, projection| PackItem { relevance, tokens, projection };
    let all = |_: &[usize], _: usize| true;
    let dense = [it(1.0, 100, &zero), it(0.6, 50, &zero), it(0.6, 50, &zero)];
    assert_eq!(pack(&dense, &zero, 100, 1.0, all), [1, 2]);
    let varied = [it(1.0, 10, &x), it(0.9, 10, &x), it(0.5, 10, &y)];
    assert_eq!(pack(&varied, &zero, 20, 0.5, all), [0, 2]);
    let mut s = WidthState::anchored(&zero);
    for p in [&x, &y] {
        let (before, gain) = (s.width(), s.gain(p));
        s.add(p);
        assert!(gain > 1.0 && (s.width() - before - gain).abs() < 1e-5);
    }
}

struct Notes {
    store: Store,
    embedder: HashEmbedder,
    dir: tempfile::TempDir,
}

impl Notes {
    fn new() -> Self {
        let embedder = HashEmbedder::new(256);
        Self { store: Store::in_memory(&embedder).unwrap(), embedder, dir: tempfile::tempdir().unwrap() }
    }

    fn draft(content: &str) -> AtomDraft {
        AtomDraft {
            scope: Scope::Project("p".into()), kind: AtomKind::Fact, content: content.into(),
            trust: Trust::AgentInferred, anchors: vec![], source_session: None, source_turns: vec![],
        }
    }

    fn add(&mut self, content: &str) -> Atom {
        let id = self.store.record(&Self::draft(content), &self.embedder).unwrap();
        self.store.atom(&id).unwrap()
    }

    fn recall(&self, q: &str, seen: &[InContext], opts: &RecallOptions) -> Recall {
        let scopes = self.store.scopes_for("p").unwrap();
        self.store.recall(q, &scopes, seen, self.dir.path(), &self.embedder, opts).unwrap()
    }
}

#[test]
fn replaced_notes_are_closed_and_never_recalled() {
    let mut n = Notes::new();
    let old = n.add("the staging database is postgres");
    let new = n.store.supersede(&old.id, &Notes::draft("the staging database is sqlite"), &n.embedder).unwrap();
    let r = n.recall("staging database", &[], &RecallOptions::default());
    assert_eq!(r.selected.iter().map(|a| &a.id).collect::<Vec<_>>(), [&new]);
    assert!(n.store.atom(&old.id).unwrap().valid_to.is_some());
}

#[test]
fn keyword_search_counts_and_ranks_the_best_match_first() {
    let mut n = Notes::new();
    for i in 0..5 {
        n.add(&format!("zookeeper shows up in report number {i} for the finance group"));
    }
    let best = n.add("zookeeper quorum loss is fixed by restarting the second broker");
    // No vector can reach a cosine of 2, so only keywords are left. Every note fits alone.
    let opts = RecallOptions { min_cosine: 2.0, lambda: 1.0, token_budget: best.tokens, ..Default::default() };
    let r = n.recall("zookeeper quorum loss", &[], &opts);
    assert_eq!(r.selected.iter().map(|a| &a.id).collect::<Vec<_>>(), [&best.id]);
}

#[test]
fn vector_search_finds_a_word_that_is_spelled_differently() {
    let mut n = Notes::new();
    n.add("postgres 14");
    assert_eq!(n.recall("postgresql", &[], &RecallOptions::default()).selected.len(), 1);
}

#[test]
fn a_relevant_note_comes_before_one_that_is_only_different() {
    let mut n = Notes::new();
    let best = n.add("zookeeper quorum loss needs a broker restart");
    let near = n.add("zookeeper quorum loss needs a broker upgrade");
    n.add("finance reports a loss for the second quarter");
    let opts = RecallOptions { token_budget: best.tokens + near.tokens, ..Default::default() };
    let r = n.recall("zookeeper quorum loss broker restart", &[], &opts);
    assert_eq!(r.selected.iter().map(|a| &a.id).collect::<Vec<_>>(), [&best.id, &near.id]);
}

#[test]
fn a_less_trusted_copy_does_not_hide_the_users_note() {
    let mut n = Notes::new();
    let mut d = Notes::draft("never push to the main branch");
    d.trust = Trust::UserAuthored;
    let id = n.store.record(&d, &n.embedder).unwrap();
    let mut seen = InContext::from(&n.store.atom(&id).unwrap());
    for (trust, shown) in [(Trust::AgentInferred, 1), (Trust::UserAuthored, 0)] {
        seen.trust = trust;
        let r = n.recall("push to main", std::slice::from_ref(&seen), &RecallOptions::default());
        assert_eq!(r.selected.len(), shown, "{trust:?}");
    }
}

#[test]
fn the_gate_drops_copies_and_keeps_new_facts() {
    let opts = RecallOptions::default();
    let mut n = Notes::new();
    let a = n.add("deploy the staging cluster with make release after tagging the commit");
    n.add("Deploy the staging cluster, with `make release`, after tagging a commit.");
    let r = n.recall("deploy release tagging", &[], &opts);
    assert_eq!((r.selected.len(), r.redundant), (1, 1));
    // Articles alone do not make a new note, even where leaving them out moves the vector.
    n.add("The database enforces the last point as well as the code");
    n.add("database enforces last point as well as code");
    let r = n.recall("database enforces point", &[], &opts);
    assert_eq!((r.selected.len(), r.redundant), (1, 1));
    // One more word can change the meaning, so that note stays.
    n.add("deploy the staging cluster with make release after tagging the release commit");
    let r = n.recall("deploy release tagging", &[], &opts);
    assert_eq!((r.selected.len(), r.redundant), (2, 1));
    n.add("deploy keys rotate monthly");
    let r = n.recall("deploy keys rotate", &[InContext::from(&a)], &opts);
    assert!(r.selected.iter().any(|x| x.content.contains("rotate")));

    let tail = "in the shared staging cluster because the deploy script reads the same settings file twice during every nightly release window before cleanup starts, and another nightly job copies its logs into a separate archive bucket";
    for (x, y) in [("--fast", "--slow"), ("db::read", "db::load"), ("loginForm", "loginPage")] {
        let mut n = Notes::new();
        let a = n.add(&format!("always use {x} {tail}"));
        let b = n.add(&format!("always use {y} {tail}"));
        assert!(cone_distance(&b.embedding, &[&a.embedding]).distance < 0.32, "vectors alone cannot tell them apart");
        let r = n.recall("always use staging cluster", &[InContext::from(&a)], &opts);
        assert_eq!(r.selected.iter().map(|s| &s.id).collect::<Vec<_>>(), [&b.id], "{y}");
    }
}

#[test]
fn notes_and_targets_are_scrubbed_and_repeats_update_the_note() {
    let mut n = Notes::new();
    let secret = format!("ghp_{}", "a1B2".repeat(9));
    assert_eq!(n.add(&format!("use {secret}")).content, "use [REDACTED]");
    let cmd = format!("curl {secret}");
    let t = TurnDraft { role: "tool", tool: None, target: Some(&cmd), content: "", is_error: false };
    let id = n.store.append_turn("s", &t).unwrap();
    assert_eq!(n.store.turn("s", id).unwrap().target.as_deref(), Some("curl [REDACTED]"));

    let mut d = Notes::draft("login is in a.rs");
    for text in ["one", "two"] {
        std::fs::write(n.dir.path().join("a.rs"), text).unwrap();
        d.anchors = vec![Anchor::capture(n.dir.path(), "a.rs").unwrap()];
        n.store.record(&d, &n.embedder).unwrap();
    }
    let id = n.store.record(&d, &n.embedder).unwrap();
    let a = n.store.atom(&id).unwrap();
    assert!(a.proof_count == 3 && a.anchors[0].is_fresh(n.dir.path()));
    d.scope = Scope::Project("q".into());
    assert_ne!(n.store.record(&d, &n.embedder).unwrap(), id);
}

#[test]
fn a_wrong_sized_embedding_is_refused() {
    struct Short;
    impl Embedder for Short {
        fn id(&self) -> &str { "short" }
        fn dims(&self) -> usize { 8 }
        fn embed(&self, _: &str, _: EmbedKind) -> localforge_memory::Result<Vec<f32>> {
            let mut v = vec![1.0; 7];
            normalize(&mut v);
            Ok(v)
        }
    }
    let mut s = Store::in_memory(&Short).unwrap();
    assert!(s.record(&Notes::draft("x"), &Short).is_err());
}

#[test]
fn every_secret_shape_is_removed() {
    // Built at run time so repository scanners never see one.
    let a = |n: usize| "a".repeat(n);
    for (before, secret) in [
        ("", format!("AKIA{}", "A".repeat(16))),
        ("", format!("xoxb-{}", a(12))),
        ("", format!("AIza{}", a(35))),
        ("", format!("eyJ{}.{}.{}", a(9), a(9), a(9))),
        ("Authorization: Bearer ", a(20)),
        ("api_key = \"", a(12)),
        ("run DB_PASSWORD=", a(12)),
        ("", "aB3dE6gH9jK2mN5pQ8sT1vW4xY7zC0fR".to_owned()),
    ] {
        assert_eq!(scrub(&format!("{before}{secret} end")).0, format!("{before}[REDACTED] end"));
    }
}
