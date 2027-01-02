---
name: setup
description: Install and start hotroute on this machine, end to end - build it, get the gateway, write the config, start it, and then walk through model providers, seeding from past chats and first routes. Use when the user wants to set up, install, get started with, or repair hotroute.
argument-hint: "[check]"
---

# Set up hotroute

hotroute is a local service that sits beside agentgateway and decides which
model each coding-agent turn goes to. This skill takes a machine from nothing
to a running hotroute, then hands over to the three skills that make it
useful: `keys`, `seed` and `routes`.

Work through the steps in order. Check before you change: every step starts by
looking at what is already there, and a step that is already done is skipped.
If the argument is `check`, only run the checks and report.

## Where things live

Everything goes in one folder, `~/.hotroute`, so it survives the source
checkout moving and so a login service can run it:

```text
~/.hotroute/
├── bin/hotroute          the binary
├── bin/agentgateway      the gateway binary
├── hotroute.toml         the config, which is also the route table
├── .env                  keys, read by the gateway (mode 600)
└── data/                 turns, answers, replays
```

Every command below is written as `hotroute`; run it as
`~/.hotroute/bin/hotroute -c ~/.hotroute/hotroute.toml <command>`.

## Rules

- **Keys never pass through you.** Do not ask the user to paste a key into the
  chat, do not read `.env`, and do not print its values. The user puts keys in
  `~/.hotroute/.env` themselves. To see which are set, print names only:
  `cut -d= -f1 ~/.hotroute/.env`.
- **Ask before anything that reaches outside `~/.hotroute`.** That is:
  downloading the gateway binary, `autostart on` (adds a login service), and
  `connect <tool>` (edits that tool's own settings file). Say what will change
  and wait for a yes.
- **Ask before anything that spends money.** Replays, the search bar's ask,
  and a model judge all call paid models.
- Supported on macOS and Linux. `autostart` and the floating bar are macOS
  only. Stop and say so on Windows.

## Steps

### 1. Look

```bash
ls ~/.hotroute ~/.hotroute/bin 2>/dev/null
~/.hotroute/bin/hotroute --version 2>/dev/null
curl -s -m 2 -o /dev/null -w '%{http_code}' http://127.0.0.1:4710/
```

`200` from the last line means hotroute is already running; skip to step 6.

### 2. Build hotroute

Needs Rust 1.96.1 or later (`cargo --version`; cargo may be at
`~/.cargo/bin/cargo` and not on PATH). If Rust is missing, point the user to
https://rustup.rs and stop; installing a toolchain is theirs to do.

The source is this plugin's own folder, or a clone of
https://github.com/tgurgick/hotroute.

```bash
mkdir -p ~/.hotroute/bin
cargo build --release --manifest-path "${CLAUDE_PLUGIN_ROOT}/Cargo.toml" --target-dir ~/.hotroute/build
cp ~/.hotroute/build/release/hotroute ~/.hotroute/bin/hotroute
```

### 3. Get the gateway

hotroute needs an `agentgateway` binary, v1.9.0-alpha.1 or later. If
`~/.hotroute/bin/agentgateway --version` works, skip this. Otherwise tell the
user the file comes from the project's releases page,
https://github.com/agentgateway/agentgateway/releases, name the asset for
their platform, and ask before downloading it. Put it at
`~/.hotroute/bin/agentgateway` and `chmod +x` it.

### 4. Write the config

If `~/.hotroute/hotroute.toml` exists, keep it. Otherwise write a starting
config. Use the model ids the user's tools actually use; the ids below are
examples.

```toml
[server]
listen = "127.0.0.1:4710"
data_dir = "~/.hotroute/data"     # write the full path, not ~
capture = "content"                # store requests so they can be replayed

[gateway]
binary = "~/.hotroute/bin/agentgateway"   # full path here too
port = 4700

# With no api_key_env, a model is reached with the sign-in the coding tool
# sends. That is enough to route, but hotroute cannot call it by itself.
[models.sonnet]
provider = "anthropic"
model = "claude-sonnet-5-6"

[models.haiku]
provider = "anthropic"
model = "claude-haiku-5-5"

[routes.code]
engine = "alias"
model = "sonnet"
```

Tell the user that `capture = "content"` stores their prompts on this
machine, under `~/.hotroute/data`, and that `"metadata"` stores none but
makes replays impossible. Let them choose.

Then create the key file, empty, for the user to fill in later:

```bash
touch ~/.hotroute/.env && chmod 600 ~/.hotroute/.env
```

Check the config: `hotroute check`. Fix what it reports before going on.

### 5. Start it

For a first look, run `hotroute up` in the background and confirm
`http://127.0.0.1:4710/` answers. On macOS, offer `hotroute autostart on`,
which starts hotroute at login and keeps it running; ask first. If ports 4700
or 4710 are taken, something is already running there: find out what before
changing ports.

### 6. Send it work

A tool's turns only show up once the tool points at the gateway.

- One session, changing nothing: `hotroute run claude` (or `codex`, `agy`).
- Always: `hotroute connect claude`. This writes the gateway address into the
  tool's own settings and is undone by `hotroute disconnect claude`. Ask
  first, and name the file it will edit.

Then have the user send one message in that tool and show them
`hotroute trace`: which route, which model, and why.

### 7. Make it useful

Offer these in order; each is its own skill.

1. `/hotroute:keys` - give hotroute models it can call by itself, so it can
   replay turns, judge answers and answer questions.
2. `/hotroute:seed` - import the last month of Claude Code and Codex chats,
   so there is something to compare on day one.
3. `/hotroute:routes` - turn that history into first routes.

## Finish

Report what is installed and running, what was skipped and why, and the one
next step. Give the page address, `http://127.0.0.1:4710/`.
