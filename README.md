# LocalForge

A coding agent that runs on your own machine, with a memory that stays there too.

Local models are slow at reading long prompts, and they get worse as prompts grow. LocalForge keeps the prompt stable so the server can reuse its cache, folds old tool output in batches, and saves useful notes between sessions in one SQLite file.

> **Early version (0.1).** The agent works from the command line and has been tried with small local models. Shell commands are not sandboxed. There is no desktop app yet.

## What it does

- **Reads, searches and edits code, and runs commands.** File access stays inside the project folder. Each command needs your approval, and so do edits to files that other programs run by themselves.
- **Reuses the prompt cache.** Text already sent does not change, except in occasional batched clean-ups.
- **Can undo a clean-up.** Folded output is kept in a ledger, and the model can ask for it back.
- **Remembers across sessions.** Notes are tied to the files they describe and are skipped once those files change.
- **Looks up code by name.** An index answers "where is this defined" and "who calls it" without reading whole files.
- **Plans for your hardware.** It reads the model file and works out how many layers fit on your NVIDIA GPU.

## Measured results

RESULTS_PLACEHOLDER

## Get started

You need [Rust](https://rustup.rs) 1.91 or newer, a C compiler, and `llama-server` from [llama.cpp](https://github.com/ggml-org/llama.cpp). On Windows, the copy that ships with Ollama is found automatically.

```
git clone https://github.com/pierce-lonergan/localforge
cd localforge
cargo install --locked --path crates/localforge

localforge doctor
localforge plan --gguf model.gguf
localforge run "add a test for the parser" --gguf model.gguf --workspace path/to/project
```

To use a server that is already running, replace `--gguf model.gguf` with `--url http://127.0.0.1:8080`. Do this if your GPU is not from NVIDIA: with `--gguf`, LocalForge only finds NVIDIA GPUs and otherwise puts the whole model on the CPU.

| Command | What it does |
| :--- | :--- |
| `doctor` | Shows your RAM, GPU and model server |
| `models` | Lists the models we looked into, with licenses |
| `plan` | Shows how a model would be split between GPU and CPU |
| `run` | Gives the agent a task |
| `index` | Builds the code index |
| `memory add`, `memory recall` | Saves and searches notes |
| `bench-cache` | Measures cache reuse on your machine |

## Models

The default target is **Muse Glimmer 1.5 30B** (Apache 2.0). **Edge0-145B** can be used through its own server, but its licenses restrict commercial coding assistants. See [docs/MODELS.md](docs/MODELS.md).

## Learn more

- [How it works, and what is not built yet](docs/ARCHITECTURE.md)
- [Cache measurements](docs/results/cache-reuse.md)

## License

[MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE), at your option. Model weights have their own licenses.
