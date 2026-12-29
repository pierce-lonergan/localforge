// A believable stand-in for the app, used only in a normal browser.
// ?state=... picks a scene and then uses the page the way a person would.

const query = new URLSearchParams(location.search);
const scene = query.get("state") ?? "new";
const wait = (ms) => new Promise((r) => setTimeout(r, ms));
const GB = 2 ** 30;

const listeners = [];
export function on(handler) { listeners.push(handler); }
export const emit = (ev) => listeners.forEach((f) => f(structuredClone(ev)));

/* ---------- Data ---------- */

const HARBOR = "C:\\Code\\harbor";
const first = scene.startsWith("welcome");
let settings = {
  theme: query.get("theme") ?? "system",
  project: first ? null : HARBOR,
  recent: first ? [] : [HARBOR, "C:\\Code\\tide-tables", "D:\\Work\\label-printer", "C:\\Code\\old\\harbor"],
  model: first ? null : scene === "settings-address" ? { url: "http://127.0.0.1:8080", name: "Muse Glimmer on the shelf" } : { file: "C:\\Models\\Muse-Glimmer-1.5-30B-INT4-Q4_K.gguf" },
  ctx: 32768, temperature: 0.2, server: null, auto_update: true,
};
const models = ["welcome-nomodel", "welcome-nothing"].includes(scene) ? [] : [
  { name: "Muse Glimmer 1.5 30B", path: "C:\\Models\\Muse-Glimmer-1.5-30B-INT4-Q4_K.gguf", size: 15.7e9, source: "Hugging Face" },
  { name: "qwen2.5-coder:14b", path: "C:\\Models\\ollama\\blobs\\sha256-ac9bc7a69dab", size: 9.0e9, source: "Ollama" },
  { name: "Qwen2.5 7B Instruct", path: "C:\\Models\\lmstudio\\qwen2.5-7b-instruct-q4_k_m.gguf", size: 4.7e9, source: "LM Studio" },
];
const system = {
  ram_total: 32 * GB, ram_free: 17.2 * GB,
  gpu: { name: "GeForce RTX 4070", total: 12 * GB, free: 10.6 * GB },
  server: ["welcome-noserver", "welcome-nothing", "noserver"].includes(scene) ? null : "C:\\Programs\\Ollama\\lib\\ollama\\llama-server.exe",
};
const SHAPE = { 15.7: [52, 0.035], 9: [48, 0.19], 4.7: [28, 0.055] };

function plan(path, ctx) {
  const m = models.find((x) => x.path === path) ?? models[0];
  const [layers, perK] = SHAPE[m.size / 1e9];
  const kv = (ctx / 1024) * perK * GB;
  const free = system.gpu.free;
  const each = (m.size + kv) / layers;
  const gpu_layers = Math.max(0, Math.min(layers, Math.floor((free - 0.9 * GB) / each)));
  return { layers, gpu_layers, vram: Math.round(gpu_layers * each + 0.6 * GB), cpu_weights: Math.round((layers - gpu_layers) * (m.size / layers)), kv: Math.round(kv), free_vram: free };
}

const day = 864e5;
const chats = [
  { id: "c1", title: "Keep the last line of the config file", updated: Date.now() - 6e5 },
  { id: "c2", title: "List the piers without a timetable", updated: Date.now() - 45e5 },
  { id: "c3", title: "Why do the times jump in October?", updated: Date.now() - day },
  { id: "c4", title: "Rename Berth to Pier everywhere", updated: Date.now() - day - 9e6 },
  { id: "c5", title: "Write a README for the import tool", updated: Date.now() - 4 * day },
  { id: "c6", title: "Speed up the timetable query", updated: Date.now() - 5 * day },
  { id: "c7", title: "Move the tests to a temporary database", updated: Date.now() - 19 * day },
];

