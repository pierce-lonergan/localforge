# Cache reuse, measured

This measures how much of each prompt a real server could take from its cache, for four ways of managing the prompt. It does not measure whether answers get better.

## Result

One scripted session of 22 steps:

| Strategy | Prompt tokens sent | Processed by the server | Taken from cache | Largest prompt | Clean-ups |
| :--- | ---: | ---: | ---: | ---: | ---: |
| Append only, never clean up | 302,184 | 26,172 | 91.3% | 26,175 | 0 |
| **LazySweep** (what LocalForge does) | 260,193 | 33,198 | 87.2% | 22,587 | 1 |
| Clean up at every step | 173,521 | 115,002 | 33.7% | 9,961 | 15 |
| Append only, but the system prompt changes each step | 302,328 | 301,997 | 0.1% | 26,182 | 0 |

## What it shows

- **A changing system prompt is the most expensive mistake.** One changed line near the top made the server read almost everything again, more than 11 times as many tokens as append only.
- **Cleaning up at every step is expensive too.** The prompt is smallest, but the server processed 3.5 times as many tokens as with LazySweep.
- **In a session this short, LazySweep did not save work.** It processed 27% more than never cleaning up. What it bought was a prompt that was 14% smaller at its peak.

LazySweep is meant for longer sessions. Append only would have run out of this window after about five more steps. How much it helps there has not been measured.

## Setup

- Qwen2.5-7B-Instruct (Q4_K_M) on an RTX 5070 with 12 GB, all layers on the GPU
- `llama-server` as shipped with Ollama 0.40.25, on Windows 11
- A window of 32,768 tokens with a KV cache in 8 bits
- 28 December 2026, LocalForge 0.1.0

Each step adds one tool call and made-up code, together about 1,200 tokens. The model's answers are ignored, so every strategy gets the same session.

Times are left out, because the computer was busy with other work. The token counts do not depend on that: a second run gave the same numbers, apart from 3 processed tokens in one row.

## Try it on your machine

```
localforge bench-cache --gguf model.gguf --steps 22 --json result.json
```
