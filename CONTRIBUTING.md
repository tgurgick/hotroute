# Contributing

Thanks for looking. hotroute is early, so the most useful things are bug
reports with the exact steps, and small changes that come with a test.

## Building and testing

You need Rust 1.96.1 or later. macOS and Linux are supported; Windows is not.

    cargo build
    cargo test

The tests start no gateway and call no model. To run hotroute for real you
also need an [agentgateway](https://github.com/agentgateway/agentgateway/releases)
binary, v1.9.0-alpha.1 or later; see the README's quick start.

The floating bar is a separate crate:

    cd desktop && cargo run --release

## Ground rules

- One change per pull request, with a test that fails without it.
- The page (`ui/index.html`) is one file with no build step and loads nothing
  from the network. Keep it that way.
- Never show data that was not recorded. An empty state says so.
- hotroute does not read or store provider keys. Do not add a code path
  that does.
- Anything that spends money (a replay, a question) or edits another tool's
  settings must be something the user chose, and must say so first.
- Switchyard is used only inside `src/engine/libsy.rs`.
- Words in the page and the docs are plain: say what a thing does.

## Reporting a security problem

See `SECURITY.md`. Please do not open a public issue for one.

## License

By contributing you agree that your contribution is licensed under the
Apache License 2.0, as the rest of the project is.
