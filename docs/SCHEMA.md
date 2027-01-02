# hotroute — capture and replay schema (draft 2)

Date: 2026-12-27. Status: proposal. Nothing here is built.
Draft 2 settles the open questions from draft 1; see "Decisions" at the end.

This is the record hotroute keeps so it can shadow-test, replay, judge and
explain. It exists because the gateway's own request log is built for
observability: it drops tool definitions, sampling settings and the original
request format, so a stored turn cannot be resent to another model.

## Rules

1. **Lossless or absent.** If content is captured, the stored request must
   rebuild into JSON equal to what the harness sent. If capture is off, only
   metadata is stored. There is no lossy middle.
2. **Append-only.** Records are never edited. Corrections are new records.
3. **Mask before hashing or storing.** Keys and tokens are replaced before
   anything is written, so a secret never becomes a blob or a hash.
4. **No headers, no credentials, ever.** Only named, allow-listed header
   values (session id, agent id, harness name and version) are kept.
5. **Versioned.** Every record carries `schema`. A field change is an API
   change.
6. **Same shape in both modes.** Local mode writes JSONL files and a blob
   folder. Org mode writes Postgres rows and an object store. Field names
   and meanings are identical.
7. **Owner-scoped content.** Blobs are de-duplicated within one user's
   content only, never across users or tenants. Encryption keys are per
   tenant.

## Records at a glance

| Record | One per | Purpose |
|---|---|---|
| `blob` | Unique piece of content | Messages, tool sets, responses, stored once by hash |
| `session` | Harness session | Who, which harness, task type, sub-agent parentage |
| `turn` | Model request | The request, the routing decision, what was served |
| `signal` | Observed outcome | Tool errors, overrides, grades, tests passing |
| `case` | Approved eval example | A turn promoted into the trusted set |
| `run` | Shadow or replay execution | A candidate's answer to a stored request |
| `judgment` | Score of a run or turn | From code, a model judge, or a person |
| `experiment` | Comparison | Candidates, case set, result, what was decided |

`turn` is the centre. `session` and `signal` give it context; `case`, `run`,
`judgment` and `experiment` are built from it.

## blob

Content stored once and referred to by hash.

| Field | Type | Notes |
|---|---|---|
| `hash` | string | `sha256:` of the canonical JSON, after masking |
| `owner` | string | The user whose content this is; part of the blob's key |
| `kind` | enum | `message`, `tools`, `system`, `response`, `binary` |
| `bytes` | int | Stored size before compression |
| `created_at` | time | |
| `refs` | int | Live references from that owner's turns and cases; zero means it can be collected |

- A conversation repeats its whole history every turn. Storing each message
  as its own blob means a turn adds only what is new.
- `tools` is the full tool-definition array as one blob; it rarely changes
  within a session.
- Images and other large parts are `binary` blobs, subject to a size cap.
  Over the cap, the part is replaced by a marker and the turn is flagged not
  replayable.
- Location: `blobs/<first 2 hex>/<hash>` locally; `<tenant>/<owner>/blobs/...`
  in the object store, compressed, encrypted with the tenant's key.

## session

| Field | Type | Notes |
|---|---|---|
| `session_id` | string | From the harness header, scoped to tenant |
| `parent_session_id` | string? | Set for sub-agent sessions |
| `agent_id` | string? | Sub-agent identity when the harness sends one |
| `harness` | string | `claude-code`, `codex`, `cursor`, ... or `unknown` |
| `harness_version` | string? | |
| `user`, `team` | string? | From the gateway key |
| `started_at`, `last_seen_at` | time | |
| `task_type` | enum? | `code_edit`, `debugging`, `review`, `research`, `tests`, `docs`, `other` |
| `task_size` | enum? | `simple`, `moderate`, `complex` |
| `classified_by` | string? | Classifier id and version |
| `capture` | enum | `metadata` or `content` |
| `links` | object? | Repo, branch, pull request, when known |

## turn

One record per model request that passed through the decision call.

**Identity**

| Field | Type | Notes |
|---|---|---|
| `schema` | int | |
| `turn_id` | string | Sortable unique id, minted by hotroute |
| `session_id` | string | |
| `seq` | int | Order within the session |
| `ts` | time | When the decision was requested |
| `trace_id` | string | W3C trace id from the decision call's `traceparent` header; the gateway's record carries the same id |

**Request** (content fields are null when `capture` is `metadata`)

| Field | Type | Notes |
|---|---|---|
| `wire_format` | enum | `anthropic_messages`, `openai_chat`, `openai_responses` |
| `path` | string | Request path as received |
| `envelope` | object | The request with `messages`/`input`, `tools` and `system`/`instructions` removed: model asked for, token limits, sampling, thinking settings, tool choice, stream flag, cache hints, metadata |
| `system_ref` | hash? | |
| `tools_ref` | hash? | |
| `message_refs` | hash[] | In order |
| `request_bytes` | int | Size as received |
| `prefix_hash` | string | Hash over system, tools and all but the last message; equal prefixes mean a cache hit is possible |
| `replayable` | bool | False if anything needed for replay is missing |
| `not_replayable_reason` | string? | For example `capture_off`, `binary_over_cap`, `server_side_state` |

