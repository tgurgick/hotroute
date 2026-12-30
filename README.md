# hotroute

A routing and learning service for LLM traffic. It sits beside a gateway,
chooses a model for each turn, records what happened, and tells you which
model is working best for which kind of work, using evals built from your own
sessions.

Status: a working local version. It routes, records, replays, compares and
suggests changes you can apply and undo. It has been run end to end with
Claude Code and Codex against real Anthropic and OpenAI models, on a handful
of short sessions; see "Limits" for what is not done. Design
documents: `docs/REQUIREMENTS.md` and `docs/SCHEMA.md`.

## How it fits together

```
harness (Claude Code, Codex, ...)
   |
   v
agentgateway  ---- one call per turn: "which model?" ---->  hotroute
   |                                                          |- route table (hotroute.toml)
   v                                                          |- routing engines (alias, Switchyard)
model providers                                               |- turn records on disk
                                                              |- replays, judgments, report
```

[agentgateway](https://github.com/agentgateway/agentgateway) carries the
traffic and holds the provider keys. hotroute never sees a key. It sees each
request, picks a model, and afterwards reads usage, timing and (if you turn
content capture on) the answer from the gateway's own request log.

## Quick start

You need Rust 1.96.1 or later and an agentgateway binary, v1.9.0-alpha.1 or
later (earlier releases cannot send Codex requests to Claude models).

```bash
cargo build --release
cp hotroute.example.toml hotroute.toml      # then edit models and routes
export ANTHROPIC_API_KEY=...                 # read by the gateway, not by hotroute
HOTROUTE_GATEWAY=/path/to/agentgateway ./target/release/hotroute up
```

Point a harness at the gateway and ask for a route by name as the model:

```bash
ANTHROPIC_BASE_URL=http://127.0.0.1:4700 claude --model auto
```

Then ask why a turn went where it did:

```bash
./target/release/hotroute trace          # the latest turn
./target/release/hotroute trace --list   # recent turns
./target/release/hotroute trace 01a2b8   # one turn, by the start of its id
```

## The loop

1. **Use it.** Every turn is recorded: the route asked for, the model chosen
   and why, the kind of work, tokens, cost and time, and how the tool calls
   that followed turned out.
2. **Replay.** Resend stored turns to another model. Nothing is routed and no
   tools are run; the question is what the other model would have done next.

   ```bash
   hotroute replay --route auto --task docs --to haiku --last 20
   ```

3. **Compare.** Each replay is judged against the original answer: did it
   take the same action? With a `[judge]` model set, a model also reads both
   answers, shown in a random order.
4. **Read the report.**

   ```bash
   hotroute report
   ```

   ```
   In use
     work        model     turns  tool calls that failed  average cost  median time
     docs        sonnet       41  2 of 38 (5%)            $0.0312       4.1 s

   Suggestions
     1. For docs work on route `auto`, use haiku instead of sonnet.
        Why: it did as well on 19 of 20 replayed turns, at 31% of the cost.
        Confidence: moderate (20 turns).
        Try it:  hotroute apply auto/docs/haiku     Undo:  hotroute undo
   ```

   With too few turns it says so and gives the command to gather more,
   rather than recommending anything.
5. **Apply or undo.** `hotroute apply` writes the change to `hotroute.toml`,
   keeping your comments; the running service picks it up. `hotroute undo`
   restores the file exactly.

## Commands

| Command | What it does |
|---|---|
| `hotroute up` | Starts hotroute and the gateway from one config file |
| `hotroute serve` | Starts hotroute only, for a gateway you run yourself |
| `hotroute trace [id]` | Shows why a turn was routed the way it was, and what it cost |
| `hotroute replay --to <model>` | Resends stored turns to another model and judges the answers |
| `hotroute report` | Shows what is in use, what replays found, and what to change |
| `hotroute apply <route/task/model>` | Fixes a model for a kind of work on a route |
| `hotroute undo` | Reverses the latest `apply` |
| `hotroute check` | Checks the config and lists its routes |
| `hotroute gateway-config` | Prints the gateway config hotroute would write |

## The route table

`hotroute.toml` is the route table. Save it while hotroute is running and the
next turn uses it. A file with a mistake is rejected, the reason is printed
and shown at `/healthz`, and the previous table stays in force.

Two engines:

- `alias`: a fixed name for one model.
- `libsy`: NVIDIA Switchyard's routing library. Its `auto` algorithm starts on
  the efficient model and moves to the capable one when the tool history shows
  trouble, such as the same tool failing repeatedly.

Any route can also fix a model for a kind of work, which wins over the engine:

```toml
[routes.auto.by_task]
docs = "haiku"
```

Kinds of work are `code_edit`, `debugging`, `review`, `research`, `tests`,
`docs` and `other`, assigned by simple word rules on what was last asked.

## What is recorded

Under `data_dir` (default `.hotroute/`), all append-only:

| Path | Holds |
|---|---|
| `turns/` | One line per turn: route, model, reason, evidence, kind of work, trace id |
| `served/` | What answered each turn or replay: status, tokens, cost, time |
| `signals/` | What followed: tool calls that worked or failed, a person replying, a route change |
| `runs/`, `judgments/` | Each replay and how its answer compared |
| `sessions.jsonl` | Each session, with the harness and its version |
| `state/` | Routing state per session, so decisions survive a restart |
| `blobs/` | Request and response content, only when `capture = "content"` |
| `history/` | Route table files saved by `apply`, for `undo` |

With the default `capture = "metadata"`, no prompt or response content is
written; you still get usage, cost, signals and the kind of work, but turns
cannot be replayed. With `content`, each message, tool set and system prompt
is stored once by hash, after keys and tokens are masked.

## Limits

- Lightly tested. One real run: 13 turns from Claude Code and Codex on
  Claude Sonnet and GPT, 10 of them replayed on Claude Haiku with Sonnet as
  judge, then a suggestion applied and undone. Bedrock, Vertex, Azure and
  Databricks are untested.
- The gateway cannot price every model (it had no price for Claude Sonnet 5.6
  in that run). Set `input_price` / `output_price` for those, or the report
  says the cost is not known.
- The kind-of-work classifier is word rules. It will misfile things.
- The structural judge can only rank answers where at least one calls a tool.
  Two text answers need a `[judge]` model.
- A replay asks what the model would do next on one turn. It does not run
  tools or continue the session.
- Prices set in the config do not price cached tokens separately, so they
  overstate the cost of cached requests.
- With `capture = "content"`, the gateway's own log also stores prompts.
- Only Switchyard's `auto` algorithm is available.
- Two turns of one session arriving at once can race on the session's state.
- The gateway only recognises session ids shaped like a UUID.
- `hotroute up` does not download the gateway. If hotroute is killed with
  `kill -9`, the gateway keeps running.
- Local, single-user only: no sign-in, budgets, Postgres or object storage.

## Tests

```bash
cargo test
```

## License

Apache-2.0.
