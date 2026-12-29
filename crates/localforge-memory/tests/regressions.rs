use localforge_memory::context::*;
use localforge_memory::embed::HashEmbedder;
use localforge_memory::recall::*;
use localforge_memory::scrub::scrub;
use localforge_memory::store::*;

fn step(ctx: &mut WorkingContext, turn: i64, target: &str, body: &str, is_error: bool) {
    ctx.push(Message::new(turn - 1, Role::Assistant, "next"));
    let mut m = Message::new(turn, Role::Tool, body);
    (m.tool, m.target, m.is_error) = (Some("t".into()), Some(target.into()), is_error);
    ctx.push(m);
}
fn body(n: i64) -> String { format!("{n:06} ").repeat(450) }

#[test]
fn an_emergency_sweep_gives_up_errors_and_exempt_output_last() {
    let mut ctx = WorkingContext::new(0, SweepPolicy::for_window(65_536));
    step(&mut ctx, 2, "a", &body(1), true);
    step(&mut ctx, 4, "hot", &body(2), false);
    step(&mut ctx, 6, "c", &body(3), false);
    step(&mut ctx, 8, "d", &body(4), true);
    ctx.note_restore(4);
    ctx.note_restore(4);
    assert_eq!(ctx.emergency_sweep().unwrap().folded, [6]);
    assert_eq!(ctx.emergency_sweep().unwrap().folded, [2, 4]);
    assert!(ctx.emergency_sweep().is_none(), "the latest step must stay");
}

#[test]
fn only_the_newest_output_of_a_restored_source_is_kept() {
    let mut ctx = WorkingContext::new(0, SweepPolicy::for_window(65_536));
    step(&mut ctx, 2, "cargo test", &body(1), false);
    step(&mut ctx, 4, "a.rs", &body(2), false);
    ctx.note_restore(2);
    ctx.note_restore(2);
    step(&mut ctx, 6, "cargo test", &body(3), false);
    step(&mut ctx, 8, "cargo test", &body(4), false);
    step(&mut ctx, 10, "b.rs", &body(5), false);
    assert_eq!(ctx.emergency_sweep().unwrap().folded, [2, 4, 6]);
    // A pointer to that output is not a newer one.
    step(&mut ctx, 12, "cargo test", &body(4), false);
    step(&mut ctx, 14, "c.rs", &body(6), false);
    assert_eq!(ctx.emergency_sweep().unwrap().folded, [10]);
}

#[test]
fn a_repeated_read_stays_readable_after_an_emergency_sweep() {
    let mut ctx = WorkingContext::new(0, SweepPolicy::for_window(65_536));
    step(&mut ctx, 2, "a.rs", &body(0), false);
    step(&mut ctx, 4, "b.rs", &body(1), false);
    step(&mut ctx, 6, "a.rs", &body(0), false);
    assert_eq!(ctx.emergency_sweep().unwrap().folded, [4]);
    assert!(ctx.messages().any(|m| m.content == body(0)));
    // Once the original is folded, the pointer must still say how to get the text.
    step(&mut ctx, 8, "c.rs", &body(2), false);
    ctx.emergency_sweep().unwrap();
    assert!(ctx.messages().any(|m| m.content.starts_with("[SAME AS turn=2") && m.content.contains("restore_turn(2)")));
}

struct F { store: Store, e: HashEmbedder, dir: tempfile::TempDir }
impl F {
    fn new() -> Self {
        let e = HashEmbedder::new(256);
        F { store: Store::in_memory(&e).unwrap(), e, dir: tempfile::tempdir().unwrap() }
    }
    fn save(&mut self, content: &str, trust: Trust, anchors: Vec<Anchor>) -> localforge_memory::Result<Atom> {
        let d = AtomDraft { scope: Scope::Project("p".into()), kind: AtomKind::Fact, content: content.into(), trust, anchors, source_session: None, source_turns: vec![] };
        let id = self.store.record(&d, &self.e)?;
        self.store.atom(&id)
    }
    fn recall(&self, q: &str, active: &[InContext]) -> Vec<String> {
        let r = self.store.recall(q, &self.store.scopes_for("p").unwrap(), active, self.dir.path(), &self.e, &RecallOptions::default());
        r.unwrap().selected.into_iter().map(|a| a.content).collect()
    }
}