let notes = [
  { id: "n1", kind: "rule", trust: "you", content: "Never push. Commits are made by hand after a review.", files: [], stale: false },
  { id: "n2", kind: "process", trust: "verified", content: "`cargo test --test config` checks the parser alone and takes a second. The full suite starts a database and takes four minutes.", files: ["Cargo.toml", "tests/config.rs"], stale: false },
  { id: "n3", kind: "trap", trust: "agent", content: "The test database listens on port 5433, not 5432. With the usual port the tests hang and then report a timeout.", files: ["tests/common/mod.rs"], stale: false },
  { id: "n7", kind: "fact", trust: "agent", content: "`Config::parse` reads the config file one character at a time.", files: ["src/config.rs"], stale: true },
  { id: "n4", kind: "fact", trust: "verified", content: "Departure times are stored in UTC and shown in the time zone of the harbor.", files: ["src/times.rs"], stale: false },
  { id: "n5", kind: "rule", trust: "you", content: "Error messages are full sentences that say what to do next.", files: [], stale: false },
  { id: "n6", kind: "fact", trust: "external", content: "The timetable service allows 60 requests a minute for each key.", files: [], stale: false },
];
const forgotten = new Set();
// In this scene every change to a note fails once.
const failsOnce = new Set(scene === "notes-fail" ? ["forget_note", "restore_note"] : []);
async function changeNote(command, a) {
  await wait(80);
  if (failsOnce.delete(command)) throw "The notes of this project could not be opened.";
  const note = a.project === HARBOR && notes.find((n) => n.id === a.id);
  if (!note) throw "Not found: this note is not one of this project.";
  return note;
}

const CONFIG = `use std::collections::BTreeMap;

/// Settings from \`harbor.conf\`, one \`key = value\` per line.
#[derive(Debug, Default, PartialEq)]
pub struct Config {
    values: BTreeMap<String, String>,
}

impl Config {
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut config = Self::default();
        let mut line = String::new();
        for c in text.chars() {
            if c == '\\n' {
                config.set(&line)?;
                line.clear();
            } else {
                line.push(c);
            }
        }
        Ok(config)
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.values.get(key).map(String::as_str)
    }

    fn set(&mut self, line: &str) -> Result<(), String> {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            return Ok(());
        }
        let (key, value) = line.split_once('=').ok_or_else(|| format!("There is no = in this line: {line}"))?;
        self.values.insert(key.trim().to_owned(), value.trim().to_owned());
        Ok(())
    }
}`;
const configLines = CONFIG.split("\n").length;
const diff = (text) => text.split("\n").map((l) => ({ kind: l[0], text: l.slice(1) }));

const FAILED = `[exit 101]
   Compiling harbor v0.3.0 (C:\\Code\\harbor)
    Finished \`test\` profile [unoptimized + debuginfo] target(s) in 2.41s
     Running tests\\config.rs (target\\debug\\deps\\config-5d0c1f6e2b7a9f34.exe)

running 5 tests
test comments_are_skipped ... ok
test empty_file_is_fine ... ok
test keeps_the_last_line_without_a_newline ... FAILED
test spaces_around_values_are_removed ... ok
test unknown_line_is_an_error ... ok

failures:

---- keeps_the_last_line_without_a_newline stdout ----

thread 'keeps_the_last_line_without_a_newline' panicked at tests\\config.rs:31:5:
assertion \`left == right\` failed
  left: None
 right: Some("8080")

test result: FAILED. 4 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s

error: test failed, to rerun pass \`--test config\``;

const PASSED = `[exit 0]
   Compiling harbor v0.3.0 (C:\\Code\\harbor)
    Finished \`test\` profile [unoptimized + debuginfo] target(s) in 1.87s
     Running tests\\config.rs (target\\debug\\deps\\config-5d0c1f6e2b7a9f34.exe)

running 5 tests
test comments_are_skipped ... ok
test empty_file_is_fine ... ok
test keeps_the_last_line_without_a_newline ... ok
test spaces_around_values_are_removed ... ok
test unknown_line_is_an_error ... ok

test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s`;

