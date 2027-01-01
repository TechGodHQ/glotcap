# GLOTCAP: bounded domain + synthetic session runtime

Local Rust 2024 core intended for independent **TechGodHQ/glotcap**. Existing
**TechGodHQ/glotcap-web** is separate and unchanged. This is a tested library
slice with a synthetic session CLI and MCP-over-HTTP host, not a speech recognizer.

## Implemented

- `crates/glotcap`: pure PCM, sequence/retry, bounded replay/event retention,
  transcript revision and session transition rules.
- `crates/glotcap-server`: bounded in-memory workers, one unary `tool` dispatch,
  native replay/live observers, cancellation, synthetic failure and shutdown.
- `api/operations.yaml`, `hydra.yaml`, `generated/`: actual Hydra-generated
  planned projections. `generated/cli.rs` is compiled into the `glotcap` binary
  and the committed MCP manifest is served by the synthetic HTTP host; the
  REST/SSE projections are **not compiled into or connected to this core**. No
  build script silently regenerates them.

Input is explicitly `pcm_s16le_16000_mono`. Audio chunks are nonempty aligned
PCM16, at most 3200 decoded bytes, with base64 strings checked against 4268
characters before decoding. Sequence starts at zero. An exact retained retry
returns the original receipt even after termination; conflicting retries, expired
retries and gaps fail explicitly. Receipt means in-memory acceptance, not durable
storage or recognized speech. A rejected append never advances sequence.

Defaults: 16 queued chunks plus one in-flight chunk per session, 64 retained
sessions (including terminal sessions), 64 replay receipts, 128 events, 16 observers
per session, and `32000 * 60` total decoded bytes per session. Transcript payloads
are capped at 4096 UTF-8 bytes. A full queue returns `backpressure`. Session slots
are deliberately never evicted/reused: a full registry returns `session_limit`
until a new host is constructed. No unbounded history or work queue exists.

`finish_session` promptly returns `draining`, closes ingress, and allows every
accepted chunk to be processed. The synthetic provider resource is dropped before
the open segment's final transcript + exactly one completed event are published
atomically. Transcripts are per-utterance segments: every text event carries the
open segment id with increasing revisions, `finalize` publishes that segment's
immutable final and opens the next segment without closing ingress, and
completion finalizes only the segment still open. The synthetic worker finalizes
the prior chunk when the next chunk is processed, so a multi-chunk input yields
several distinguishable segments.

`cancel_session` promptly acknowledges `cancelling` (or already `cancelled`).
Terminal cancellation is asynchronous: observe `cancelled` via polling/observer
before assuming teardown. Cancellation bypasses a blocked provider future,
discards queued audio, drops the provider guard, and only then emits one terminal
cancelled event with no fabricated final. Failures similarly release resources
before one failed event. Terminal states reject new callbacks. Exact retained
audio retries remain receipts, not new work.

Observer attachment validates the replay cursor and subscribes under the same
session lock. Each observer reads retained events by cursor; coalesced watch
notifications do not lose event ordering. A slow observer gets `observer_lag`
and EOF; an expired reconnect cursor gets `cursor_expired`. Dropping an observer
does not cancel speech work. `read_events` returns a bounded page, status and
`next_cursor`. Provider work never runs under global/session locks.

Call and await `AppState::shutdown()` for verified task joins. Concurrent callers
serialize each worker join; dropping a pending shutdown future leaves the stored
join handle available for a retry. Every successful shutdown return follows all
worker joins and provider release. Dropping the final host requests cancellation
as a fallback; it cannot synchronously await teardown.
The synthetic provider has normal, deliberately blocked, and failing modes;
`calls()` and `live()` are deterministic test instrumentation. Its output always
starts with **SYNTHETIC** and counts samples only. It does **not** infer words from
audio, open a microphone, invoke a model, or bill a provider.

## Current milestone: CLI practice parity

The current milestone lets this Rust core supersede the Convex-based glotcap-web for
daily practice: a user runs a coaching session from the command line, and it picks
up and transcribes their speech, generates replies in the target language and plays
them aloud, and exports the transcript so an LLM can analyze it and produce study
materials. Login, accounts, sync and an external database are out of scope for this
milestone.

- Exists today: the bounded synthetic session core (`pcm_s16le_16000_mono` ingest,
  sequencing and exact retries, bounded replay/event retention, transcript revisions,
  explicit cancellation/failure, observers, verified shutdown), the committed
  Hydra-generated operation definitions and projections under `api/` and `generated/`,
  a synthetic `glotcap` CLI that runs one practice session end to end, Markdown + JSON
  transcript export for study-material generation, and local microphone capture for
  `practice --mic` (captured audio still transcribes only through the synthetic sample
  counter).
- Planned for this milestone: real speech-to-text, LLM and text-to-speech provider
  seams; and audio playback. Behavior rules remain as specified
  in [DOCTRINE.md](DOCTRINE.md).

