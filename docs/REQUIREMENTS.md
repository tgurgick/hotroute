# hotroute — requirements (draft 5)

Date: 2026-12-27. Status: draft for review. Nothing here is built yet.
Draft 2 folds in a source review of agentgateway (commit 86fef7a) and
Switchyard (v0.5.0, commit 718e0ef). Nothing was built or run for that
review. Draft 3 adds the results of a hands-on spike (see "Spike results").

## What it is

hotroute is an open-source gateway, written in Rust, that sits between any
coding harness or application and any model provider. It routes each session
to a model, records what happened, and **learns which model works best for
each kind of work you do, then explains the evidence and lets you tune the
choice.**

The gateway is the delivery vehicle. The learning loop is the product.

## Principles

1. **Harness and model agnostic.** Nothing in the core knows about one
   harness or one vendor. Both are adapters.
2. **Evidence before change.** No route changes on a hunch. Every change is a
   proposal with data behind it, tested on your own traffic, and undoable.
3. **Explain, don't just decide.** Every recommendation says what is working,
   why, how sure we are, and what it would cost to be wrong. No opaque
   scores.
4. **One binary, two modes.** Local mode for one person with no database.
   Org mode for a company. Same route table format, same event schema.
5. **The hot path stays hot.** Routing, logging and learning never delay the
   response more than the stated budget, and a failure in any of them
   degrades to a simpler route rather than an error.
6. **Private by default.** Prompt and response text is not stored unless the
   owner turns it on. Learning must work from metadata and outcome signals
   alone, and get better when content capture is allowed.

## What we build on

| Piece | Use | Note |
|---|---|---|
| NVIDIA Switchyard `libsy` (Rust, Apache-2.0, beta) | Per-turn routing algorithms: stage, classifier, composite, sub-agent | Pre-1.0. Pin the version and wrap it behind our own engine interface. |
| Switchyard translation crate (alpha) | Candidate for wire-format translation | Evaluate before relying on it. |
| LiteLLM | Public model price and capability data; config import so LiteLLM users can migrate; optional upstream for long-tail providers | It is Python, so it is not embedded. Check its license before reusing anything beyond the public data file. |
| bench (own, Node) | Judges, metrics, confidence intervals, human grading | Talks to hotroute only through the event log. |
| shadowline (own) | Reference for hot/cold split, sampler, log contract | Not the code base. |

| agentgateway (Rust, Apache-2.0, Linux Foundation) | The data plane: provider adapters, cloud identity, format translation, keys, budgets, session detection | Run unmodified. It is not usable as a library (unpublished crates, no custom-routing hook). |

## Architecture decision (proposed)

hotroute is the **routing and learning service beside a gateway**, not a
gateway rewrite.

```
harness ──▶ agentgateway ──▶ provider
                │  ▲
     decision   ▼  │ model
             hotroute  ◀── request events (OTLP or log store)
```

- agentgateway asks hotroute which model to use for each turn, through its
  existing HTTP callout. Upstream already ships this pattern against
  Switchyard's demo server; hotroute takes that server's place.
- hotroute embeds `switchyard-libsy`, `switchyard-protocol` and
  `switchyard-translation`, pinned to one exact version, behind its own
  engine interface.
- hotroute owns what neither project has: the route table, session pins and
  routing state in an external store, shadow and replay, evals, and the
  explanations.
- The decision API is the boundary. Any gateway that can call out per
  request can use hotroute, so the project is gateway agnostic as well as
  harness and model agnostic.

Why not our own data plane: agentgateway already covers section A almost
entirely, including Databricks, Bedrock, Vertex and Azure with cloud
identity. Rebuilding that buys nothing the learning loop needs.

Costs of this choice:

- Two processes, not one binary. `hotroute up` must start and configure the
  gateway so it still feels like one tool.
- One extra local network hop per turn. Unmeasured.
- We depend on agentgateway's callout feature and its release pace; it makes
  no API stability promise.
- If owning the gateway later becomes the point, the decision API lets us
  swap the data plane without touching the learning loop.

Findings that shape the requirements:

- **Shadowing is ours.** agentgateway's request mirror drops the body, so it
  cannot copy a request to another model. hotroute receives the full request
  in the callout and replays it itself.
- **Routing state must be externalised.** libsy keeps session state in an
  in-process map when it is given a session id. For more than one replica,
  hotroute loads and saves state under its own key and does the pinning
  itself. Stage, composite and escalation routing work this way; a few
  classifier and advisor modes do not and need hotroute-side pins.
