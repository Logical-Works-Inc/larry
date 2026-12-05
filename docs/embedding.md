---
type: Guide
title: Embed Larry
description: How a product runs a Larry session in-process with embed::run and a Host, or from any language with larry run.
resource: /docs/embedding.md
tags: [larry, embed, guide, larry-run]
generated: {by: claude-code, at: 2026-12-01}
verified: {by: claude-code, method: the embed sims, the larry run journeys and tests/embed_docs.rs, 2026-12-01}
status: public-alpha
stale_after: 2027-03-01
sources: [larry#882, larry#884, larry#889, ADR 0241, ADR 0242, "https://jsonlines.org/"]
---

# Embed Larry

Larry runs a coding session for you: the model asks for a step, you say yes or no, Larry runs it.
You get the same session as bare `larry` and `larry acp`, through one of two doors:

- **Rust, in-process:** `embed::run` and one `Host` trait. This is how moo embeds Larry.
- **Any language:** start `larry run <instruction>`, read JSON lines, write `y` or `n` lines.

## The rules you can count on

1. Each step runs in a confined copy of the folder, never in the folder (ADR 0182).
2. A step runs only when your host says yes. No answer is a no.
3. The folder changes only when your host says yes to the final change.
4. The session ends with a report, sealed under your state directory's key. `larry verify` checks it.
5. Your host can cancel. Larry stops the model call and runs no next step.

## Rust

Add the crate. The package is `lgwks_larry`; name it `larry` in your manifest.

```toml
[dependencies]
larry = { package = "lgwks_larry", version = "0.0.5" }
```

Write a host. Only `approve` is required.

```rust
use larry::embed::{self, Host};
use larry::executor::{ExecError, Settings, process_env};

struct ReadOnly;

impl Host for ReadOnly {
    fn approve(&mut self, _step: usize, command: &str) -> bool {
        command.starts_with("read ")
    }
}

fn session() -> Result<&'static str, ExecError> {
    let settings = Settings::from_env(process_env()?)?;
    let folder = std::env::current_dir().map_err(ExecError::Input)?;
    Ok(embed::run("Summarize README.md", &folder, &settings, &mut ReadOnly)?.stop)
}
```

| `Host` method | When Larry calls it | Default |
|---|---|---|
| `approve(step, command)` | Before each step. `true` runs it. | required |
| `event(event)` | For each thing the session did: `Started`, `Finished`, `Drafted`, `Message`, `Handed`. | ignore |
| `apply(diff, summary)` | Once, at the end, with the whole change. `true` writes it to the folder. | `false` |
| `cancelled()` | While the model writes and before each step. | `false` |

`run` returns an `Outcome`: `stop` is `end_turn`, `max_turn_requests`, `refusal` or `cancelled`.
`refusal` holds the reason. `report` is the sealed report. A refusal before the session starts is an
`ExecError`: an empty instruction, a folder Larry cannot confine, a missing setting.

## Any language: `larry run`

```sh
printf 'y\ny\n' | larry run "Create hello.txt with the word hello"
```

Larry writes one JSON object per line on stdout. Answer each ask with one line on stdin.

| Line | Fields | You answer |
|---|---|---|
| `approve` | `step`, `command` | one line |
| `started` | `step`, `command` | nothing |
| `finished` | `step`, `observation`, `passed` | nothing |
| `drafted` | `text`: the reply the model is writing | nothing |
| `message` | `text`: the model's summary, or why it stopped | nothing |
| `apply` | `summary`: files changed, `diff`: the whole change | one line |
| `handed` | `line`, `applied` | nothing |
| `other` | none: an event a newer Larry adds. Skip it. | nothing |

The last line has no `event`: it is `{"stop", "refusal", "report"}`.

- `y` or `yes` runs. Anything else declines. So does end of input, and an answer past 64 bytes.
- The run ends with exit 0 only on `end_turn`. It ends with exit 1 on any other stop, and on a refusal
  before the start (the reason is on stderr).
- If Larry cannot write stdout or read stdin, every later ask declines and the run exits 1.

## Settings

Both doors read the environment, like every Larry door.

| Variable | What it holds |
|---|---|
| `LARRY_STATE_DIR` | A directory you own: the ledger, the keys and the reports. |
| `LARRY_POLICY` | At least `file.read,file.write,process.spawn,model.invoke,net.egress`. |
| `LARRY_MODEL_URL`, `LARRY_MODEL`, `LARRY_MODEL_KEY` | The model, or use a stored route (`larry route add`). |
| `HOME` | Must be outside `LARRY_STATE_DIR`: the journal key lives under it. |

## Limits

- A session takes at most its step bound, then stops as `max_turn_requests`.
- Three replies Larry cannot read stop it as `refusal`.
- The change offered to `apply` is at most 1 MiB. A larger change is never applied.
- Before each step Larry writes a checkpoint; `larry task [<task_id>]` lists or shows it (ADR 0244).
- Confinement: macOS `sandbox-exec`; Linux Landlock and seccomp through `setpriv`. A host that cannot
  confine refuses and runs nothing.

## Proof

`embed::sim` and `run_cli::sim` drive the host and the door per seed; `headless_run.rs` journeys run the
shipped binary; `tests/embed_docs.rs` fails when this guide misses an event `larry run` prints.
