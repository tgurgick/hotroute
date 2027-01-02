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
later (earlier releases cannot send Codex requests to Claude models), from
its [releases page](https://github.com/agentgateway/agentgateway/releases).
hotroute runs on macOS and Linux; `autostart` and the floating bar are macOS
only, and Windows is not supported.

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

## Set it up with an agent

The repo is also a Claude Code plugin with four skills that do the setup
with you. In Claude Code:

```
/plugin install hotroute --marketplace tgurgick/hotroute
```

| Skill | What it does |
|---|---|
| `/hotroute:setup` | Builds hotroute, gets the gateway, writes the config, starts it, connects a tool |
| `/hotroute:keys` | Adds model sources: API keys, AWS Bedrock, Google Vertex AI, Azure OpenAI, a local server, Jev |
| `/hotroute:seed` | Imports the last month of your Claude Code and Codex chats and tries them on other models |
| `/hotroute:routes` | Proposes first routes and per-task rules from that history, writes them, proves them |

The skills never take a key from you in chat: you put keys in `.env`
yourself. They ask before downloading anything, before editing a tool's
settings, and before any call that is billed.

## Seeding from past chats

A new install has nothing to compare. `hotroute import` reads the
transcripts Claude Code and Codex already keep on this machine and stores
each turn where you spoke as a turn hotroute can replay.

```bash
hotroute import --dry-run          # what is there; stores nothing
hotroute import --days 30          # the last month, newest 300 turns
hotroute replay --to haiku --task docs --last 10
```

- Nothing leaves the machine by importing. Text that looks like a key is
  masked, as for live turns.
- Imported turns are for replays and lessons. Live figures (cost, sessions,
  cache rate) leave them out.
- Running it again imports only what is new. Turns that went through
  hotroute at the time are skipped.
- Transcripts do not hold tool definitions or Claude Code's system prompt,
  so tools are rebuilt by name and reasoning is dropped. A replay of an
  imported turn compares models on the same conversation; it is not a copy
  of the original request.
- Conversations over 400,000 characters are left out by default
  (`--max-chars`).
- No imported turn has been replayed against a real provider yet.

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
| `hotroute import [claude\|codex\|all]` | Seed from past chats on this machine (`--dry-run`, `--days`, `--max`) |
| `hotroute sessions` | Shows what each session cost, how well the cache held, and why it went cold |
| `hotroute apply <route/task/model>` | Fixes a model for a kind of work on a route |
| `hotroute undo` | Reverses the latest `apply` |
| `hotroute run <tool>` | Starts Claude Code, Codex or Antigravity through hotroute, once |
| `hotroute connect <tool>` / `disconnect <tool>` | Writes hotroute into a tool's own settings so every session uses it, or puts them back |
| `hotroute autostart on` / `off` | Starts hotroute at login and keeps it running (macOS) |
| `hotroute check` | Checks the config and lists its routes |
| `hotroute gateway-config` | Prints the gateway config hotroute would write |

Every command takes `-c <file>` for a config other than `./hotroute.toml`.

## The page

While `hotroute up` or `hotroute serve` is running, open the address it
listens on (`http://127.0.0.1:4710` by default). It is one page, driven from
the keyboard:

| View | Shows | Its one action |
|---|---|---|
| `1` Live | Recent turns against the usual time, turns in flight, spend | |
| `2` Routes | Each route's branches by kind of work | Change a route, or undo it |
| `3` Lessons | What replays found, against a bar of 20 compared turns | Replay more turns |
| `4` Models | Kind of work by model: baseline, held up, too few, untested | Replay an untested pair |
| `5` Heat | Whether a change made live turns faster or slower | |

`Enter` takes the view's next move, `/` searches, `,` opens settings, `U`
undoes the latest change and `T` switches light and dark. `[` puts the panel
above the search bar away, `]` the next move below it, and `\` both, leaving
only the bar; the choice is remembered. A replay from the page calls the
model for real, just as `hotroute replay` does.

### Search

The search bar acts on what you type. Name a route, a model or a kind of
work and the first results are the changes those words describe, each
showing what is in place now. `Enter` does the selected one.

| Type | Does |
|---|---|
| `code opus` | Sends all of route `code` to `opus` |
| `docs on code to haiku` | Fixes `docs` turns on `code` to `haiku` |
| `clear docs` | Lets a fixed kind of work follow its route again |
| `replay tests on haiku`, `replay 5 other gpt` | Replays stored turns on a model |
| `pin codex session`, `pin code off` | Sets how long a session stays on its model |
| `cache 1h` | Sets the cache lifetime |
| `judge haiku`, `capture metadata`, `price gpt 0.25 2` | Changes those settings |
| `add route fast haiku` | Adds a route |
| `connect claude`, `disconnect codex` | Writes or removes hotroute in a tool's settings |
| `failed`, `codex gpt`, part of a turn or session id | Finds turns and sessions; `Enter` opens one |
| `spend`, `cache` | Shows the number and goes to where it is explained |
| `which model is slowest for tests?` | Asks a model; see below |
| `ask gpt` | Picks the model that answers questions |
| `?` | Lists examples |

A start of a name is enough when only one name fits, and one typo is
forgiven. Config changes happen at once and `U` undoes them. A replay and a
tool connection ask for `Enter` a second time, because one spends money and
the other edits a tool's own settings. An opened turn shows what
`hotroute trace` prints and can be replayed on another model.

A question in plain words gets an `Ask` result. Choosing it sends the
question to one of your models, through the gateway, with a trimmed copy of
what the page shows: counts, timings, costs and the names of routes, models
and sessions. No request or answer content is sent. The reply is a sentence
or two and up to three commands from the table above; picking one puts it in
the search bar, and nothing runs until you press `Enter` there. Each question
is one paid call of about two thousand tokens. The model is the one under
`[ask]`, or else the first model hotroute can call by itself:

    [ask]
    model = "gpt"

The page only talks to hotroute on your machine. Its API answers only at
hotroute's own local address, and calls that change something are refused
unless they come from the page itself. See `SECURITY.md`.

### Connecting a tool

`hotroute run` starts a coding tool with its turns sent through hotroute, for
that one run. The tool's own settings are not changed.

    hotroute run claude     # Claude Code, on its own sign-in
    hotroute run codex      # Codex; needs an OpenAI key
    hotroute run agy        # Antigravity's command line; needs a provider key

Each asks for the route named after it (`claude`, `codex`, `agy`) if there is
one, else `code`, else the first route; `--route` picks another. Anything
after the tool name is passed on to it.

A model with no `api_key_env` passes the tool's own sign-in through, which is
how Claude Code stays on its plan. A model with one needs that variable set
where hotroute starts, or in a `.env` file beside the config. A missing key
does not stop hotroute; turns to that model fail until it is set.

To make it permanent, `hotroute connect <tool>` writes the same settings into
the tool's own settings file, so every session of it goes through hotroute,
and `hotroute disconnect <tool>` puts the file back as it was. A connected
tool fails while hotroute is stopped, so pair it with `hotroute autostart on`,
which starts hotroute at login and keeps it running (macOS).

Settings in the page (`,`) shows the command for each tool and edits models,
routes, the judge and capture. Every edit is written to the config file and
`U` undoes it.

### The floating bar

`desktop/` wraps the same page in a small native window that floats above
other apps and stays out of the Dock:

    cd desktop && cargo run --release

Press Option+Space, or click the flame in the menu bar, to open it. It stays
in view while you work in other apps; the hotkey, the flame or Escape puts it
away. Drag it by any part that is not a control. The window is only as
tall as what is shown, and the search bar keeps its place on screen as the
panels around it open and close. `HOTROUTE_HOTKEY` (for example `ctrl+space`)
and `HOTROUTE_URL` change the hotkey and the address it shows. It needs
hotroute to be running; it does not start it.

## Where models come from

A model under `[models]` is reached in one of three ways.

| Source | Config | Who pays | Can hotroute call it by itself? |
|---|---|---|---|
| The tool's sign-in | no `api_key_env` | the tool's subscription or login | No |
| A key | `api_key_env = "NAME"` | that key's account | Yes |
| A cloud account | `provider = "bedrock"`, `"vertex"` or `"azure"` | the account signed in on this machine | Yes |

With a tool's sign-in the gateway passes along whatever the tool sends, so
it works only for that tool's own provider (Claude Code on Anthropic), and
hotroute cannot replay a turn on that model, use it as judge, or ask it a
question. A key or a cloud account makes the client just a client: any tool
can be sent to any model, and replays work.

```toml
[models.sonnet-aws]
provider = "bedrock"
model = "us.anthropic.claude-sonnet-5-6"   # an inference profile or model id
aws_region = "us-east-1"

[models.gemini-gcp]
provider = "vertex"
model = "google/gemini-2.5-flash"
vertex_project = "my-project"

[models.gpt-azure]
provider = "azure"
model = "my-deployment"                    # the deployment name
azure_resource = "myresource"
```

- **AWS Bedrock** uses the AWS credentials on the machine: environment
  variables, a profile, or `aws sso login`. To pick a profile, put
  `AWS_PROFILE=name` in a `.env` file beside the config. `aws_role_arn`
  assumes a role.
- **Google Cloud Vertex AI** uses application default credentials:
  `gcloud auth application-default login`. `vertex_region` defaults to
  `global`.
- **Azure** uses `api_key_env` if you name one, otherwise the Azure sign-in
  on the machine. `azure_resource_type` is `openAI` (the default), `foundry`
  or `aiServices`.

The settings page has the same fields. The gateway checks these entries
when it starts, and hotroute refuses a config that leaves out a region,
project or resource. These three have been checked against the gateway's
config validation only; no request has been sent to a cloud account from
this project yet, so expect to adjust model ids.

## Jev as judge and classifier

[Typesafe's Jev](https://typesafe.ai) answers typed questions about a piece
of text with a choice and its probabilities, in well under a second and for
very little. It does not write text, so it cannot be a route target.
hotroute can use it for the two decisions it makes about your turns:

```toml
[jev]
judge = true       # which of two answers is the better next step, for replays
classify = true    # what kind of work each turn is, in place of the built-in rules
```

Put `TYPESAFE_API_KEY=...` in the `.env` beside the config. The gateway
carries the call and adds the key; hotroute does not read it. `judge jev`
and `classify jev` in the search bar turn each on, and `jev off` turns them
off.

- As judge it replaces `[judge] model`. The verdict is recorded with Jev's
  probabilities in place of a written reason.
- As classifier it is asked once per message you type, not once per tool
  step, and a turn waits at most 0.9 s for it. If Jev is slow, unsure or
  failing, the built-in rules name the work as before.
- Both send conversation text to Typesafe, after masking anything that
  looks like a key. Neither is on unless you set it.

This has been tested against a stand-in and Typesafe's API has been reached
through the gateway, but no real Jev answer has been seen yet: the project
has had no key. Jev is in early access.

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

### Sessions, pinning and the cache

A provider's prompt cache belongs to one model. An agent session is mostly
cache reads, so changing model mid-session makes the next turn pay full price
for the whole context again. hotroute therefore keeps a session on the model
it started with for each route, and changes only when that is free or worth
it:

```toml
[routes.auto]
pin = "warm"        # default: keep the model while the cache is warm
# pin = "session"   # keep it for the whole session
# pin = "off"       # decide every turn afresh

[cache]
ttl_seconds = 300   # how long a provider keeps a prefix after its last use
```

- A `by_task` rule or an engine choice that would change the model is set
  aside while the session is warm. The turn is recorded with reason
  `session_pin` and what was wanted, so `hotroute trace` can show it.
- The `libsy` engine moving up to a capable model after trouble goes through
  a pin. Coming back down waits.
- A new session always follows the route as written.

`hotroute sessions` and the Sessions view add each session up: cost, turns,
share of input read from cache, model changes, changes set aside, and the
largest request sent. Every turn after a session's first that read nothing
from cache is counted as cold, with the most likely cause: the model changed,
the session sat idle past the cache lifetime, the start of the request
changed (a rewritten system prompt, tool list or history), or none of those.
Cost per session counts sessions whose latest turn was answered and whose
turns were all priced. That is not a judgment of the work.

For an agent of your own that does not mark its prompts for caching, the
gateway can add the markers:

```toml
[models.sonnet]
cache_markers = true
```

Leave it off for harnesses that mark their own, such as Claude Code.

## Advice

hotroute works out what to do next from your own records, and shows the
most pressing piece as "Your next move" on the Live view. Type `advice` in
the search bar for the rest. Each piece gives the numbers behind it and one
command:

- a route whose latest turns keep failing on one model
- a replay result that met the bar, ready to apply
- replays that cannot run because the model has no key or cloud account
- cache lost to a change of model in the middle of a session
- replays compared by structure only, when a model could judge them
- your busiest kind of work sitting on a dearer model, with a cheaper one
  never tried on it
- a model with no price, which leaves spend incomplete

A change that costs nothing is done at once and `U` undoes it. Anything
that spends money is put in the search bar for you to confirm.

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