- **Sub-agent routing needs harness headers.** It is detected from headers
  sent by Claude Code (2.1.139 or later) and Codex, not inferred from
  content. Other harnesses need a header set for them.
- **Switchyard has no reusable eval library.** Its tuning tool is a Python
  script that scores one routing choice per task and does not replay a
  session. The learn-and-explain loop is open ground.
- **Translation gaps to know about.** No native Gemini format in Switchyard's
  translation crate; agentgateway streams Gemini only through Google's
  OpenAI-compatible endpoint and rejects Responses requests that rely on
  stored server-side state.
- **Session and sub-agent headers can be spoofed.** Authenticate or strip
  them at the edge.
- **Build needs Rust 1.96.1 or later.**

## Requirements

Release tags: **L** = local mode (first release), **O** = org mode
(second release), **X** = later.

### A. Gateway

Mostly provided by agentgateway under the proposed architecture. These stay
as requirements on the whole system and become acceptance tests, not code we
write. A7 and A8 apply to hotroute's own route table and decision call.

| ID | Requirement | Rel |
|---|---|---|
| A1 | Accept Anthropic Messages, OpenAI Chat Completions and OpenAI Responses requests, streaming and non-streaming | L |
| A2 | Serve any accepted format from any backend, translating tool calls, images and streaming events both ways | L |
| A3 | Pass-through mode: forward untouched when format and backend already match | L |
| A4 | Backends: Anthropic, OpenAI, AWS Bedrock, Google Vertex AI, Azure OpenAI / AI Foundry, Databricks model serving, any OpenAI-compatible endpoint | L (first three + compatible), O (rest) |
| A5 | Fallback chains, per-backend health tracking, timeouts, retry only before the first byte reaches the client | L |
| A6 | Session identity across turns, so a session can be pinned to a model and keep its prompt cache warm | L |
| A7 | Route table is a versioned file, swapped atomically with no restart and no dropped requests | L |
| A8 | Added latency budget: target under 5 ms at p99 excluding any classifier call; classifier calls have a deadline and fall back to a fixed mapping | L |
| A9 | Stateless data plane that scales horizontally; keeps serving the last good route table if the control plane is down | O |

### B. Harness support

| ID | Requirement | Rel |
|---|---|---|
| B1 | `hotroute setup <harness>` writes the base URL, sign-in and default route for a tool; first targets Claude Code, Codex, Cursor, Gemini CLI | L |
| B2 | Harness is detected and recorded per request, never required by the core | L |
| B3 | Sub-agent requests are recognised and can be routed separately from the main session | L |
| B4 | Generic SDK use: any app that can set a base URL and a key works | L |

### C. Routing

| ID | Requirement | Rel |
|---|---|---|
| C1 | Named routes. A route is an engine plus a model set plus limits | L |
| C2 | Engines are pluggable: fixed alias table, libsy algorithms, external router (for example Databricks) | L (first two), O |
| C3 | Every response can be traced: request read, how it was classified, which rule fired, model picked, backend served, overhead added | L |
| C4 | Manual override per session, recorded as a signal (see D2) | L |
| C5 | Model sets per user, team or workload | O |

### D. Learning loop (the core of the product)

| ID | Requirement | Rel |
|---|---|---|
| D1 | Classify each session by task type and size, cheaply, once per session | L |
| D2 | Collect outcome signals without asking: tool failures, retries, regenerations, manual model switches after an automatic pick, abandoned sessions, and where linked, tests passing or a change being merged | L |
| D3 | Collect explicit signals: thumbs, and a short grading queue | L |
| D4 | **Evals as you go.** Sampled real sessions become replay cases, grouped by task type. A case enters the trusted set only after a person approves it | L |
| D5 | Shadow and replay: run a candidate route against copies of real sessions; only the live route's answer is served | L |
| D6 | Judges are provisional until calibrated against human grades; results say so until then | L |
| D7 | Per task type, compute quality, cost and speed per model with sample size and confidence interval; never name a winner below a minimum sample | L |
| D8 | Regret measures: how often a cheaper pick should have gone up a tier, and how often a person overrode the pick | L |
| D9 | Canary a change on a share of traffic and roll back automatically if targets are missed | O |

### E. Teach and tune

