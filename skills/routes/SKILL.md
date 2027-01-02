---
name: routes
description: Build a user's first hotroute routes from their own history - look at what kinds of work they do and which models answer them, propose a small route table with per-task rules, write it, and point their tools at it. Use when the user wants to create, design, change or tune routes, send a kind of work to a cheaper or stronger model, or act on hotroute's suggestions.
argument-hint: "[route-name]"
---

# Set up first routes

A route is a name a coding tool asks for in place of a model. hotroute
decides which real model answers each turn on that route, and records why.
This skill builds the first few from evidence, not from taste.

Run hotroute as `~/.hotroute/bin/hotroute -c ~/.hotroute/hotroute.toml <command>`;
it is written as `hotroute` below. The route table is `hotroute.toml` itself:
saving it changes routing on the next turn, and a file with a mistake is
rejected while the previous table stays in force.

## 1. Read what there is

```bash
hotroute check
hotroute report
curl -s http://127.0.0.1:4710/api/state | python3 -c "import json,sys; s=json.load(sys.stdin); print(json.dumps({k: s[k] for k in ('tasks','imported','lessons','advice','harnesses')}, indent=1)[:6000])"
```

From these, work out:

- **Which tools** send work (Claude Code, Codex, Antigravity).
- **What kinds of work** the user does most. hotroute names seven:
  `code_edit`, `debugging`, `review`, `research`, `tests`, `docs`, `other`.
- **What has been compared.** A suggestion in the report, or a lesson in the
  state, is a replay result: model B did as well as model A on N turns of one
  kind of work.
- **Which models exist** under `[models]`, and which hotroute can call.

If there is no history at all, say so and offer `/hotroute:seed` first. You
can still build the default routes in step 2.

## 2. Propose a small table

Start with two or three routes. More is not better: each route is a promise
about what a tool gets when it asks for that name.

**One route per tool or purpose.** A tool asks for a route as its model name,
so a route per tool keeps their histories apart:

```toml
[routes.code]            # what Claude Code asks for
engine = "alias"
model = "sonnet"
pin = "warm"             # stay on one model while the provider cache is warm
```

**A route that starts cheap and escalates**, for users who want hotroute to
choose:

```toml
[routes.auto]
engine = "libsy"
algorithm = "auto"
efficient = ["haiku"]    # where turns start
capable = ["sonnet"]     # where they go when the work shows trouble
```

**Rules for a kind of work**, which win over the engine. Add one only where
the report or a lesson supports it, and say which:

```toml
[routes.code.by_task]
docs = "haiku"           # did as well on 19 of 20 replayed docs turns
```

Rules of thumb when proposing:

- Keep the model the user already uses as the default of their main route.
  A first route table should change nothing until there is evidence.
- Propose a cheaper model for a kind of work only with a replay result
  behind it. Under about 20 compared turns, call it a trial and say so.
- Where nothing has been compared but one kind of work dominates, propose
  the replay that would answer the question, not the rule.
- A model on a tool's sign-in (no key) can be a route target for that tool
  only. Do not send Codex to a Claude sign-in model, or the reverse.
- Leave `pin` at `warm` unless the user asks. Switching models mid-session
  throws away the provider cache, which usually costs more than it saves.

Show the proposal as the TOML you would write, with one line of reason per
route and per rule, and ask before writing.

## 3. Write it

- For a rule the report suggested, use the command it gives, which keeps
  comments and can be reversed:

  ```bash
  hotroute apply code/docs/haiku
  ```

  ```bash
  hotroute undo
  ```

- For new routes, edit `~/.hotroute/hotroute.toml` directly. Keep the user's
  comments and existing routes; do not rename or remove a route a tool is
  connected to.
- Then `hotroute check`. If it fails, fix the file; the running service is
  still on the previous table.

## 4. Point tools at the routes

A route does nothing until a tool asks for it.

- One session: `hotroute run claude --route code`.
- Always: `hotroute connect claude`. This edits the tool's own settings and
  is undone with `hotroute disconnect claude`. Ask first.

## 5. Prove it

Have the user send one message in the tool, then:

```bash
hotroute trace
```

Read it back: the route asked for, the model chosen, and the reason (`alias`,
`task_rule`, or the engine's own). If the model is not the one the table
says, the tool is not asking for that route; check how it is connected.

## 6. Say what to watch

- The page at `http://127.0.0.1:4710/` shows live turns, and Lessons shows
  replay results as they come in.
- After a rule has taken about 20 live turns, the page says whether it held
  up. `hotroute undo` reverses the latest applied change.
- Suggest the next replay worth running, and ask before running it: replays
  are billed.

## Finish

Report the routes and rules now in force with the reason for each, which
tools ask for which route, and anything proposed but not applied.