Rebuild rule: `envelope` plus the referenced blobs, placed back under their
original keys, equals the request as sent.

**Decision**

| Field | Type | Notes |
|---|---|---|
| `route` | string | Named route asked for |
| `route_table_version` | string | Version of the table in force |
| `engine` | string | For example `alias`, `libsy` |
| `algorithm` | string? | For example `stage_router` |
| `selected_model` | string | |
| `fallbacks` | string[] | |
| `reason` | string | Short code, for example `pinned`, `repeated_failure`, `default_tier` |
| `evidence` | object | Engine output, kept verbatim |
| `pinned` | bool | Served from a session pin without running the engine |
| `decision_ms` | number | |
| `decision_calls` | object[] | Any model calls the decision itself made: model, tokens, cost |

**Served** (filled from the gateway's record after the response)

| Field | Type | Notes |
|---|---|---|
| `model`, `provider`, `backend` | string | What actually answered |
| `status` | enum | `ok`, `error`, `timeout`, `client_abort` |
| `error` | string? | |
| `finish_reason` | string? | |
| `input_tokens`, `output_tokens`, `reasoning_tokens` | int? | |
| `cache_read_tokens`, `cache_write_tokens` | int? | |
| `cost_usd` | number? | With `price_table_version` |
| `ttft_ms`, `duration_ms` | number? | |
| `fallback_used` | bool | |
| `response_ref` | hash? | The response as ordered parts: text, tool call, reasoning |
| `response_source` | enum? | `next_turn`, `gateway_log`, `telemetry` |
| `reasoning_kept` | bool? | False when reasoning was present but not stored in usable form |

**Checks**

| Field | Type | Notes |
|---|---|---|
| `masked` | int | Count of secrets masked in this request |
| `policy` | object[] | Rule id and result for each rule evaluated |

Example, content capture on:

```json
{
  "schema": 1,
  "turn_id": "01JG7M3Q8ZK4",
  "session_id": "00000000-0000-4000-8000-000000000001",
  "seq": 3,
  "ts": "2026-12-27T17:52:10.412Z",
  "wire_format": "anthropic_messages",
  "path": "/v1/messages",
  "envelope": { "model": "auto", "max_tokens": 32000, "stream": true },
  "system_ref": "sha256:9b1c...",
  "tools_ref": "sha256:44e0...",
  "message_refs": ["sha256:a1...", "sha256:b2...", "sha256:c3...", "sha256:d4...", "sha256:e5..."],
  "request_bytes": 63120,
  "prefix_hash": "sha256:7f...",
  "replayable": true,
  "decision": {
    "route": "auto", "route_table_version": "2026-12-27.3",
    "engine": "libsy", "algorithm": "stage_router",
    "selected_model": "claude-sonnet-5-6", "fallbacks": ["claude-haiku-5-5"],
    "reason": "repeated_failure", "pinned": false, "decision_ms": 0.4,
    "evidence": { "decision_source": "override", "override_reason": "repeated_failure" },
    "decision_calls": []
  },
  "served": {
    "model": "claude-sonnet-5-6", "provider": "anthropic", "status": "ok",
    "finish_reason": "tool_use", "input_tokens": 22797, "output_tokens": 238,
    "cache_read_tokens": 0, "cache_write_tokens": 22795,
    "ttft_ms": 1034, "response_ref": "sha256:f6...", "response_source": "next_turn"
  },
  "checks": { "masked": 0, "policy": [] }
}
```

## signal

What happened afterwards. Many per turn or session.

| Field | Type | Notes |
|---|---|---|
| `signal_id` | string | |
| `turn_id` or `session_id` | string | What it is about |
| `kind` | enum | `tool_error`, `retry`, `regenerate`, `manual_switch`, `abandoned`, `thumbs`, `grade`, `tests_passed`, `merged` |
| `value` | number or string | For example `-1`/`1`, a grade, the model switched to |
| `source` | enum | `derived` (read from later turns), `harness`, `human`, `ci` |
| `ts` | time | |
| `note` | string? | |

Most signals are `derived`: a tool error appears in the next turn's history,
a manual switch is a request that names a model after an automatic pick.
These work with content capture off, as long as the decision service sees
the request in flight.

## case

A turn promoted into the trusted eval set.

| Field | Type | Notes |
|---|---|---|
| `case_id` | string | |
| `source_turn_id` | string | |
| `task_type`, `task_size` | enum | Copied at promotion |
| `status` | enum | `candidate`, `approved`, `rejected`, `retired` |
| `reviewed_by`, `reviewed_at` | string, time | Required for `approved` |
| `reference` | object | The live model and its `response_ref` |
| `expectation` | object? | Optional rubric, or an expected tool name and arguments |
| `tags` | string[] | |

- Promotion pins the turn's blobs so retention does not remove them.
- Candidates are sampled automatically. Only a person can approve.

## run

A candidate's answer to a stored request.

| Field | Type | Notes |
|---|---|---|
| `run_id` | string | |
| `kind` | enum | `shadow` (copy of live traffic), `replay` (from a case or stored turn), `canary` (live share) |
| `source_turn_id` | string | The request being answered |
| `case_id` | string? | |
| `experiment_id` | string? | |
| `candidate` | object | A model, or a route and table version |
| `transform` | object | What was changed before sending: model, format, cache markers |
| `served` | object | Same shape as `turn.served` |
| `budget_account` | string | Where the cost is charged |
| `ts` | time | |

Replay rules:

- A run resends one stored request and records one response. It answers
  "given this exact history, what would the candidate do next?"
- Tools are never executed during a run. A tool call is compared with the
  live one (same tool, similar arguments) or scored by a judge.
- Runs go through the gateway, marked so they bypass routing, are charged to
  an experiment budget and are not captured again as live traffic.
- Whole-session replay needs a sandbox to execute tools. Out of scope here.

## judgment

| Field | Type | Notes |
|---|---|---|
| `judgment_id` | string | |
| `run_id` or `turn_id` | string | Live turns can be judged too |
| `judge` | string | Id and version |
| `kind` | enum | `code`, `model`, `human` |
| `score` | number? | |
| `verdict` | enum? | `pass`, `fail`, or `win`/`loss`/`tie` against `compared_to` |
| `compared_to` | string? | Another run or turn |
| `rationale` | string? | |
| `calibrated` | bool | False until the judge has been checked against human grades |
| `ts` | time | |

## experiment

| Field | Type | Notes |
|---|---|---|
| `experiment_id` | string | |
| `question` | string | Plain statement, for example "can tests move to the small model?" |
| `proposal` | object | The route-table diff under test |
| `candidates` | object[] | |
| `case_selector` | object | Task type, tags, date range |
| `min_n` | int | No winner is named below this |
| `status` | enum | `draft`, `running`, `done`, `cancelled` |
| `summary` | object | Per candidate: n, quality, cost, speed, each with an interval |
| `outcome` | enum? | `applied`, `rejected`, `inconclusive` |
| `decided_by`, `decided_at` | string, time | |

The explanation shown to a person ("tests do as well on the small model, at
a sixteenth of the cost, over 212 sessions") is generated from `summary`
and must cite the `experiment_id`.

## Where each piece comes from

| Data | Source |
|---|---|
| Full request, session id, path | The decision call from the gateway |
| Decision and evidence | hotroute's own engine |
| Tokens, cache, cost, timing, served model | The gateway's request record, joined by trace id |
| Response content | The next turn's history; the gateway's record (content mode `full`) for a session's last turn |
| Signals | Derived from later turns; harness, people and CI for the rest |

## Storage

| | Local mode | Org mode |
|---|---|---|
| Records | One JSONL file per record type per day | Postgres tables |
| Blobs | Folder on disk, compressed | Object store (S3, GCS, Azure Blob, Databricks volume), encrypted per tenant |
| Retention | Age limit in config | Lifecycle rules on the bucket, plus reference counts |
| Deletion request | Remove references, collect blobs | Same; pinned cases are listed for the reviewer first |
| Export | The files themselves | Parquet for the warehouse or lakehouse |

bench reads a flat export: one row per `run` joined to its `turn` and
`judgment`s. That replaces shadowline's log as the contract between the two.

## Decisions

Settled on 2026-12-27. "Tested" means run against agentgateway
v1.9.0-alpha.1 with a mock provider.

1. **Joining to the gateway's record: use the trace id.** With tracing
   turned on, the gateway sends a `traceparent` header on the decision call,
   and its own record of that request carries the same trace id. Tested on
   buffered and streamed requests. Neither the harness nor the gateway
   supplies any other per-request id. Requirement: tracing must be enabled
   and sampled at 100% on the gateway.
2. **The last turn's response: read it from the gateway's record.** With the
   gateway's content mode set to `full`, its log API returns the response as
   ordered parts (text, tool calls, reasoning). Tested. That is enough for a
   response; it is not enough for a request, since tool definitions are
   absent there (confirmed in the stored row).
3. **Server-side conversation state: record as not replayable.** Codex sends
   its full history with `store` off, so it is unaffected (seen in the
   spike). Any client that relies on stored state is flagged.
4. **Reasoning blocks: keep verbatim, drop at run time when crossing
   providers.** The blob keeps what was sent. A run to a different provider
   removes reasoning and says so in `transform`, so its result is read as
   "without prior reasoning".
5. **Streaming aborts: no response blob.** `status` is `client_abort` and an
   `abandoned` signal is written.
6. **Deletion against de-duplication: scope content to its owner.** Blobs
   are shared only within one user's content, so deleting a user's data is
   removing that user's prefix. The cost is storing each harness's system
   prompt and tool set once per user, about 60 KB, which is negligible.
   System prompts also contain per-user material, so sharing them across
   users was never safe.
7. **Cost of capture: negligible.** Measured in a Node prototype on a
   371 KB request: 48 ms for the first turn of a session, when all 302
   pieces are new, and about 1 ms (2.6 ms at the 99th percentile) for each
   later turn that adds one message. This happens after the decision is
   returned, so none of it delays a response.

## Still open

1. **A narrower source for responses.** Content mode `full` makes the
   gateway store prompts as well, which duplicates data and widens what must
   be protected. Its telemetry export can carry chosen fields only; that
   path is untested.
2. **Custom log fields.** Fields added to the gateway's database log did not
   appear in its records during the test. Cause not found; not needed for
   the join.
3. **Trace id join on the stable gateway release.** Tested on the 1.9
   pre-release only.

## Implementation notes (first slice, 2026-12-27)

Where the code differs from this document, or learned something:

- `turn` carries an `owner` field, so a reader can find its blobs without a
  separate lookup.
- Blob `refs` counts are not kept yet; nothing is collected.
- Blobs are compressed with gzip.
- `request_bytes` is the size of the request as hotroute received it from the
  gateway, not as the harness sent it. In the one case compared they matched.
- `served` is empty; filling it from the gateway is the next slice.
- The gateway hands hotroute the request unchanged: a request with unknown
  fields, thinking signatures and cache hints rebuilt equal to what was sent.
  Tested on agentgateway v1.9.0-alpha.1.
- The gateway only treats a header value as a session id when it is shaped
  like a UUID. This corrects the earlier note that a plain `x-session-id` is
  not recognised: it is, when the value is a UUID.

## Implementation notes (learning loop, 2026-12-27)

- `served` is its own append-only record (`subject` `turn` or `run`, plus the
  id), not a field rewritten into the turn. Readers join on the id.
- The source for `served` and for responses is the gateway's request log,
  looked up by trace id. Replays carry a trace id hotroute mints, which the
  gateway keeps, so runs and live turns are recorded the same way.
- `response_source` is always `gateway_log`. The stored response is the
  gateway's ordered parts (text, tool call, reasoning), not the wire format.
- `turn.features` holds what was derived from the request in memory: message
  and tool counts, new tool results and failures, and the task type with the
  classifier id. It is written in both capture modes and holds no content.
- Task type is on the turn, not the session.
- `case` and `experiment` records are not implemented; a replay selects turns
  directly, and nothing yet marks a turn as an approved case.
- Signals implemented: `tool_ok`, `tool_error`, `user_turn`, `route_changed`.
- `decision.pinned` is true, with engine `rule`, when a `by_task` entry chose
  the model.
- `turn.protocol` holds two request headers, `anthropic-beta` and
  `anthropic-version`, when present. This narrows rule 4 (no headers): a real
  Claude Code request uses beta features that are refused on a replay without
  them. No other header, and no credential, is passed to hotroute or stored.
- `served.model` is hotroute's name for the model; `served.provider_model` is
  the id the provider was sent.
- Run against real providers on 2026-12-27 (agentgateway v1.9.0-alpha.1):
  usage, cache reads and writes, first-token time and responses were recorded
  for Claude and GPT models; the gateway priced GPT-5.4 mini and Claude Haiku
  5.5 but not Claude Sonnet 5.6.

## Implementation notes (sessions and pinning, 2026-12-31)

- `decision.pin` records what session pinning did: `{"state": "new"}`,
  `{"state": "kept"}`, `{"state": "held", "wanted", "mode", "idle_seconds",
  "ttl_seconds"}` or `{"state": "switched", "from", "why", "idle_seconds",
  "cache_warm"}`, where `why` is `cache_cold`, `moved_up` or `pin_off`.
  Absent on turns with no session id.
- A held turn has `decision.reason` `session_pin` and `decision.pinned`
  false; `pinned` still means a `by_task` rule chose the model.
- Session state gains `pins`: per route, the model the session is on, the
  turn it started on, and when the route last sent a turn.
- Session rollups are computed when read and are not stored. A cold turn is
  an answered turn, after the session's first answered turn on that route,
  with `cache_read_tokens` 0 and at least 1024 input tokens.
- Checked against agentgateway v1.9.0-alpha.1: its config accepts
  `promptCaching` on a model entry. Whether the markers it adds raise cache
  reads has not been measured.
