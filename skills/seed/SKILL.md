---
name: seed
description: Seed hotroute's evals from the last month of Claude Code and Codex chats on this machine - import past turns as replayable history, then try them on other models to see what would have held up. Use when the user wants to import chat history, seed or bootstrap evals, backfill hotroute, or get recommendations before they have used hotroute for long.
argument-hint: "[days]"
---

# Seed hotroute from past chats

A new hotroute has nothing to compare. Claude Code and Codex both keep a
transcript of every session on this machine, so a month of real work is
already there. `hotroute import` turns it into history hotroute can replay.

Run hotroute as `~/.hotroute/bin/hotroute -c ~/.hotroute/hotroute.toml <command>`;
it is written as `hotroute` below. If that binary is missing, run the `setup`
skill first.

## What import does, so you can say it plainly

- It reads `~/.claude/projects` and `~/.codex/sessions`, the last 30 days by
  default.
- It keeps each turn where the user spoke: the conversation up to that
  point, and the answer the model gave then.
- Everything stays on this machine, in hotroute's own store. Text that looks
  like a key is masked. Nothing is sent anywhere by importing.
- Imported turns are for replaying. They are left out of live figures such
  as cost, sessions and cache rate, because they did not go through
  hotroute.
- Running it again imports only what is new.

And what it cannot do:

- Transcripts do not hold the tool definitions or Claude Code's system
  prompt. Tools are rebuilt by name, and reasoning is dropped. A replay
  compares models on the same conversation; it is not a copy of the original
  request.
- Very long conversations are left out (over 400,000 characters by default),
  since replaying them costs the most.
- Replaying Codex turns against a provider has not been proven yet. If one
  fails, show the error and carry on with the Claude Code turns.

## Steps

### 1. Look before storing

```bash
hotroute import --dry-run --days 30
```

Show the user the summary: how many turns, the date range, the kinds of work
and which models answered. Ask whether to import, and whether 30 days and
300 turns (the defaults) suit them. `--max` and `--days` change them;
`claude` or `codex` as the first argument limits the source.

If `capture` in the config is `"metadata"`, tell the user that import stores
conversation content locally all the same, and confirm they want that.

### 2. Import

```bash
hotroute import --days 30
```

### 3. Name the models that answered

The summary lists model ids that no entry under `[models]` matches. For each
one the user still wants to compare against, add an entry with that id as
`model` (see the `keys` skill for the fields), then `hotroute check`.
This only labels them; turns already imported keep the id as their name.

### 4. Choose what to try

Replays are the point, and they are billed: each one sends a whole stored
conversation to a model through the user's own key or cloud account. So:

1. Check at least one model is callable (the `keys` skill). If none is, stop
   here and say the import is done and replays need a key.
2. From the summary, pick the kind of work with the most turns, other than
   `other`, and one cheaper callable model than the one that answered.
3. Propose a small first run and **wait for a yes**. Say the number of turns
   and that a typical imported turn is tens of thousands of input tokens:

   ```bash
   hotroute replay --to <model> --task <kind> --last 10
   ```

4. Set a judge first if there is none: without `[judge]` or `[jev] judge`,
   replays are compared only on whether the same action was taken.

### 5. Read the result

```bash
hotroute report
```

Tell the user what it says in one or two lines: which model held up on which
kind of work, on how many turns, and at what share of the cost. With fewer
than about 20 compared turns, say the result is a hint, not a finding, and
offer another batch. Do not apply a suggestion here; that is the `routes`
skill.

## Finish

Report the number of turns imported, what was left out and why, what was
replayed and what it cost if the report shows it, and the next step:
`/hotroute:routes`.