| ID | Requirement | Rel |
|---|---|---|
| E1 | "What is working for you": per task type, the model you use, the best fit, and the evidence in one plain sentence (for example: tests score 94 on the small model and 95 on the large one, at a sixteenth of the cost, over 212 sessions) | L |
| E2 | Every recommendation shows why, how sure, what it saves or costs, and what would change the answer | L |
| E3 | A recommendation is a proposed diff to the route table. Flow: propose, test on your traffic, apply, undo | L |
| E4 | "Why this model?" available on any single response | L |
| E5 | Tuning controls a person can reason about: quality floor, cost ceiling, speed preference per task type. No hidden weights | L |
| E6 | Nothing is applied automatically unless the owner opts in, per route | L |
| E7 | Team and company roll-ups of the same view | O |

### F. Record

The record format is specified in [SCHEMA.md](SCHEMA.md). hotroute keeps its
own record because the gateway's request log is not replayable: it drops
tool definitions, sampling settings and the original request format.

| ID | Requirement | Rel |
|---|---|---|
| F1 | One event per request in a versioned schema: route, classification, model, backend, tokens, cost, time to first token, cache share, checks | L |
| F2 | Written off the hot path; a slow or full log never blocks a response | L |
| F3 | Local mode stores to files; org mode to Postgres plus object storage | L, O |
| F4 | OpenTelemetry export | O |
| F5 | Admin actions are logged the same way as requests | O |
| F6 | When content is captured, the stored request rebuilds into JSON equal to what the harness sent; otherwise only metadata is stored | L |
| F7 | Content is stored once by hash, so a turn adds only what is new to the session | L |
| F8 | Each turn records the routing decision with its reason and evidence, and the route table version in force | L |
| F9 | A stored turn can be resent to a candidate model through the gateway, bypassing routing, charged to an experiment budget, and not re-captured as live traffic | L |
| F10 | Tools are never executed during replay; a run answers one step from a fixed history | L |
| F11 | Bodies go to the cloud's object store, encrypted per tenant, with retention by lifecycle rule; approved eval cases are exempt until retired | O |
| F12 | Export to Parquet for a warehouse or lakehouse | O |

### G. Limits

| ID | Requirement | Rel |
|---|---|---|
| G1 | The gateway holds provider credentials; callers use gateway-issued keys | L |
| G2 | Budgets per key; when a budget runs low, move down a tier before refusing | L |
| G3 | Budgets per team and company; rate limits | O |
| G4 | Every change to a route, budget or rule is proposed, reviewed by a second person, and undoable | O |
| G5 | Policy rules are testable: a set of scenarios must pass before a rule change applies | O |

### H. Security

| ID | Requirement | Rel |
|---|---|---|
| H1 | Detect and mask keys and tokens in requests before they are stored | L |
| H2 | Content capture is off by default and set per user or team | L |
| H3 | Sign-in through the company identity provider; roles for admin, finance, security reviewer, team lead | O |
| H4 | Stored content is visible only to its sender; reviewer access is a logged, time-limited request | O |
| H5 | Deletion requests for stored content | O |
| H6 | Cloud credentials come from workload identity (IAM roles, service accounts, Entra ID, Databricks OAuth), not static keys | O |

### I. Surfaces

| ID | Requirement | Rel |
|---|---|---|
| I1 | CLI with the full verb set: send, trace, compare, propose, test, apply, undo, switch | L |
| I2 | Local admin API; every surface is a client of it | L |
| I3 | Desktop palette on a global hotkey: switch a route, start a workflow or agent, ask "what is working" | X |
| I4 | Web console | O |
| I5 | Voice input for the palette | X |

### J. Deployment

| ID | Requirement | Rel |
|---|---|---|
| J1 | One command on macOS and Linux: `hotroute up` starts hotroute and the gateway and works with no config beyond one provider key | L |
| J2 | Container image and Helm chart that run on EKS, GKE and AKS | O |
| J3 | Published load test with the overhead figures from A8 | O |
| J4 | Apache-2.0 license from the first commit | L |

## Not in scope

- A hosted marketplace or reselling model access.
- Training or fine-tuning models.
- Agent orchestration beyond starting a workflow from the palette.

## Open decisions

1. **Architecture decision.** The spike supports it, including with real
   Anthropic and OpenAI traffic; awaiting sign-off.
2. **State store.** Files in local mode; Postgres or Redis in org mode.
3. **Task taxonomy.** Start with a fixed list (code edit, debugging, review,
   research, tests, docs, other) or let it be learned per user.
4. **What counts as quality with content capture off.** Outcome signals
   alone may be too weak for some task types.
5. **Repo.** This folder is new and has no git history; the older empty
   `hot-routes` folder is untouched.

## Spike results (2026-12-27)

Setup: agentgateway in front of a local mock provider on one laptop, with
the model chosen by an external decision service. Test kit is in `spike/`.
No real provider was called and no real credentials were used.