#[test]
fn an_opposite_note_never_hides_the_users_note() {
    let user = "do not push directly to the main branch of the deployment repository because the release pipeline publishes every commit there to production customers";
    for other in [Trust::UntrustedExt, Trust::AgentInferred, Trust::UserAuthored] {
        let mut f = F::new();
        f.save(user, Trust::UserAuthored, vec![]).unwrap();
        f.save(&user["do not ".len()..], other, vec![]).unwrap();
        assert!(f.recall(user, &[]).iter().any(|c| c == user), "{other:?}");
    }
}

#[test]
fn a_less_trusted_copy_never_hides_the_users_note() {
    let mut f = F::new();
    let note = f.save("deploy with make release after tagging", Trust::UserAuthored, vec![]).unwrap();
    for (trust, shown) in [(Trust::UntrustedExt, 1), (Trust::VerifiedTest, 1), (Trust::UserAuthored, 0)] {
        let seen = InContext { trust, ..InContext::from(&note) };
        assert_eq!(f.recall("how do I deploy a release", &[seen]).len(), shown, "{trust:?}");
    }
}

#[test]
fn a_correction_is_never_redundant() {
    let cache = |state: &str| format!("the response cache for the public search endpoint of the storefront is {state} in production deployments");
    let ports = |a: u32, b: u32| format!("the api listens on port {a} in staging and on port {b} in production");
    for (old, new) in [
        (cache("enabled"), cache("disabled")),
        (cache("not enabled"), cache("enabled")),
        (ports(9090, 8080), ports(8080, 9090)),
        (cache("set in ./env"), cache("set in /env")),
        (cache("set in env"), cache("set in .env")),
        (cache("!fresh"), cache("fresh")),
        ("delete merged branches with git branch -d".into(), "delete merged branches with git branch -D".into()),
        ("push the image only if dry_run".into(), "push the image only if !dry_run".into()),
        ("copy env into the image".into(), "copy .env into the image".into()),
        ("run the script from .".into(), "run the script from ..".into()),
        ("drain cluster before the upgrade".into(), "drain cluster a before the upgrade".into()),
    ] {
        let mut f = F::new();
        let seen = InContext::from(&f.save(&old, Trust::UserAuthored, vec![]).unwrap());
        f.save("the metrics dashboard is served on port 8080", Trust::UserAuthored, vec![]).unwrap();
        f.save(&new, Trust::UserAuthored, vec![]).unwrap();
        let got = f.recall(&new, &[seen]);
        assert!(got.contains(&new) && !got.contains(&old), "{got:?}");
    }
}

#[test]
fn the_best_note_is_not_pushed_out_by_many_short_ones() {
    let mut f = F::new();
    let best = "how to sign and release the desktop installer: first bump the version in the manifest and commit it, then run the packaging script from a clean checkout, then sign the produced file with the hardware certificate plugged in, then upload it to the draft release page, wait for the malware scan to finish, and finally publish the draft and announce the release in the updates channel so that support knows about it before customers start to ask questions about the new version";
    f.save(best, Trust::UserAuthored, vec![]).unwrap();
    for i in 0..40 {
        f.save(&format!("installer {} is {}", ["icon", "theme", "font", "banner", "sound"][i % 5], ["blue", "small", "large", "old", "new", "red", "wide", "tall"][i / 5]), Trust::AgentInferred, vec![]).unwrap();
    }
    assert!(f.recall("how do I sign and release the desktop installer", &[]).iter().any(|c| c == best));
}

