# Architecture

LocalForge is built around two limits of local models:

1. **Reading the prompt is slow, and re-reading it is waste.** A server can reuse its KV cache only up to the first token that changed. Anything that edits early text makes the server process everything after it again.
2. **Long prompts make models worse.** Quality can drop well before the context window is full, so old tool output should leave the prompt when it stops being useful.

These pull in opposite directions, because removing old text changes the prompt. Most of the design is about doing that rarely and in batches.

## The tiers

| Tier | What it holds | Where | Status |
| :--- | :--- | :--- | :--- |
| 0 | Fixed prompt prefix: instructions, tools, `AGENTS.md`, memory index | `prefix.rs` | Built |
| 1 | Working context, append-only between sweeps | `context.rs` | Built |
| 2 | Saved notes with keyword and vector search | `store.rs`, `recall.rs`, `geometry.rs` | Built |
| 2 | Code index: definitions, callers, callees | `code.rs` | Built |
| 3 | Ledger of every message | `store.rs` | Built |
| 3 | File snapshots for undo | | Planned |
| 4 | Offline clean-up and merging of notes | | Planned |

### Tier 0: fixed prefix

The prefix is built once per session. Tools are ordered by a fixed id, JSON keys are sorted, and line endings are normalized, so the same input always gives the same bytes. If the text contains something like a clock time or a UUID, the agent prints a warning.

### Tier 1: working context

Messages are only ever added at the end. Notes found in memory go into the user's message, not the system prompt.

Old tool output is counted as dead once it is six steps old. Each step, the dead tokens add to a running cost. When that cost reaches the price of re-reading the text that would follow a sweep, all dead output is folded in one batch. A sweep also happens when the prompt passes 75% of the window or 32K tokens, whichever is smaller. Short errors are kept until nothing else is left to fold.

A folded message becomes one line with its turn number. The model can call `restore_turn` to get the text back from the ledger. If it does so twice for the same source, that source is no longer folded.

### Tier 2: notes

Each note has a scope, a kind (fact, process, rule or trap), a trust level and optional anchors. An anchor is the hash of a file the note depends on. If the file changes, the note is reported as stale and is not used.

Recall works in four steps:

1. Search by keyword (SQLite FTS5) and by vector, and merge the two rankings.
2. Set aside stale notes.
3. Skip notes that the context already covers. A note is covered when its vector lies close to the cone spanned by the vectors in context **and** it contains no new number, path or identifier.
4. Fill a small token budget, balancing relevance against variety.

Replaced notes keep an end date and a link to their replacement. Nothing is deleted.

### Trust

Levels run from untrusted external text, through agent notes and verified results, to the user's own notes. A less trusted source cannot replace a more trusted note, and untrusted text can never create a rule. The database enforces the last point as well as the code.

## Differences from the original design

The project started from a longer design study. The code departs from it where testing or closer reading gave a reason to.

| Design study | Here | Why |
| :--- | :--- | :--- |
| Cone distance alone decides if a note is redundant | A note with a new literal is always kept | Vectors barely separate "port 8080" from "port 9090" |
| Greedy packing is within `1 - 1/e` of optimal | Bound stated as `(1 - 1/e) / 2`, and the best single note is checked too | The stronger bound does not hold for greedy choice under a token budget |
| `sqlite-vec` for vector search | Plain scan in Rust | `sqlite-vec` also scans every row, and this avoids unsafe extension loading |
| Threshold of 0.32 described as calibrated | Same default, marked as uncalibrated | It was tuned on synthetic vectors, not on an embedding model |
| Speedups of 30 to 51% | Not claimed | They came from simulations. See [measured results](results/cache-reuse.md) |

## Security limits

- File tools are confined to the workspace, and `.git` and `.localforge` are write-protected.
- Shell commands are **not sandboxed**. Each one needs approval unless you pass `--yes`.
- Secrets are removed before text is stored, by pattern matching. That will miss some.
- The model server listens on this machine only, with a random key for each launch.

## Next

1. A real embedding model. The built-in one matches spelling, not meaning.
2. A sandbox for shell commands.
3. File snapshots and undo.
4. Offline note clean-up, with changes shown as a diff for approval.
5. A task benchmark, to find out whether memory makes the agent better or only cheaper.
6. A desktop app.