const parserChat = [
  { id: "a1", type: "user", text: "Where is the config file read, and who uses the values?" },
  { id: "a2", type: "tool", tool: "code_query", target: "Config::parse", state: "done", output: "defined in src/config.rs:10\ncalled from src/main.rs:22 in main\ncalled from tests/config.rs:5, 13, 20, 27", diff: null },
  { id: "a3", type: "tool", tool: "search", target: "config.get(", state: "done", output: "src/main.rs:24: let port = config.get(\"port\").unwrap_or(\"8080\");\nsrc/main.rs:25: let database = config.get(\"database\");\nsrc/times.rs:41: let zone = config.get(\"zone\").unwrap_or(\"Europe/Oslo\");", diff: null },
  { id: "a4", type: "text", text: "`main` reads it once, in `src/main.rs` at line 22. Three values are used after that: `port` and `database` in `src/main.rs`, and `zone` in `src/times.rs`." },
  { id: "b1", type: "user", text: "The parser drops the last line when the config file has no newline at the end. Fix that and add a test." },
  { id: "b2", type: "tool", tool: "read_file", target: "src/config.rs", state: "done", output: `[src/config.rs lines 1-${configLines} of ${configLines}]\n${CONFIG}`, diff: null },
  { id: "b3", type: "tool", tool: "read_file", target: "tests/config.rs", state: "done", output: `[tests/config.rs lines 1-25 of 25]\nuse harbor::Config;\n\n#[test]\nfn spaces_around_values_are_removed() {\n    let config = Config::parse("port =  8080 \\n").unwrap();\n    assert_eq!(config.get("port"), Some("8080"));\n}\n\n#[test]\nfn comments_are_skipped() {\n    let config = Config::parse("# port = 1\\nport = 2\\n").unwrap();\n    assert_eq!(config.get("port"), Some("2"));\n}\n\n#[test]\nfn unknown_line_is_an_error() {\n    let error = Config::parse("port\\n").unwrap_err();\n    assert!(error.contains("no ="));\n}\n\n#[test]\nfn empty_file_is_fine() {\n    assert_eq!(Config::parse("").unwrap(), Config::default());\n}`, diff: null },
  { id: "b4", type: "text", text: "A line is only stored when a newline follows it. I will write the test first, to see it fail." },
  { id: "b5", type: "tool", tool: "edit_file", target: "tests/config.rs", state: "done", output: "edited tests/config.rs", diff: diff(` }
+
+#[test]
+fn keeps_the_last_line_without_a_newline() {
+    let config = Config::parse("host = 0.0.0.0\\nport = 8080").unwrap();
+    assert_eq!(config.get("port"), Some("8080"));
+}`) },
  { id: "b6", type: "tool", tool: "run_command", target: "cargo test --test config", state: "failed", output: FAILED, diff: null },
  { id: "b7", type: "tool", tool: "edit_file", target: "src/config.rs", state: "done", output: "edited src/config.rs", diff: diff(`         let mut config = Self::default();
-        let mut line = String::new();
-        for c in text.chars() {
-            if c == '\\n' {
-                config.set(&line)?;
-                line.clear();
-            } else {
-                line.push(c);
-            }
+        for line in text.lines() {
+            config.set(line)?;
         }
         Ok(config)`) },
  { id: "b8", type: "tool", tool: "run_command", target: "cargo test --test config", state: "done", output: PASSED, diff: null },
  { id: "b9", type: "text", text: `The last line is kept now, with or without a newline after it.

\`parse\` collected characters and stored a line only when it met a newline. Anything after the last one was dropped without an error. It now asks for whole lines instead:

\`\`\`rust
for line in text.lines() {
    config.set(line)?;
}
\`\`\`

The new test failed before the change and passes after it, together with the four older ones. I ran only the config tests, not the full suite.

One thing I left alone: if a key appears twice, the later line wins and nothing is said. Tell me if that should be an error.` },
];
const talk = (question, answer, tools = []) => [
  { id: "u", type: "user", text: question },
  ...tools.map(([tool, target, output], i) => ({ id: `t${i}`, type: "tool", tool, target, state: "done", output, diff: null })),
  { id: "e", type: "text", text: answer },
];
const older = {
  c2: talk("List the piers without a timetable.", "Two piers have no timetable:\n\n1. Old Ferry Pier\n2. North Mole\n\nBoth are in `data/piers.csv` but not in `data/times.csv`.", [["search", "pier_id", "[no matches]"], ["read_file", "data/piers.csv", "[data/piers.csv lines 1-9 of 9]\nid,name"]]),
  c3: talk("Why do the times jump in October?", "The clocks change on the last Sunday of October. `src/times.rs` adds a fixed two hours instead of using the time zone, so every departure after that day is one hour late.", [["search", "hours(2)", "src/times.rs:58: let shown = stored + hours(2);"]]),
  c4: talk("Rename Berth to Pier everywhere.", "Done in 11 files. The column in the database is still called `berth_id`, because renaming it needs a migration."),
  c5: talk("Write a README for the import tool.", "The README is in `tools/import/README.md`. It covers the file format, two examples and the three errors people run into most."),
  c6: [
    ...talk(`The timetable page takes about four seconds to open since we added the island lines. This is what the log says:

SLOW 3912 ms  select * from departures where pier_id = $1 order by leaves_at
SLOW 3877 ms  select * from departures where pier_id = $1 order by leaves_at

It was fine before with 40,000 rows, now there are about 900,000. Please find out why, fix it if the fix is small, and tell me what you measured. Do not change the shape of the answer, the app on the phones depends on it.`, `### What was slow

The query had no index to use, so the database read all 900,000 rows for each pier.

| Query | Before | After |
| :--- | ---: | ---: |
| One pier, one day | 3,912 ms | 6 ms |
| One pier, all days | 3,877 ms | 41 ms |

### What I changed

- A new migration adds an index on \`pier_id, leaves_at\`.
- The page asks for one day at a time:
  - today, when no day is given
  - the chosen day otherwise
- The answer has the same fields as before. **Nothing to change on the phones.**

> The migration locks the table for about ten seconds. Run it at night.

The [PostgreSQL manual](https://www.postgresql.org/docs/current/indexes-ordering.html) explains why the order of the two columns matters.`, [
      ["memory_search", "timetable query", ""], ["code_query", "departures_for", ""], ["read_file", "src/departures.rs", "[src/departures.rs lines 1-120 of 212]\n"], ["search", "from departures", "src/departures.rs:44: select * from departures\nsrc/export.rs:19: select * from departures"],
      ["list_files", "migrations", "001_piers.sql\n002_departures.sql\n003_islands.sql"], ["read_file", "migrations/002_departures.sql", "[migrations/002_departures.sql lines 1-14 of 14]\n"], ["run_command", "cargo run --bin explain -- one-pier", "[exit 0]\nSeq Scan on departures"],
      ["edit_file", "migrations/004_departures_index.sql", "created migrations/004_departures_index.sql"], ["edit_file", "src/departures.rs", "edited src/departures.rs"], ["run_command", "cargo run --bin explain -- one-pier", "[exit 0]\nIndex Scan using departures_pier_time"], ["run_command", "cargo test --test departures", "[exit 0]\ntest result: ok. 9 passed"],
      ["memory_save", "The migration for departures locks the table for about ten seconds.", ""],
    ]),
    { id: "n", type: "notice", text: "Cleaned up 6 old outputs to make room." },
  ],
  c7: talk("Move the tests to a temporary database.", "Each test run now starts its own database on port 5433 and removes it at the end."),
};
const LINE = "departure=2026-06-12T23:40;".repeat(186).slice(0, 5000);
const WIDE = [
  { id: "w1", type: "user", text: LINE },
  { id: "w2", type: "tool", tool: "run_command", target: `echo ${LINE}`, state: "done", output: `[exit 0]\n${LINE}`, diff: null },
  { id: "w3", type: "tool", tool: "edit_file", target: `feeds/${"deep/".repeat(60)}june.csv`, state: "done", output: "edited", diff: [{ kind: "-", text: LINE }, { kind: "+", text: LINE }] },
  { id: "w4", type: "text", text: `${LINE}\n\n\`${LINE}\`\n\n\`\`\`\n${LINE}\n\`\`\`` },
];
const MANY = Array.from({ length: 300 }, (_, i) => ({ id: `m${i}`, ...(i % 10 === 0 ? { type: "user", text: `Request ${i / 10 + 1}: check pier ${200 + i}` }
  : i % 10 === 9 ? { type: "text", text: parserChat.at(-1).text } : { type: "tool", tool: "read_file", target: `src/piers/p${i}.rs`, state: "done", output: `[src/piers/p${i}.rs lines 1-${configLines} of ${configLines}]\n${CONFIG}`, diff: null }) }));
