---
name: keys
description: Connect model providers to hotroute - Anthropic and OpenAI API keys, AWS Bedrock, Google Vertex AI, Azure OpenAI, any OpenAI-compatible server, and Typesafe's Jev - so hotroute can call models itself for replays, judging and questions. Use when the user wants to add a provider, a key, a cloud account or a model to hotroute, or asks why replays cannot run.
argument-hint: "[anthropic|openai|bedrock|vertex|azure|custom|jev]"
---

# Connect model providers

Run hotroute as `~/.hotroute/bin/hotroute -c ~/.hotroute/hotroute.toml <command>`;
it is written as `hotroute` below. If that binary is missing, run the `setup`
skill first.

## Why this matters

A model in `hotroute.toml` can be reached three ways:

| Source | In the config | hotroute can call it itself |
|---|---|---|
| The coding tool's own sign-in | no `api_key_env` | no |
| An API key | `api_key_env = "NAME"` | yes, when NAME is set |
| A cloud account | `provider = "bedrock"`, `"vertex"` or `"azure"` | yes |

Routing works with any of them. Replays, the model judge and the search
bar's ask need a model hotroute can call. See what is callable now:

```bash
curl -s http://127.0.0.1:4710/api/state | python3 -c "import json,sys; [print(m['name'], 'callable' if m['callable'] else 'sign-in only') for m in json.load(sys.stdin)['models']]"
```

## Rules

- **You never handle a key.** Do not ask for one in chat, do not read or
  print `~/.hotroute/.env`, and do not write a key into it. Give the user the
  one line to run themselves, with a placeholder. To confirm, list names
  only: `cut -d= -f1 ~/.hotroute/.env`.
- Keys are read by the gateway from the environment; hotroute does not read
  them. `.env` sits beside the config and must be mode 600.
- Creating an account or an API key with a provider is the user's to do. Give
  them the console link and wait.
- A cloud sign-in (`aws sso login`, `gcloud auth application-default login`,
  `az login`) is the user's to run.
- After any change, run `hotroute check`, then restart hotroute so the
  gateway picks up new keys. Ask before restarting if turns are in flight
  (`in_flight` in `/api/state`).
- Say once that calls hotroute makes with these keys are billed to the user.

## Ask first

Ask which providers they have access to, and offer the ones below. If the
argument names one, go straight to it.

## Anthropic or OpenAI key

The user makes a key in the provider's console, then runs one of these in
their own terminal:

```bash
printf 'ANTHROPIC_API_KEY=%s\n' 'paste-key-here' >> ~/.hotroute/.env
```

```bash
printf 'OPENAI_API_KEY=%s\n' 'paste-key-here' >> ~/.hotroute/.env
```

Then add `api_key_env` to the models that should use it:

```toml
[models.sonnet-key]
provider = "anthropic"
model = "claude-sonnet-5-6"
api_key_env = "ANTHROPIC_API_KEY"
input_price = 3.0       # USD per million tokens; optional, used when the gateway cannot price it
output_price = 15.0
```

Keep a sign-in model and a keyed model as separate entries when the user
wants their subscription for live work and a key only for replays. Do not
guess prices: leave them out, or ask the user for their rates.

## AWS Bedrock

Uses the AWS credentials on this machine. Check with
`aws sts get-caller-identity`; if that fails, the user runs `aws sso login`
or sets a profile by adding `AWS_PROFILE=name` to `~/.hotroute/.env`.

```toml
[models.sonnet-aws]
provider = "bedrock"
model = "us.anthropic.claude-sonnet-5-6"   # an inference profile or model id
aws_region = "us-east-1"                    # required
# aws_role_arn = "arn:aws:iam::123456789012:role/name"
```

The model must be enabled for the account in that region.

## Google Vertex AI

The user runs `gcloud auth application-default login`.

```toml
[models.gemini-gcp]
provider = "vertex"
model = "google/gemini-2.5-flash"
vertex_project = "my-project"               # required
# vertex_region = "global"
```

## Azure OpenAI

With a key, or with none the Azure sign-in on this machine.

```toml
[models.gpt-azure]
provider = "azure"
model = "my-deployment"                     # the deployment name
azure_resource = "myresource"               # required: myresource.openai.azure.com
azure_resource_type = "openAI"              # required: openAI, foundry or aiServices
# api_key_env = "AZURE_OPENAI_API_KEY"
```

## Any OpenAI-compatible server

```toml
[models.local]
provider = "custom"
base_url = "http://127.0.0.1:11434/v1"
formats = ["completions"]                   # also "messages", "responses"
```

## Typesafe's Jev

Jev is not a chat model and cannot be a route target. hotroute uses it to
judge replays and to name each turn's kind of work. It needs a key from
Typesafe (early access) as `TYPESAFE_API_KEY` in `.env`, and:

```toml
[jev]
judge = true       # sends both answers of each replayed turn to Typesafe
classify = true    # sends the latest message of each turn to Typesafe
```

Both send conversation text to Typesafe. Say so and let the user choose
each one.

## Pick the helpers

Once at least one model is callable, offer:

```toml
[judge]
model = "sonnet-key"    # compares replay answers; a strong model

[ask]
model = "haiku-key"     # answers questions typed in the search bar; a cheap one
```

## Check

1. `hotroute check` passes.
2. After the restart, the callable list above shows the new models.
3. Offer one real call to prove it, and ask first because it is billed:
   a question in the search bar, or `hotroute replay --to <model> --last 1`.
   A cloud model that fails here usually means the sign-in expired or the
   model is not enabled in that region; show the error from `hotroute trace`.

Report which models are callable, which are sign-in only, and what is next:
`/hotroute:seed`.
