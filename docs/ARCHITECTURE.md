# Architecture

LocalForge is built around two limits of local models:

1. **Reading the prompt is slow, and re-reading it is waste.** A server can reuse its KV cache only up to the first token that changed. Anything that edits early text makes the server process everything after it again.
2. **Long prompts make models worse.** Quality can drop well before the context window is full, so old tool output should leave the prompt when it stops being useful.

These pull in opposite directions, because removing old text changes the prompt. Most of the design is about doing that rarely and in batches.

## The tiers

| Tier | What it holds | Where | Status |
| :--- | :--- | :--- | :--- |
| 0 | Fixed prompt prefix: instructions, tools, `AGENTS.md` | `prefix.rs` | Built |
| 1 | Working context, append-only between sweeps | `context.rs` | Built |
| 2 | Saved notes with keyword and vector search | `store.rs`, `recall.rs`, `geometry.rs` | Built |
| 2 | Code index: definitions, callers, callees | `code.rs` | Built |
| 3 | Ledger of every message | `store.rs` | Built |
| 3 | File snapshots for undo | | Planned |
| 4 | Offline clean-up and merging of notes | | Planned |

### Tier 0: fixed prefix

The prefix is built once per session. Tools are ordered by a fixed id, JSON keys are sorted, and line endings are normalized, so the same input always gives the same bytes. If the text contains a date with a time, or a UUID, the agent prints a warning. An `AGENTS.md` over 64 KB, or one that links outside the project, is not used, and the agent says so.

### Tier 1: working context

Messages are only ever added at the end. Notes found in memory go into the user's message, not the system prompt.

Old tool output is counted as dead once it is six steps old. Each step, the dead tokens add to a running cost. When that cost reaches the price of re-reading the text that would follow a sweep, and at least 6,000 tokens are dead, all dead output is folded in one batch. A sweep also happens when at least 4,000 tokens are dead (less in a small window) and the prompt passes 75% of the window, 32K tokens, or 90% of what is left after the reply, whichever is smallest. These limits are starting values, not calibrated ones, and the method is a heuristic with no proven bound.

If the prompt still does not fit, everything before the latest step is folded, including long arguments of tool calls such as the text of a new file. Short errors, and output the model keeps asking for, go last.

The output of all tool calls in one step shares a quarter of the window. Restored text is never cut for this. If it does not fit, the model is asked to restore it in a step of its own, or to read the file in parts if it is longer than a whole step may show.

A folded message becomes one line with its turn number. The model can call `restore_turn` to get the exact text back. If it does so twice for the same source, the newest output of that source stays until nothing else is left to fold.

### Tier 2: notes

Each note has a scope, a kind (fact, process, rule or trap), a trust level and optional anchors. An anchor is the hash of a file the note depends on. If the file changes, the note is reported as stale and is not used. A note without anchors never goes stale.

The database is not inside the project, because a cloned repository could then bring its own "user" notes. It is in your user data folder: `%LOCALAPPDATA%\localforge` on Windows, `~/.local/share/localforge` elsewhere, with one folder per project path.

Recall works in four steps:

1. Search by keyword (SQLite FTS5) and by vector, and merge the two rankings.
2. Set aside stale notes.
3. Skip notes that the context already covers. A note is covered only when a visible note has the same words in the same order and is at least as trusted. Quotes, commas, a final period, the capital at the start of a sentence, and "a" instead of "the" do not count.
4. Take the best match, then fill what is left of a small token budget, balancing relevance against variety.

You can forget a note, in the app or with `localforge memory forget`. It is then no longer listed or searched, and new chats do not get it. In the app, "Undo" brings it back as it was, until the list is loaded again. The agent cannot save the same text again as the same kind of note, but you can. It can still save it in other words.

Forgetting does not erase anything. The text stays in the database on your computer, marked as retired, and chats that used the note still contain it.

Replaced notes keep an end date and a link to their replacement. So far only the library can replace a note. There is no command or tool for it, so to correct a note you forget it and add a new one.

### Trust

Levels run from untrusted external text, through agent notes and verified results, to the user's own notes. A less trusted source cannot replace a more trusted note, and untrusted text can never create a rule. The database enforces the last point as well as the code.