const parserTotals = { steps: 6, prompt: 41208, cached: 36120, output: 1364, cleanups: 0, seconds: 72 };

/* ---------- One run, played step by step ---------- */

const MAIN = `[src/main.rs lines 1-15 of 15]
use clap::Parser;
use harbor::{Config, Database, server};

#[derive(Parser)]
struct Args {
    #[arg(default_value = "harbor.conf")]
    path: std::path::PathBuf,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();
    let config = Config::parse(&std::fs::read_to_string(&args.path)?)?;
    let database = Database::open(config.get("database"))?;
    server::run(config, database)
}`;

const REPLY = `\`harbor --check\` now reads the config file, says what it found and stops before the server starts.

- A good file prints \`harbor.conf is fine, 3 values\` and ends with 0.
- A bad file prints the line that does not work and ends with 1.

\`\`\`rust
if args.check {
    println!("{} is fine, {}", args.path.display(), config.summary());
    return Ok(());
}
\`\`\`

I put the check before the database is opened, so it also works on a machine without one.`;

const CI = `      - run: cargo fmt --check
      - run: cargo clippy --all-targets -- -D warnings
      - run: cargo test --locked
      - run: cargo run -- --check harbor.example.conf`;
const PADDED = `cargo test --test cli [20000 times ' ']; Remove-Item -Recurse -Force data #\\u{202e} tset`;
const LONG_CI = `${CI}
${["ubuntu-latest", "windows-latest", "macos-latest"].map((os) => `  build-${os.split("-")[0]}:
    runs-on: ${os}
    env:
      TZ: Europe/Oslo
    steps:
      - uses: actions/checkout@v5
      - uses: dtolnay/rust-toolchain@stable
      - run: cargo build --release --locked`).join("\n")}`;