## Verify

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo build --workspace --all-targets
cargo test --workspace --all-targets
```

Hydra source baseline: `303ba7af54b2c54752c59c1e3a60828290f79e75`.
With that checkout's built `hydra-codegen` binary, from this root:

```sh
/path/to/hydra/target/debug/hydra-codegen write
/path/to/hydra/target/debug/hydra-codegen check
```

Do not cargo-format the standalone generated projections: Hydra owns their exact
bytes. No local Hydra checkout is needed to build the two core crates.

## CLI (synthetic)

`glotcap-server` builds a `glotcap` binary from the committed `generated/cli.rs`
projection. Every command uses the one shared `glotcap_server::tool` dispatch on
a single long-lived `AppState`, and the process calls `AppState::shutdown()`
before exit:

```sh
cargo run -p glotcap-server --bin glotcap -- start-session --format pcm_s16le_16000_mono
cargo run -p glotcap-server --bin glotcap -- practice crates/glotcap-server/tests/fixtures/practice.wav
cargo run -p glotcap-server --bin glotcap -- practice -
```

The five generated unary commands are `start-session`, `append-audio`,
`finish-session`, `cancel-session` and `read-events`. `practice` reads a 16 kHz
mono PCM16 WAV file (or raw PCM on stdin with `-`), appends it in chunks,
finishes the session and prints the final transcript and events. All output is
labeled **SYNTHETIC**: the provider counts samples and does not recognize speech.

`practice --export <path>` writes the finished transcript to a file: Markdown by
default, or JSON with `--format json` (`--format` requires `--export`). The
Markdown starts with `# Transcript`, followed by labelled metadata (target
language, `started_at` as ISO-8601, duration, and the STT/LLM/TTS provider and
model ids — all `synthetic` for now) and one web-compatible
`- **<timestamp> — <Speaker>:** <text>` line per finalized segment. The JSON
export carries the same metadata under `session` and one `events` entry per
finalized segment with `at_ms`, `speaker`, `text` and `is_final`. A write failure
exits non-zero; stdout is unchanged when `--export` is absent. For example:

```sh
cargo run -p glotcap-server --bin glotcap -- practice \
  crates/glotcap-server/tests/fixtures/practice.wav --export transcript.md
cargo run -p glotcap-server --bin glotcap -- practice \
  crates/glotcap-server/tests/fixtures/practice.wav --export transcript.json --format json
```

`practice --mic` captures from the default input device instead of reading a file or
stdin. It requests exactly 16 kHz, mono PCM16 and never resamples or falls back to a
different format: a device that cannot open at that configuration fails with one clear
error naming the device and at least one configuration it does support. `--mic` and a
`FILE` argument are mutually exclusive, and `practice` still requires one of them.
Captured audio is appended in the same 3200-byte (100 ms) chunks as the file flow, so
the session rules are unchanged. Ctrl-C during capture cancels the live session, prints
the normal JSON result with `"status": "cancelled"` and exits with code 130; a cancelled
run never writes an `--export` file. All output remains **SYNTHETIC**: this slice
captures audio but does not recognize speech, call a provider or play anything.

```sh
cargo run -p glotcap-server --bin glotcap -- practice --mic
cargo run -p glotcap-server --bin glotcap -- practice --mic --export transcript.md
```

The per-session audio budget is configurable with `GLOTCAP_MAX_SECONDS` (integer
seconds, `1`–`3600`, default `60`): the `glotcap` binary applies `32000 * seconds`
as the session budget for every command, and rejects a non-integer, zero,
negative or above-ceiling value with a clear message and non-zero exit before
any session is created. The 3600-second ceiling keeps every retained queue and
payload bounded, and the 3200-byte chunk cap is unchanged. For example:

```sh
GLOTCAP_MAX_SECONDS=120 cargo run -p glotcap-server --bin glotcap -- practice crates/glotcap-server/tests/fixtures/practice.wav
```

## MCP over HTTP

`cargo run --locked -p glotcap-server --bin glotcap-http` serves the committed
Hydra-generated MCP manifest at `POST /mcp` on `GLOTCAP_HTTP_BIND` (default
`127.0.0.1:8944`); `GET /healthz` returns `ok`. The host owns one long-lived
`AppState` and calls `AppState::shutdown()` after SIGTERM/Ctrl-C.

The five tools are `start_session`, `append_audio`, `finish_session`,
`cancel_session` and `read_events`, dispatched through the same `tool` function
the library exposes. Requests must send `Content-Type: application/json`,
`Accept: application/json, text/event-stream`, `MCP-Protocol-Version: 2026-07-28`
and `Mcp-Method`; `tools/call` additionally sends `Mcp-Name`. Browser requests
that present an `Origin` header are rejected; there is no CORS policy. Output
remains **SYNTHETIC** (a sample counter), not speech recognition, and no auth or
provider integration is implemented.

## Explicitly missing

No generated REST/SSE HTTP binding, MCP stdio host, shared-service CLI client,
generated TypeScript integration or cross-surface parity verification. The
interrupted empty CLI executable was removed rather than claimed as working.
Native `subscribe` is not yet a subscription-returning branch of a unified
transport dispatch; that is part of future surface integration.

No real provider adapter/trait, external cancellation/flush proof, provider callback
bridge, auth/ownership/CORS/body-size transport policy, codecs, persistent storage,
terminal retention TTL/eviction, UI or migration. No real network benchmark or
continuous/duplex audio transport. A future provider requires explicit drain and
teardown semantics; this synthetic sample counter is not such an implementation.

This implementation is published in the public **TechGodHQ/glotcap** repository
(MIT) and Core CI runs on pull requests and main. No release, tag, billing or
deployment is performed or implied.
See [DOCTRINE.md](DOCTRINE.md) for scope and continuation constraints.
