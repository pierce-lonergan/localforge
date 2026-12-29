# LocalForge

A coding agent that runs on your own machine, with a memory that stays there too.

Local models are slow at reading long prompts, and they get worse as prompts grow. LocalForge keeps the prompt stable so the server can reuse its cache, folds old tool output in batches, and saves useful notes between sessions in one SQLite file.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/app-dark.png">
  <img alt="A chat in the LocalForge app: a request as the headline, the files read and edited below it, and the answer" src="docs/images/app-light.png">
</picture>

**[Download for Windows](https://github.com/pierce-lonergan/localforge/releases/latest)** (about 5 MB). It installs without administrator rights and updates itself. The installer has no paid certificate, so Windows warns that it does not know the publisher: choose "More info", then "Run anyway".

> **Early version (0.1).** Shell commands are not sandboxed. LocalForge asks before each one, so read them.

## What it does

- **Reads, searches and edits code, and runs commands.** File access stays inside the project folder. Each command needs your approval, and so do edits to files that other programs run by themselves.
- **Reuses the prompt cache.** Text already sent does not change, except in occasional batched clean-ups.
- **Can undo a clean-up.** Folded output is kept in a ledger, and the model can ask for it back.
- **Remembers across sessions.** Notes are tied to the files they describe and are skipped once those files change. You can read them, add your own, and make it forget the wrong ones.
- **Looks up code by name.** An index answers "where is this defined" and "who calls it" without reading whole files.
- **Plans for your hardware.** It reads the model file and works out how many layers fit on your NVIDIA GPU.

## Measured results

**Prompt cache.** One scripted session of 22 steps, with a 7B model on a 12 GB card:

| How the prompt is managed | Processed by the server | Taken from cache |
| :--- | ---: | ---: |
| Never clean up | 26,172 tokens | 91.3% |
| **LocalForge** | 33,198 tokens | 87.2% |
| Clean up at every step | 115,002 tokens | 33.7% |
| System prompt changes each step | 301,997 tokens | 0.1% |

In a session this short, LocalForge processed a little more than never cleaning up, in return for a smaller prompt. [Details and limits](docs/results/cache-reuse.md).

**Coding tasks.** A 7B model is too weak for this. An earlier build with Qwen2.5-7B solved 4 of 16 runs on three small Python tasks. Larger models, including the default one, have not been measured yet.

## Get started with the app

You need two things besides the app:

1. **A program that runs models.** Install [Ollama](https://ollama.com/download). LocalForge only uses the `llama-server` that comes with it.
2. **A model** as a `.gguf` file. The app lists what Ollama, LM Studio or Hugging Face tools have already downloaded, and what is in your downloads folder.

Then start LocalForge, choose a project folder and a model, and say what needs doing. Your code and your chats stay on your computer. The app itself only goes online to look for updates, and you can turn that off in the settings.

## Get started from the command line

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
| `memory add`, `memory recall`, `memory forget` | Saves, searches and forgets notes |
| `bench-cache` | Measures cache reuse on your machine |

## Models

The default target is **Muse Glimmer 1.5 30B** (Apache 2.0). **Edge0-145B** can be used through its own server, but its licenses restrict commercial coding assistants. See [docs/MODELS.md](docs/MODELS.md).

## Learn more

- [How it works, and what is not built yet](docs/ARCHITECTURE.md)
- [Cache measurements](docs/results/cache-reuse.md)

## License

[MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE), at your option. Model weights have their own licenses.