let run = null;
let asked = 0;
const answers = new Map();
const never = new Promise(() => {});

async function play(chat, me) {
  const alive = async (ms) => { await wait(ms); if (me.stopped) throw me; };
  const send = (ev) => { if (!me.stopped) emit({ chat, ...ev }); };
  const step = async (id, tool, target, output, ms, more = {}) => {
    send({ type: "status", state: "tool" });
    send({ type: "item", item: { id, type: "tool", tool, target, state: "running", output: "", diff: null } });
    await alive(ms);
    send({ type: "item", item: { id, type: "tool", tool, target, state: "done", output, diff: null, ...more } });
    send({ type: "status", state: "reading" });
    await alive(500);
  };
  const ask = async (kind, path, body, more = {}) => {
    const id = ++asked;
    send({ type: "status", state: "waiting" });
    const answer = new Promise((r) => answers.set(id, r));
    send({ type: "ask", ask: id, kind, path, text: body, length: more.length ?? body.length, shortened: Boolean(more.length) });
    const allow = await answer;
    if (me.stopped) throw me;
    send({ type: "answered", ask: id, allow });
    return allow;
  };
  const say = async (id, body, stopAt = Infinity) => {
    send({ type: "status", state: "writing" });
    const parts = body.match(/\s*\S+/g);
    for (let i = 0; i < parts.length; i++) {
      if (i >= stopAt) await never;
      send({ type: "delta", text: parts[i] });
      await alive(24 + Math.random() * 30);
    }
    send({ type: "item", item: { id, type: "text", text: body } });
  };
  const usage = (prompt) => send({ type: "usage", prompt, window: settings.ctx, cached: Math.round(prompt * 0.87) });
  const n = Math.random().toString(36).slice(2, 7);
  try {
    if (scene === "error") {
      send({ type: "status", state: "loading_model", seconds: 0 });
      await alive(900);
      send({ type: "status", state: "idle" });
      return send({ type: "error", text: "The model did not fit into memory.", hint: "The graphics card has 2.1 GB free and the model needs 9.8 GB there. Close other programs that use the card, or choose a smaller model in the settings." });
    }
    send({ type: "status", state: "loading_model", seconds: scene === "loading" ? 71 : 0 });
    if (scene === "loading") await never;
    if (scene === "reading") { await alive(100); send({ type: "status", state: "reading" }); await never; }
    await alive(scene === "new" ? 4000 : 100);
    send({ type: "status", state: "reading" });
    await alive(500);
    usage(5210);
    await step(`${n}1`, "code_query", "main", "defined in src/main.rs:14", 300);
    await step(`${n}2`, "read_file", "src/main.rs", MAIN, 300);
    usage(7044);
    await step(`${n}3`, "edit_file", "src/main.rs", "edited src/main.rs", 400, { diff: diff(`     let config = Config::parse(&std::fs::read_to_string(&args.path)?)?;\n+    if args.check {\n+        println!("{} is fine, {}", args.path.display(), config.summary());\n+        return Ok(());\n+    }\n     let database = Database::open(config.get("database"))?;`) });
    if (scene === "ask-long") await ask("edit", ".github/workflows/ci.yml", LONG_CI);
    if (scene === "ask-hidden") await ask("command", null, PADDED, { length: 20_093 });
    if (scene === "ask-edit") {
      if (await ask("edit", ".github/workflows/ci.yml", CI)) await step(`${n}4`, "edit_file", ".github/workflows/ci.yml", "edited", 300, { diff: diff(CI.replace(/^/gm, "+")) });
    }
    const command = `cargo test --test cli; if ($?) { cargo run --quiet -- --check harbor.example.conf }`;
    const go = scene === "running" || scene === "running-step" ? true : await ask("command", null, command);
    if (go) {
      if (scene === "running-step") {
        send({ type: "status", state: "tool" });
        send({ type: "item", item: { id: `${n}5`, type: "tool", tool: "run_command", target: command, state: "running", output: "", diff: null } });
        await never;
      }
      await step(`${n}5`, "run_command", command, "[exit 0]\nrunning 3 tests\ntest check_reports_a_bad_line ... ok\ntest check_accepts_the_example ... ok\ntest check_needs_no_database ... ok\n\ntest result: ok. 3 passed; 0 failed\nharbor.example.conf is fine, 3 values", 700);
    } else {
      send({ type: "item", item: { id: `${n}5`, type: "tool", tool: "run_command", target: command, state: "declined", output: "the user declined this command", diff: null } });
    }
    usage(8311);
    await say(`${n}6`, REPLY, scene === "running" ? 58 : Infinity);
    send({ type: "status", state: "idle" });
    send({ type: "done", totals: { steps: 5, prompt: 28630, cached: 24410, output: 702, cleanups: 0, seconds: 31 } });
  } catch (e) {
    if (e !== me) throw e;
  } finally {
    if (run === me) run = null;
  }
}

