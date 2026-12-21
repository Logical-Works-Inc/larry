---
type: Design
title: Candidate architecture
description: The parts of real-time computer use in Larry, each with its candidates, the chosen one and the measurement that reverses it.
resource: /docs/candidate-architecture.md
tags: [larry, architecture, candidates, computer-use]
generated: {by: claude-code, at: 2026-12-15}
verified: none
reviewed: {by: claude-code, method: read against the sources below on 2026-12-15; nothing here is built or measured by us}
status: proposed
stale_after: 2027-03-15
sources: [Director order 2026-12-15, larry#969, "https://openai.com/index/meet-skydive/", "https://deploymentsafety.openai.com/gpt-6-1-terra/skydive", "https://github.com/walidboulanouar/freefall", "https://github.com/EschatiaLabs/localdive", "https://github.com/saadkamal/opensky", "https://github.com/icodehq/icode-dive"]
---

# Candidate architecture

This page draws real-time computer use: a person speaks or types, and Larry sees the screen and acts, with an intent, an authorization and a receipt for every action. Inside our own apps the in-app dock, Rocco, does the same job silently through the app's own commands (larry#969).

```mermaid
graph LR
  N1["Frontends: terminal, lines, embed, Mac app"] --> N2["Drive loop"]
  N14["Ears: speech to text"] --> N2
  N9["Eyes: screen frames"] --> N2
  N10["Tree: accessibility elements"] --> N2
  N12["Take-over: the person's input"] --> N2
  N2 --> N6["Instant path: no model"]
  N2 --> N8["Model route: frames to a model"]
  N2 --> N7["Decider: small model"]
  N6 --> N3["Command grammar"]
  N8 --> N3
  N3 --> N5["Safety rules"]
  N5 --> N4["Gate: grant, pause, receipt"]
  N4 --> N11["Hands: press, click, type"]
  N4 --> N13["Overlay: point, draw, pause"]
  N10 --> N11
  N2 --> N15["Timing record"]
  N16["Rocco chain"] --> N17["App command registry"]
  N16 --> N2
```

| Node | Part | Owner | Candidates | Chosen | Reverses when | ADR |
|---|---|---|---|---|---|---|
| N1 | Frontends | Larry | terminal and line protocol only; a Mac app with the overlay; both over one session API | both over one session API | 1 frontend needs a call `embed::Host` cannot carry | owed by larry#1009 |
| N2 | Drive loop | Larry | a port of `freefall`'s planner loop onto `lgwks_runtime` (about 6,000 Python lines: estimate); an outside clone through MCP (0 lines ported, a Python process beside Larry); a loop written from nothing | a port onto `lgwks_runtime` | first action p50 over 2 times the same model through `freefall` on the same 20 tasks | owed by larry#991 |
| N3 | Command grammar | Larry | one command per line, acted on as it streams; JSON tool calls, acted on after the reply ends | one command per line | over 1 malformed line in 100 on the task set | owed by larry#976 |
| N4 | Gate | Larry | ask on every action; a session grant scoped to named apps with a pause on irreversible actions; no ask | a session grant with a pause | 1 irreversible action runs with no pause in the simulations | owed by larry#994 |
| N5 | Safety rules | Larry | typed rules before the gate; a second model as monitor; both | typed rules, with the decider on risk | the rules miss 1 seeded hostile case a monitor catches | owed by larry#996 |
| N6 | Instant path | Larry | a fixed grammar with no model call (one open alternative: 266 ms from speech to pixels); every request to the model | a fixed grammar | under 20% of requests on the task set take it | owed by larry#998 |
| N7 | Decider | Larry | a small local model read by first-token probability; the planner model (`freefall`, single run: 2,619 ms to first text against 736 ms for 5 judgments on a decision endpoint); rules only | a small local model | 5 judgments on one frame take over 736 ms | owed by larry#999 |
| N8 | Model route | Larry | a local vision model; a hosted live audio and video model; either, chosen by `larry route` | either, chosen by route | local first action p50 over 1,000 ms on a 24 GB Apple Silicon machine | owed by larry#978 |
| N9 | Eyes | logicalworks-crates | changed frames from the OS capture API; a screenshot per step; the accessibility tree alone | changed frames | capture to frame p95 over 50 ms at 1280 by 720 | owed by larry#979 |
| N10 | Tree | logicalworks-crates | the accessibility tree first, vision as fallback; vision only | the tree first | the tree names under 80% of targets on the task set | owed by larry#980 |
| N11 | Hands | logicalworks-crates | accessibility actions first, input events as fallback; input events only | accessibility first | command to posted input p95 over 50 ms | owed by larry#981 |
| N12 | Take-over | logicalworks-crates | an input tap plus Escape twice; a stop hotkey only | an input tap plus Escape twice | 1 agent event is posted over 100 ms after the person's input | owed by larry#982 |
| N13 | Overlay | logicalworks-crates (Drishti) | a click-through window kept out of capture; terminal status only | a click-through window | the overlay is in 1 captured frame | owed by larry#983 |
| N14 | Ears | logicalworks-crates | Kyutai STT on candle (word by word); Whisper on candle (finished chunks); the OS dictation call | Kyutai STT on candle | the model download is over 2 GB, or a cold build grows by over 180 s | owed by larry#973 |
| N15 | Timing record | Larry | six clocks per action in the journal; one total per task | six clocks per action | the record adds over 1 ms to an action at p95 | owed by larry#1011 |
| N16 | Rocco chain | Rocco, the in-app dock | the app's own commands in a chain, with no pixels; pixel computer use over our own app | the app's own commands | over 10% of requests on the task set need a control no command covers | owed by larry#1014 |
| N17 | App command registry | Rocco, the in-app dock | typed commands with arguments and an effect class; argument-free picks | typed commands | 1 chain on the task set needs an argument the type cannot carry | owed by larry#977 |

## How to read it

- No row is measured by us. A number in the Candidates column is published by the project it names (READ). A number in the Reverses column is a target (TARGET) until the issue in the last column measures it.
- The issue in the last column measures its candidates and writes the node's ADR with status proposed. Nothing a row decides ships before the Director accepts that ADR.
- N4 changes authority, so it needs the Director's order (GOVERNANCE.md, change control).
- N9 to N14 need low-level system calls, which this repository forbids. They live in logicalworks-crates, behind one safe desktop API with a seeded fake desktop (larry#974).
- The frontier is OpenAI Skydive: about 2 minutes per OSWorld 2.1 task, published 2026-12-14. The matched run is larry#1012.
- What would Apple do: each app publishes its actions and the assistant calls them (N16, N17). Pixels and the accessibility tree are the fallback for apps that publish nothing (N9 to N11).
