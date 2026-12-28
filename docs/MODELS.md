# Models

LocalForge talks to any server with an OpenAI-compatible chat endpoint, so the model can be swapped. Facts below were checked on the publishers' pages on 28 December 2026.

| | Muse Glimmer 1.5 30B | Edge0-145B |
| :--- | :--- | :--- |
| Role here | Default target | Optional |
| Kind | Dense, 52 layers | Mixture of experts, about 10B active per token |
| License | Apache 2.0 | Edge0 Community 1.0 and Qwen Community 1.0 |
| Commercial coding assistant | Allowed | Needs separate permission under both licenses |
| Download | 15.7 GB (Q4_K GGUF) | 106 GB |
| Server | llama.cpp | Edge0's own engine |
| Tried with LocalForge | Not yet | Not yet |

## Muse Glimmer 1.5

Files: [meta-models/Muse-Glimmer-1.5-30B-GGUF](https://huggingface.co/meta-models/Muse-Glimmer-1.5-30B-GGUF)

```
localforge plan
localforge run "fix the failing test" --gguf Muse-Glimmer-1.5-30B-INT4-Q4_K.gguf
```

- **12 GB cards cannot hold it.** With about 10 GB of VRAM free, the planner puts 34 of 52 layers on the GPU and about 6 GB on the CPU. This is an estimate from the model card. The real file will give exact numbers.
- Three of every four layers see only the last 2,048 tokens. The cache stays small, but the server cannot rewind it freely, so LocalForge turns on context checkpoints.
- Meta recommends temperature 1.0. The LocalForge default is 0.2, so pass `--temperature 1.0`.

## Edge0-145B

Files: [Edge0/Edge0-145B-q3k](https://huggingface.co/Edge0/Edge0-145B-q3k)

Start Edge0's server, then:

```
localforge run "fix the failing test" --url http://127.0.0.1:8000 --model edge0_145b
```

- Edge0 reports 22 to 24 tokens per second with VRAM capped at 12 GB and RAM at 20 GB. That was a 24 GB card with a cap, not a real 12 GB card.
- We found no documentation for tool calling, which the agent needs. Check that first.
- Its licenses restrict **commercial coding assistants**, including ones that run on the user's own device. Personal use is allowed. Read both licenses before building a product on it.