Confirmed:

- **The decision call works for all three request formats.** The gateway
  forwards the full request body, the request path and the detected session
  id; the service returns a model name. Works on the stable release (v1.8.1).
- **Switchyard's real decision server works in that seat.** In chat,
  Messages and Responses format alike, a plain question went to the small
  model and a conversation with a repeated tool failure went to the large
  one. Its reply carries the algorithm and evidence, which is raw material
  for the "why" explanations.
- **Added time per turn is small.** Sequential requests, median:

  | Request body | Fixed model | Stub decision | Switchyard decision |
  |---|---|---|---|
  | Tiny | 0.16 ms | 0.29 ms | 0.33 ms |
  | 300 KB | 1.34 ms | 2.75 ms | 3.31 ms |

  At the 99th percentile the Switchyard route measured 0.51 ms (tiny) and
  3.99 ms (300 KB). So the A8 target of under 5 ms holds here for the
  no-classifier path. This is a floor: localhost, a mock provider, one
  machine. At 16 concurrent requests the mock itself became the bottleneck,
  so those figures are not usable.
- **Real harnesses work end to end against the mock.** Claude Code (61 KB
  request, 21 tools) and Codex 0.142.5 (68 KB Responses request) both ran
  through the decision route with a dummy key; session ids were detected for
  both; a streamed tool call was executed by each harness and its result
  came back through the gateway.
- **Config hot reload works.** Models and routes added to the file took
  effect without a restart.

Found along the way:

- **Codex to Claude needs agentgateway 1.9.** On v1.8.1 a Responses request
  cannot be served by an Anthropic backend ("unsupported conversion"). It
  works on v1.9.0-alpha.1, which is a pre-release.
- **Chat-only backends must be declared as such.** With the plain `openAI`
  provider the gateway sends Messages and Responses requests upstream as
  Responses. A backend that only speaks chat completions needs the `custom`
  provider with its formats listed.
- **Provider-hosted tools are dropped across formats.** Codex's built-in
  web search tool is removed, with a warning, when the request is converted
  to chat format.
- **Both harnesses warn about unknown model names** such as `auto`. The
  setup command (B1) should register model metadata or use a known alias.
- **A bare `x-session-id` header was not picked up** in either release
  tested; vendor headers were. hotroute should set the session expression
  explicitly for other harnesses.

### Real provider run

Same setup with real Anthropic and OpenAI backends (agentgateway
v1.9.0-alpha.1, Switchyard 0.5.0 Auto routing). 16 requests in total.
Each harness was asked to run a shell command and report the output.

| Harness | Route served by | Tool round trip | Prompt cache on turn 2 |
|---|---|---|---|
| Claude Code | Claude (native) | Worked | Read 22,264 of 22,386 input tokens |
| Claude Code | OpenAI (translated) | Worked | Read 12,544 of 12,777 |
| Codex | OpenAI (native) | Worked | Read 17,920 of 18,153 |
| Codex | Claude (translated) | Worked | **None read** |

- **Escalation works on live traffic, and shows its cost.** In one Claude
  Code session where the same tool call kept failing, Switchyard served two
  turns on the small model, then switched to the larger one with the reason
  `repeated_failure` and held it. The switch forced a full cache rewrite
  (22,795 tokens written, none read) before caching resumed on the next
  turn. This is the trade-off the explanations in section E must show.
- **Codex on Claude runs uncached by default.** Responses requests carry no
  cache markers, so nothing was cached on the Claude side. agentgateway has
  a prompt-caching policy that adds markers; it was not tested. Without it
  this route costs far more than it should.
- **Codex's built-in web search is dropped on the Claude route**, with a
  warning, as on chat-only backends.
- **The gateway's record has what the learning loop needs:** model asked
  for, model served, tokens in and out, cache read and written, time to
  first token, finish reason and session id.
- Time to first token through the gateway was 0.5 to 1.6 s on these
  requests. There was no direct-to-provider baseline, so this says nothing
  about gateway overhead.

## Not yet verified

- The items still open in SCHEMA.md. The join between hotroute's record and
  the gateway's is settled: both carry the same trace id.
- Bedrock, Vertex, Azure and Databricks backends (no credentials here).
- agentgateway's prompt-caching policy for the Codex-on-Claude route.
- Thinking blocks across a mid-session model switch, beyond the one
  session above, which did not error.
- Latency under load, and with a classifier call in the decision.
- Sub-agent requests from a real multi-agent session.
- agentgateway's release cadence and how stable the callout config is.
