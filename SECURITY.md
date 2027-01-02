# Security

## Reporting a problem

Please report a vulnerability privately, through "Report a vulnerability" on
the repository's Security tab on GitHub. Do not open a public issue for it.
Say what you did, what happened and which version or commit you ran. You
should hear back within a week.

hotroute is pre-1.0. Only the latest commit on `main` gets fixes.

## What hotroute is trusted with

hotroute is built to run on your own machine, for you. It is not hardened to
be shared on a network.

- **Addresses.** hotroute listens on `127.0.0.1:4710`. The gateway takes
  model requests on `127.0.0.1:4700` and keeps its admin, stats and readiness
  ports on `127.0.0.1` too. `[gateway] bind` and `[server] listen` can widen
  that. Do not widen them on a network you do not control: neither port asks
  who is calling, and whoever reaches the gateway spends your provider keys
  and cloud account.
- **The page's API.** Every `/api` call is refused unless its `Host` is
  `127.0.0.1`, `localhost` or `[::1]`, and any call that carries an `Origin`
  must come from the page itself. `/v1/decision` and the trace intake are
  for the gateway and are not checked; they are reachable only at hotroute's
  own address.
- **Keys.** Provider keys are named by environment variable in the config
  and read by the gateway. hotroute never reads or stores a key. A `.env`
  file beside the config is read at start and its variables are passed to
  the gateway, so keep it private (`chmod 600`).
- **Cloud accounts.** A `bedrock`, `vertex` or `azure` model is called with
  the account signed in on the machine. Anything that can reach the gateway
  can use it.
- **What is stored.** With `capture = "metadata"` (the default) hotroute
  stores what was decided, sizes, timing and cost. With `capture = "content"`
  it also stores each request and answer under `data_dir`, and the gateway
  keeps them in its own database there. Secrets that look like keys are
  masked before storing; this is pattern matching and will miss some.
  Treat `data_dir` as you would the conversations themselves.
- **Questions.** Asking a question in the search bar sends it to one of your
  models with counts, timings, costs and the names of your routes, models and
  sessions. It does not send request or answer content.
- **Jev.** With `[jev] judge = true`, each replayed turn's recent
  conversation and both answers go to Typesafe. With `classify = true`, the
  latest message you typed in each turn does. Text that looks like a key is
  masked first. Both are off unless you set them.
- **Other tools' settings.** `hotroute connect <tool>` edits that tool's own
  settings file (`~/.claude/settings.json`, `~/.codex/config.toml`,
  `~/.gemini/config/config.json`) after saving a copy; `disconnect` puts it
  back. `hotroute autostart on` installs a macOS LaunchAgent.
- **The floating bar.** `desktop/` shows the local page in a native window
  and lets that page move, size and hide the window. Those window controls
  are granted only to pages at `127.0.0.1` and `localhost`.
