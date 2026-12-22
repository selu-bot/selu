# Voice check: Amazon Nova 2 Sonic on Bedrock

A standalone check that opens a real Nova 2 Sonic voice session on Bedrock
and says plainly whether it worked and, if not, what AWS answered. It exists
to find a way of connecting that works, so that Selu's voice service
(`crates/selu-orchestrator/src/voice/nova_sonic.rs`) can be made to do the
same. Nothing in the server uses this directory.

## Run it

```sh
tools/voice-check/run
```

Needs Node.js 20 or newer; attempts 3 and 4 also need Rust (`cargo`). The
first run installs the AWS SDK for JavaScript and builds a small Rust
program, which takes a minute or two.

It tries four ways of connecting, one after another:

| # | name | what | credential |
|---|------|------|------------|
| 1 | `sdk-key` | AWS SDK for JavaScript over HTTP/2 | Bedrock API key (bearer) |
| 2 | `sdk-iam` | the same SDK | IAM credentials, SigV4 |
| 3 | `selu` | Selu's own adapter: the server's real file, compiled in unchanged and driven from a small Rust program. It signs the request and every frame, the way AWS's Rust SDK does (over the hash of an empty body) | IAM access key, SigV4 (no session token: Selu's voice settings hold none) |
| 4 | `signed` | Selu's frames, signed independently of the adapter (Rust, `reqwest` + `aws-sigv4`), the body announced the way AWS's JavaScript SDK does (`x-amz-content-sha256: STREAMING-AWS4-HMAC-SHA256-EVENTS`) | IAM credentials, SigV4 |

For each it prints what was sent (never the credential), the HTTP status,
AWS's error type and message, the request id, and a one-line reading. An
attempt without its credential is skipped with a line saying what is
missing. When an attempt connects, it speaks one German sentence into the
session (made on the spot with the Mac's own voice; typed into the session
instead where there is no `say`), prints what the model heard and said, and
writes the model's spoken answer to `tools/voice-check/out/answer-<name>.wav`.

The output contains no credentials and can be passed on as it is.

Options: `--region` (default `us-east-1`), `--model` (default
`amazon.nova-2-sonic-v1:0`), `--voice` (default `tina`), `--only
sdk-iam,signed`, `--handshake-only` (stop once connected, send no speech),
`--out <directory>`.

### As a voice in front

```sh
tools/voice-check/run --only selu --front
```

Opens the model the way Selu does for "A voice in front, Selu thinks as
always": with one tool it is asked to call for every turn, and told to say
what it is given. The check plays the Selu and answers the hand-over with a
sentence the model cannot know ("Der Papagei heißt Kasimir …"). The line
`In front` says how the turn was handed over — by the model's own call
(Amazon's forced tool choice held) or by the server without it (the model
spoke or did nothing; in a real conversation on 2026-12-22 that was three
turns of four) —, how many sentences of the model's own were withheld, and
how closely each sentence it was let say kept to the given words (1.00 is
word for word; below 0.60 a sentence is not passed on). `It said` shows
what was passed on. This is the quickest way to see how Amazon's voice
behaves in front, before trying it in a real Selu.

## Credentials

Read from the standard environment variables, or from
`~/.config/selu-voice-check/aws.env` (`KEY=value` lines; the file wins):

```sh
AWS_BEARER_TOKEN_BEDROCK=…        # a Bedrock API key
AWS_ACCESS_KEY_ID=…               # an IAM access key …
AWS_SECRET_ACCESS_KEY=…           # … and its secret
AWS_SESSION_TOKEN=…               # only for temporary credentials
AWS_PROFILE=…                     # or a profile from ~/.aws instead of the key
```

Keep the file to yourself (`chmod 600`). It is outside the repository and
nothing here copies it. The check never prints or writes a credential, not
even in part; it shows only which kind was used and where it came from.

An IAM access key comes from the AWS console: IAM → Users → a user that may
call `bedrock:InvokeModel` (the managed policy `AmazonBedrockLimitedAccess`
is enough; creating a long-term Bedrock API key makes such a user, named
`BedrockAPIKey-…`) → Security credentials → Create access key.

## What it found (19 December 2026, us-east-1)

- With a Bedrock API key, AWS refuses `InvokeModelWithBidirectionalStream`
  before it looks at anything else: `403 AccessDeniedException`, "This
  operation does not support API Keys". The answer is the same through
  AWS's SDK and through Selu's adapter, and the same for a made-up key —
  while the same made-up key on Converse gets "Invalid API Key format". So
  it is a rule of the operation, not the key, the account or Selu's frames.
- Since then Selu's adapter signs with an IAM access key (attempt 3 used
  to send the Bedrock API key and was refused like attempt 1).
- The signed attempts could not be run for real: no IAM credentials were
  available. With AWS's documented example key both get as far as `403
  UnrecognizedClientException`, "The security token included in the request
  is invalid." — AWS reads the signed request and looks up the key.

## Self-test

```sh
cd tools/voice-check && npm run selftest
```

Calls nothing at AWS and costs nothing. It runs attempts 2, 3 and 4 against
a stand-in on this machine which checks, with AWS's own JavaScript signer,
the signature of the request and of every frame, and plays back a canned
answer. It shows that Selu's adapter and the Rust attempt sign the way
AWS's SDKs do and that the check reads an answer; it cannot show that AWS
lets an account in.

Attempts 3 and 4 differ in one thing: how the request says what its body
is. Both ways are what one of AWS's SDKs sends. If AWS lets one in and not
the other, that difference is the reason, and the adapter has to follow.

## What a run costs

A refused attempt costs nothing. An attempt that connects holds one session
for 10 to 20 seconds (40 at most): about six seconds of speech in, one
short sentence out, billed by AWS per speech and text token; the check
prints the token counts AWS reports. With all three signed attempts connecting,
that is three such sessions. `--handshake-only` sends no speech.

## What is here

- `run` — the one command.
- `check.mjs` — the check: attempts 1 and 2 and the report. For attempt 3
  it reads the adapter's own log line about a refusal (status, error type,
  body) — the line the server writes too.
- `selu-adapter/` — the Rust half, a crate of its own outside Selu's
  workspace. `src/main.rs` includes the server's `nova_sonic.rs` by path
  and drives it; `src/voice/link.rs` holds copies of the few types that
  file takes from the server; `src/signed.rs` is attempt 4.
- `selftest.mjs` — the self-test.

If Selu's adapter changes what it takes from `voice/link.rs`, attempt 3
stops building and says so; `selu-adapter/src/voice/link.rs` then has to
follow the server.