## Runs, chats and events

The agent is a library, `crates/localforge`, with the command line on top. The desktop app uses the same library.

- **Events.** A run reports what it does as events: the state, pieces of the reply, tool calls with their output, and token counts. The command line prints some of them as lines.
- **Live text.** Replies are read as a stream. A server that does not stream still works, but its reply shows up in one piece.
- **Stop.** One flag ends a run. It closes the connection to the model server, ends a running command with everything it started, and counts as a no to an open question. Text that had arrived stays, and every tool call gets a result, so the chat can go on.
- **Follow-ups.** A chat keeps its working context between messages, so the next message only adds to the prompt. `AGENTS.md` is read when a chat starts or is opened again, not in between.
- **Earlier chats.** A chat can be opened again from the ledger. The model then gets the latest messages and answers, in at most a quarter of the window, and no tool output. The same happens to an open chat when its messages would leave too little room for the next one and a step of tool output.

Tool output is reported as the model saw it, secrets included. Only the copy in the ledger has them removed.

## The desktop app

`crates/desktop` is a [Tauri](https://tauri.app) window over the library. The page in `ui` is plain HTML, CSS and JavaScript without a build step.

- **Page and app.** The page can call the app's commands and listen to its events, and nothing else. It cannot load anything from the internet or leave the app. The app checks each path and value that the page sends.
- **Without a window.** Settings, model finding, chats and runs are in a part that does not know Tauri, `src/core.rs` and its neighbours, so tests need no window.
- **Runs.** There is one at a time, in its own thread. The model server stays between runs and is replaced when the model settings change. A second copy of the app watches it and stops it, even if the app is killed.
- **Models.** They are found in the folders of Ollama, LM Studio and Hugging Face, and directly in the Downloads folder. No other places are searched.
- **Files.** Notes, chats, `settings.json` and a short log are in `%LOCALAPPDATA%\localforge`. The log has no chat text. The program is in `%LOCALAPPDATA%\Programs\LocalForge`. Uninstalling removes the program and leaves the first folder alone.
- **Updates.** The app looks shortly after the start and every six hours, and downloads by itself. A download counts only if it is signed with the project's key for exactly that version. It is installed when the user asks for it or closes the app, never during a run. Copies that were not installed do not update. See [Releasing](RELEASING.md).

## Differences from the original design

The project started from a longer design study. The code departs from it where testing or closer reading gave a reason to.

| Design study | Here | Why |
| :--- | :--- | :--- |
| Cone distance decides if a note is redundant | Only the words decide | Vectors barely separate "port 8080" from "port 9090", or "do" from "do not" |
| Greedy packing is within `1 - 1/e` of optimal | Bound stated as `(1 - 1/e) / 2`, and the best single note is checked too | The stronger bound does not hold for greedy choice under a token budget |
| `sqlite-vec` for vector search | Plain scan in Rust | `sqlite-vec` also scans every row, and this avoids unsafe extension loading |
| Threshold of 0.32 described as calibrated | Not used | It was tuned on synthetic vectors, not on an embedding model |
| Speedups of 30 to 51% | Not claimed | They came from simulations. See [measured results](results/cache-reuse.md) |

## Security limits

- File tools are confined to the workspace, and `.git` folders are write-protected at any depth.
- Files that other programs act on by themselves, such as `AGENTS.md`, `build.rs`, `.vscode` and `.github`, need your approval before each edit.
- Shell commands are **not sandboxed**. Each one needs approval unless you pass `--yes`, which approves every command and every edit. An approved command can do anything you can.
- Secrets are removed before text is stored, by pattern matching. That will miss some. The model still sees them if it reads the file.
- The model server listens on this machine only, with a random key for each launch. It stops when LocalForge stops, even if LocalForge is killed.

## Next

1. A real embedding model. The built-in one matches spelling, not meaning.
2. A sandbox for shell commands.
3. File snapshots and undo.
4. Offline note clean-up, with changes shown as a diff for approval.
5. A task benchmark, to find out whether memory makes the agent better or only cheaper.