/* ---------- Commands ---------- */

const ready = { state: "ready", version: "0.2.0", percent: 100, notes: "- Undo the last change to a file\n- Notes can be corrected in place\n- Long commands show their output while they run" };
let update = { state: "none", version: null, notes: null, percent: null };

const commands = {
  app_info: () => ({ version: "0.1.0", platform: "windows" }),
  get_settings: () => { if (scene === "broken") throw "The settings could not be read."; return settings; },
  save_settings: (a) => {
    if (a.settings.project?.includes("label-printer")) throw "The project folder was not found: D:\\Work\\label-printer.";
    return (settings = a.settings);
  },
  pick_folder: async () => { await wait(200); return settings.project ? "C:\\Code\\tide-tables" : HARBOR; },
  pick_model: async () => { await wait(200); return models[0]?.path ?? "C:\\Models\\Muse-Glimmer-1.5-30B-INT4-Q4_K.gguf"; },
  find_models: async () => { await wait(350); return models; },
  plan_model: async (a) => { await wait(60); return plan(a.path, a.ctx); },
  system_info: () => system,
  list_chats: (a) => {
    if (scene === "gone") throw "The project folder was not found: C:\\Code\\harbor.";
    return a.project !== HARBOR ? [] : scene === "new-empty" ? [] : [...chats].sort((x, y) => y.updated - x.updated);
  },
  load_chat: (a) => {
    const chat = chats.find((c) => c.id === a.chat);
    if (!chat) throw "This chat was not found.";
    if (chat.id !== "c1") return { id: chat.id, title: chat.title, items: (scene === "many" && chat.id === "c7" ? MANY : scene === "wide" && chat.id === "c5" ? WIDE : null) ?? older[chat.id] ?? [{ id: "x1", type: "user", text: chat.title }] };
    // In the preview the first chat has just finished, so its token use is known.
    setTimeout(() => {
      emit({ type: "usage", chat: "c1", prompt: 9120, window: settings.ctx, cached: 8044 });
      emit({ type: "done", chat: "c1", totals: parserTotals });
    }, 20);
    return { id: "c1", title: chat.title, items: parserChat };
  },
  send: async (a) => {
    if (run) throw "LocalForge is still working on another task. Wait for it, or stop it first.";
    let chat = a.chat;
    if (!chat) { chat = `c${Date.now()}`; chats.unshift({ id: chat, title: a.text.split("\n")[0].slice(0, 80), updated: Date.now() }); }
    const me = run = { stopped: false };
    setTimeout(() => play(chat, me), 60);
    return { chat };
  },
  stop: (a) => {
    if (!run) return;
    run.stopped = true;
    run = null;
    answers.forEach((r) => r(false));
    answers.clear();
    emit({ type: "status", state: "idle", chat: a.chat });
    emit({ type: "stopped", chat: a.chat });
  },
  answer: (a) => { answers.get(a.ask)?.(a.allow); answers.delete(a.ask); },
  list_notes: async (a) => {
    await wait(80);
    const words = (a.query ?? "").toLowerCase().split(/\s+/).filter(Boolean);
    return a.project === HARBOR ? notes.filter((n) => !forgotten.has(n.id) && words.every((w) => n.content.toLowerCase().includes(w))) : [];
  },
  add_note: async (a) => {
    await wait(120);
    const redacted = /(password|token|key)\s*[:=]\s*\S+/i.test(a.text);
    const content = a.text.replace(/((?:password|token|key)\s*[:=]\s*)\S+/gi, "$1[REDACTED]");
    const id = `n${Date.now()}`;
    notes = [{ id, kind: a.kind, trust: "you", content, files: [], stale: false }, ...notes];
    return { id, redacted };
  },
  forget_note: async (a) => { forgotten.add((await changeNote("forget_note", a)).id); },
  restore_note: async (a) => { const note = await changeNote("restore_note", a); forgotten.delete(note.id); return note; },
  check_update: async () => { await wait(500); if (scene === "update" || scene === "update-settings") update = ready; return update; },
  install_update: async () => { await wait(300); throw "This is a preview in the browser, so there is nothing to restart."; },
};