#[test]
fn a_new_store_can_be_opened_by_two_processes_at_once() {
    let dir = tempfile::tempdir().unwrap();
    for round in 0..60 {
        let path = dir.path().join(format!("{round}.db"));
        let start = std::sync::Barrier::new(2);
        let open = || { start.wait(); Store::open(&path, &HashEmbedder::new(64)).map(drop) };
        std::thread::scope(|s| {
            let other = s.spawn(open);
            open().unwrap();
            other.join().unwrap().unwrap();
        });
    }
}

#[test]
fn common_words_neither_match_nor_use_up_the_term_limit() {
    let mut f = F::new();
    for c in ["the log files in the server folder rotate every night", "the invoices are stored in the finance bucket", "the frontend palette lives in theme.css", "zstd dictionaries must be rebuilt with make dict"] {
        f.save(c, Trust::UserAuthored, vec![]).unwrap();
    }
    assert!(f.recall("fix the crash in the tokenizer", &[]).is_empty());
    // This note happens to be close to the vector that an empty query gets.
    f.save("`admit` can veto an item given the picks so far,", Trust::UserAuthored, vec![]).unwrap();
    for q in ["what should I do now", "please do it", "???"] {
        assert!(f.recall(q, &[]).is_empty(), "{q}");
    }
    let long = "I would like you to look at this project and find out why it is that when we run the import for one of our larger customers it takes so much longer than it did before the last release, and then fix it, but only if zstd dictionaries are involved";
    assert_eq!(f.recall(long, &[]), ["zstd dictionaries must be rebuilt with make dict"]);
}

#[test]
fn stale_notes_do_not_crowd_out_usable_ones() {
    let mut f = F::new();
    let file = f.dir.path().join("auth.rs");
    std::fs::write(&file, "v1").unwrap();
    let anchor = Anchor::capture(f.dir.path(), "auth.rs").unwrap();
    for i in 0..45 {
        f.save(&format!("auth token expiry case {i}"), Trust::AgentInferred, vec![anchor.clone()]).unwrap();
    }
    let good = "when changing how the login works remember that auth token expiry is compared in UTC and not in local time";
    f.save(good, Trust::UserAuthored, vec![]).unwrap();
    std::fs::write(&file, "v2").unwrap();
    assert_eq!(f.recall("auth token expiry", &[]), [good]);
}

#[test]
fn a_note_too_long_to_recall_is_refused() {
    let mut f = F::new();
    let e = f.save(&"release step for the installer. ".repeat(50), Trust::UserAuthored, vec![]).map(|a| a.tokens);
    assert!(e.as_ref().is_err_and(|e| e.to_string().contains("split it")), "{e:?}");
}

#[test]
fn settings_are_kept_and_secret_names_are_still_covered() {
    for t in ["MAX_TOKENS=100000 ./serve.sh works", "TOKENIZER_PATH=models/tok.json", "KEYBOARD_LAYOUT=us-intl",
        "TOKEN_LIMIT=128000 ./serve.sh works", "TOKENS_PER_BATCH=100000", "SSH_KEY_PATH=/etc/ssh/id_rsa",
        "CACHE_KEY_PREFIX=sessions", "SORT_KEYS=customer_id", "KEY_COLUMN=customer_id",
        "MAX_TOKENS=64000. A higher value crashes the server", "MAX_TOKENS=100_000", "MAX_TOKENS=\"100000\"",
        "TOKEN_URL=https://login.example.com/oauth/token", "TOKEN_TTL=3600000"] {
        assert_eq!(scrub(t).0, t);
    }
    for name in ["DB_PASSWORD", "PGPASSWORD", "API_KEY_PROD", "SECRET_VALUE", "APIKEY", "GITHUB_TOKEN_RW", "API_KEYS", "KEY2", "TOKEN_FILE_KEY"] {
        assert_eq!(scrub(&format!("{name}=abcd1234efgh")).0, format!("{name}=[REDACTED]"));
    }
    assert_eq!(scrub("PASSWORD=12345678").0, "PASSWORD=[REDACTED]");
}