export async function call(name, args) {
  await wait(15);
  return structuredClone(await commands[name](args));
}

/* ---------- Scenes ---------- */

const find = async (selector, text) => {
  for (let i = 0; i < 80; i++) {
    const el = [...document.querySelectorAll(selector)].find((e) => !text || e.textContent.includes(text));
    if (el) return el;
    await wait(40);
  }
  throw new Error(`The preview did not find ${selector} ${text ?? ""}`);
};
const click = async (selector, text) => (await find(selector, text)).click();
const type = async (selector, text) => { const el = await find(selector); el.value = text; el.dispatchEvent(new Event("input", { bubbles: true })); return el; };
const ask = async (text) => { await type("textarea.say", text); await click(".write .btn"); };

const CHECK = "Add a --check option that reads the config file, says if it is fine, and stops";
const scenes = {
  "welcome-ready": () => click(".btn.main", "Choose a folder"),
  "welcome-noserver": () => click(".btn.main", "Choose a folder"),
  chat: () => click("#chats .side-row", "Keep the last line"),
  "chat-open": async () => {
    await scenes.chat();
    await find(".end");
    document.querySelector('[data-key="in-b5"]').click();
    document.querySelector('[data-key="in-b7"]').click();
    document.querySelector('[data-key="in-b5"]').scrollIntoView();
    document.querySelector("#main").scrollTop -= 100;
  },
  "chat-failed": async () => {
    await scenes.chat();
    await find(".end");
    document.querySelector('[data-key="in-b6"]').click();
    document.querySelector('[data-key="in-b5"]').scrollIntoView();
  },
  long: () => click("#chats .side-row", "Speed up"),
  loading: async () => { localStorage.setItem(`lf.load ${settings.model.file}`, "108"); await ask(CHECK); },
  running: () => ask(CHECK), "running-step": () => ask(CHECK),
  reading: () => ask(CHECK), ask: () => ask(CHECK), "ask-edit": () => ask(CHECK), "ask-long": () => ask(CHECK), "ask-hidden": () => ask(CHECK), error: () => ask(CHECK),
  many: () => click("#chats .side-row", "Move the tests"),
  wide: () => click("#chats .side-row", "Write a README"),
  notes: () => click(".side-foot .side-row", "Notes"),
  "notes-fail": () => scenes.notes(),
  "notes-search": async () => { await scenes.notes(); await type("input[type=search]", "test"); },
  settings: () => click(".side-foot .side-row", "Settings"),
  "settings-model": async () => { await scenes.settings(); (await find("#set-fit .layers")).scrollIntoView({ block: "center" }); },
  "settings-address": () => scenes.settings(),
  models: () => click(".model"),
  "update-settings": async () => { await click(".fresh .link", "What is new"); },
  projects: () => click(".project > button"),
  drawer: () => click(".top .bare"),
};
/** Called once the page stands. */
export async function preview() {
  await wait(120);
  try { await scenes[scene]?.(); } catch (e) { console.warn(e.message); }
}
