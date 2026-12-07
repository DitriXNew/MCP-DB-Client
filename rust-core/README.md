# rcore — Rust search core

`rcore` provides semantic + keyword + hybrid search, regex (`grep`), and line
slicing (`get_segment`) for the 1C MCP component, over a JSON-in / JSON-out C
ABI.

It compiles to a **cdylib** (`rcore.dll`) that the C++ component loads at
**runtime** (`LoadLibrary` + `GetProcAddress`, see
[`http-1c-dll/src/RustCore.h`](../http-1c-dll/src/RustCore.h)) — it is **not**
linked into the component. This is deliberate: ort/onnxruntime require the
dynamic CRT (`/MD`), but the C++ 1C component can't compile under `/MD`
(`std::basic_stringstream<char16_t>` hits MSVC C2491), so the search core ships
as a separate `/MD` DLL with a self-contained static onnxruntime. One
`libhttp1cWin.dll` then serves both distributions:

- **lite** — `rcore.dll` absent → the `search`/`grep`/`get_segment`/
  `list_collections` tools return a structured `rag_not_installed` result.
- **full** — `rcore.dll` present (next to the component) + `DirectML.dll` → real
  search.

## Crate layout

```
rust-core/
├── Cargo.toml             # cdylib + sidecar bin; pinned deps; feature-gated `fastembed`
├── .cargo/config.toml     # +crt-static for the MOCK/staticlib path (see CRT note)
└── src/
    ├── sidecar.rs             # standalone JSON-lines embedding process
    ├── lib.rs                 # C ABI + JSON dispatch + request parsing + e2e tests
    ├── core.rs                # process-global store (Lazy<RwLock<Core>>) + async worker
    ├── embed.rs               # Embedder trait + deterministic MockEmbedder (tests)
    ├── fastembed_embedder.rs  # real FastEmbedder (feature `fastembed`; DirectML/CPU)
    ├── filter.rs              # combinable meta filters (`filter` field: any/all/tags)
    ├── grep.rs                # RE2-style regex scan over stored segment text
    └── protocol.rs            # JSON success/error envelope + error codes
```

## FFI contract

All data crosses as **JSON strings**. Four `extern "C"` exports:

| Function | Signature |
|----------|-----------|
| `rcore_version` | `char* rcore_version(void)` → `{"name","version","abi"}` |
| `rcore_dispatch` | `char* rcore_dispatch(const char* method, const char* payload_json)` → envelope |
| `rcore_free_string` | `void rcore_free_string(char* s)` |
| `rcore_shutdown` | `void rcore_shutdown(void)` |

`rcore_dispatch` is the single generic entry point. Envelope: success
`{"ok":true,"result":...}`, failure `{"ok":false,"error":{"code","message"}}`.
Unknown method → `unknown_method`; bad JSON → `bad_payload`; bad regex →
`bad_pattern`. Panics are caught at the boundary (`catch_unwind`) and surface as
`internal` — they never unwind across the C ABI.

**Methods:** `configure`, `index_segments`, `index_raw`, `search`
(`mode: dense|keyword|hybrid`, single / comma-list / all collections), `grep`,
`get_segment`, `stats`, `list_collections`, `list_models`, `reset`,
`delete_document`, `delete_collection`. Ingest is **async** (returns
immediately; a background worker pool embeds; collections expose a two-axis
`text_ready` / `vector_status` state, polled via `stats` /
`list_collections`).

**Chunking (`index_raw`):** the optional `chunk_cfg` object overrides the
line-granular token-budget chunker — `target_tokens` (default 300),
`max_tokens`, `overlap_lines` (default 2) — and `boundary_regex` makes
chunking **structure-aware**: a line matching the regex always starts a new
chunk, and no overlap is carried across the boundary, so a chunk never glues
the tail of one section to the head of the next. A region bigger than the token
budget still splits into several chunks with normal overlap *inside* it. Two
companion knobs refine it (both only meaningful alongside `boundary_regex`):

- `boundary_lead_regex` — a line matching it immediately above a boundary
  (with interleaved blanks) is pulled INTO the boundary's chunk, not left in
  the previous one. The VA plugin sets it to `^[ \t]*[@#]` so a Gherkin
  scenario's leading `@tags` / `#comments` stay with that scenario.
- `prepend_header` (bool) — the document's pre-first-boundary header (e.g. the
  `Функционал:`/`Feature:` title + description + `Background` above the first
  scenario) is prepended, capped to ~200 tokens, to **every later chunk's embed
  text only** — restoring feature context to each scenario's embedding. The
  stored `text` and line ranges stay pure source (grep / get_segment unchanged).

The VA plugin uses all three to chunk `.feature` files per Gherkin scenario.
An invalid `boundary_regex` / `boundary_lead_regex` fails the whole call with
`bad_pattern` before any state is touched.

**Hit meta:** `search` hits echo the **effective** meta — the document-level
`meta` overlaid by the segment-level `meta`, segment winning on collision. It
is the same view the `filter` clauses match against, so what filtered a hit in
is exactly what the hit reports back (segment-level labels stay visible).

**Collection registry:** each collection carries an optional `description`,
set via the `collection_description` field on `index_segments` **or**
`index_raw` (same semantics on both: last non-empty wins);
`list_collections` returns `{name, description, n_docs, n_segments,
vector_status, text_ready}` so a caller can discover what is searchable and
scope `search` to one or several collections.

## Embedder: mock (tests) vs real (`fastembed` feature)

The `Embedder` trait has two impls:

- **`MockEmbedder`** (dim 64, deterministic token hash) — used by `cargo test`.
  **Test-only**; not a production search backend.
- **`FastEmbedder`** (feature `fastembed`) — fastembed 5.16 + ort 2.0.0-rc.12 +
  the multilingual-e5 family (L2-normalized, `query:`/`passage:` prefixes).
  A separate `query` model instance plus a **bulk pool** of `embed_workers`
  model sessions, because `fastembed::embed` is `&mut self` — a shared mutex
  would let a bulk reindex block queries. Multiple bulk workers embed jobs
  concurrently (CPU is forced when `embed_workers > 1`, since concurrent
  DirectML sessions are unsupported); query embeddings stay prioritized.

`configure` selects the backend: `model` / `model_path` non-empty (with the
feature compiled in) → `FastEmbedder`. In production an omitted model selects
the default real model; missing backend or model-load failure is a structural
`model_load_failed` error. Only unit tests use the mock. `embed_workers`
sizes the bulk pool: absent ⇒ **1**; `0` ⇒ auto (`ncpu/2` clamped to 1..=4);
`n` ⇒ exactly n. **Each bulk worker is a separate model session — a full model
copy in RAM** (e5-small fp32 ≈ 0.5–1.5 GB per session under load, plus one
query session), so `auto` on a big server can cost ~5 model copies. The ONNX
inference sub-batch is a flat **32 texts per session**: peak inference memory
scales with `batch × seq_len²` (attention tensors) and onnxruntime's arena
keeps that high-water mark for the session's lifetime, so a small fixed batch
bounds the peak at roughly ~1 GB per session with negligible CPU throughput
loss. There is no hard memory quota in the core; size the pool to your RAM.

**`trim_memory`** drops the bulk sessions to give that RAM back once an ingest
is done (call it when `stats` reports `vector_status: ready`): the query
session stays loaded, and the next ingest lazily re-creates the bulk sessions
from the same model/config. Idempotent; `{"ok":true,"result":{"trimmed":bool}}`
(`false` = no embedder yet). A no-op on the mock backend.

**Model whitelist:** `model` must be one of the built-in names (matched
case-insensitively; empty/absent ⇒ the default):

| name | dim |
|------|-----|
| `multilingual-e5-small` (default) | 384 |
| `multilingual-e5-base` | 768 |
| `multilingual-e5-large` | 1024 |

`list_models` returns the same list —
`{"ok":true,"result":{"default":"multilingual-e5-small","models":[...]}}` — and
works before `configure` and in the lightweight build, so a client can render a
model dropdown unconditionally. An unknown `model` name makes `configure` fail
with a structural `bad_model` error (message lists the supported names) before
any state is touched; this validation is identical with or without the
`fastembed` feature. A non-empty `model_path` (offline local files) bypasses
the whitelist — local files are loaded by path, not by name. The directory must
contain these files (flat layout; the hf-hub *cache* layout
`models--*/blobs|snapshots` is NOT accepted):

```
<model_path>/onnx/model.onnx        (or <model_path>/model.onnx)
<model_path>/tokenizer.json
<model_path>/config.json
<model_path>/special_tokens_map.json (optional)
<model_path>/tokenizer_config.json
```

A quantized ONNX works too — just name it `model.onnx`; no other file names are
probed.

**Model cache:** `configure`'s optional `cache_dir` sets the directory the
built-in model is downloaded into / loaded from (the fastembed/hf-hub cache
root, created on demand). Empty/absent ⇒ fastembed's default cache location.
Only meaningful for the builtin `model` path; `model_path` reads its files
directly and never touches a cache. `cache_dir` is echoed back by `configure`
alongside `model` / `model_path`.
**GPU:** `configure` `device: cpu | dml | auto` (default `auto`) registers the
DirectML execution provider on Windows. Legacy `auto` retains its best-effort
CPU fallback; explicit `dml` fails on provider registration errors. The full package therefore ships
`DirectML.dll` (a hard import of the onnxruntime prebuilt).

## Memory-ownership rule (critical)

> Every `char*` returned to C is allocated by **Rust** (`CString::into_raw`) and
> must be freed **only** by `rcore_free_string`. **Never** call C's
> `free`/`delete` — that is a cross-CRT / cross-DLL free and corrupts the heap.

Input pointers are borrowed (never freed by Rust). The C++ `RustString` RAII
wrapper frees via the **loaded** `rcore_free_string`, keeping ownership inside
`rcore.dll`.

## CRT: fastembed `/MD`

- [`.cargo/config.toml`](.cargo/config.toml) pins the dynamic CRT for the Windows MSVC target.
- The **fastembed** `rcore.dll` needs the **dynamic** CRT (`/MD`): ort's prebuilt
  onnxruntime is `/MD`, so `+crt-static` fails to link (`__imp_*` unresolved).
  Build it with `RUSTFLAGS="-C target-feature=-crt-static"` (which CMake's
  `RCORE_FASTEMBED=ON` path sets automatically). onnxruntime is statically linked
  into `rcore.dll` — there is **no** `onnxruntime.dll`.

## Build

```sh
# Mock unit tests (fast, no ort):
cargo test

# Real embedder tests (compiles ort; needs the dynamic CRT + network for the model):
RUSTFLAGS="-C target-feature=-crt-static" cargo test --features fastembed

# Production rcore.dll (cdylib) — usually via CMake's full build:
#   cmake .. -DRCORE_FASTEMBED=ON      (drops rcore.dll next to the component)
RUSTFLAGS="-C target-feature=-crt-static" \
  cargo build --release --features fastembed --target x86_64-pc-windows-msvc
# → target/x86_64-pc-windows-msvc/release/rcore.dll
```


## Embedding sidecar (protocol 1)

`rcore-sidecar` is an independent process, not an FFI client. Build:

```sh
cargo build --locked --release --features sidecar-model --bin rcore-sidecar
cargo test
# Real model protocol test (set RCORE_SIDECAR_TEST_MODEL_DIR to the exported directory):
cargo test --release --features sidecar-model --bin rcore-sidecar --test sidecar_process
```

Windows x86_64 requires the Microsoft Visual C++ x64 2015–2022 Redistributable
(dynamic CRT, /MD) and the matching DirectML.dll (the release ZIP includes it);
Linux x86_64 is CPU-only with glibc 2.28 or newer and GCC 8-era runtime
ABI limits (GLIBCXX_3.4.25, CXXABI_1.3.11, GCC_7.0.0). The release uses the
offline sidecar-model feature (no Hugging Face download code); fastembed
retains online downloads for rcore.dll. The model is not bundled.
The default-feature binary is useful for protocol tests but cannot configure a
model. Java owns model download, process supervision, indexing and vector cache.
The add-in release can succeed without a platform sidecar asset if that
sidecar's build, test, packaging or upload fails. Java must then continue
with keyword-only search and an actionable message (install the matching
platform sidecar from a successful release, or configure a local binary).

### Transport

UTF-8 JSON lines on stdin/stdout: one request per line, one response per line,
flushed immediately; requests execute serially in arrival order. The optional
`id` (any JSON value, default null) is echoed. There is no startup banner.
ORT/tracing warnings and errors go to stderr; drain it separately. EOF exits normally; `shutdown`
acknowledges then exits. On Linux the process registers
`PR_SET_PDEATHSIG(SIGKILL)`. Java must supply its own process ID via
`RCORE_SIDECAR_PARENT_PID` or `--parent-pid <pid>` (the flag wins);
a mismatch exits nonzero on stderr, including
reparenting before startup. Without either setting only a parent change during
registration can be detected. Spawn from a dedicated long-lived Java thread:
Linux parent-death signals follow the spawning thread, not just the process.
PID 1 is valid when it is the expected JVM. On Windows Java must place each
sidecar in a Job Object with `KILL_ON_JOB_CLOSE`. The flag is accepted
on Windows but does not replace the Job Object. Unknown arguments,
repeated flags and invalid flag PIDs exit nonzero with a stderr diagnostic.

Request: `{"id":1,"method":"info","params":{}}`.
Success: `{"id":1,"ok":true,"result":{...}}`.
Error: `{"id":1,"ok":false,"error":{"code":"bad_payload","message":"..."}}`.
This is not JSON-RPC: the `jsonrpc` field is rejected.
Blank/whitespace-only lines are ignored. Invalid UTF-8 or malformed JSON
receives `bad_payload` with its top-level ID if recoverable (otherwise null);
valid JSON with a bad request shape echoes its ID.
The line limit is 8 MiB excluding LF (oversized lines are drained, with
`request_too_large` and null ID); each text including the prefix is limited to
65,536 Unicode scalar values before tokenization (`text_too_large`).
An embed request can contain at most 1024 texts (`request_too_large`).
Errors do not stop the protocol. Error codes: `bad_payload`,
`unknown_method`, `model_load_failed`, `not_configured`, `embed_failed`,
`internal`, `request_too_large`, `text_too_large`, `invalid_config`.
An error never carries partial vectors.

### configure

```json
{"id":1,"method":"configure","params":{"model_path":"/models/user2","model_file":"model-int8.onnx","max_length":512,"intra_threads":4,"device":"cpu","truncate_dim":256,"query_prefix":"","document_prefix":""}}
```

`model_path` is required (a local directory); `model_file` defaults to
`model.onnx` and must be a single ONNX filename in that directory. Use a
self-contained ONNX graph with transformer inputs `input_ids`,
`attention_mask` (optional `token_type_ids`) and token embeddings
`last_hidden_state`. Required companion files: `tokenizer.json`,
`tokenizer_config.json` (valid `pad_token`, `model_max_length`, right
padding and truncation), `config.json` (pad token id),
`modules.json`, `1_Pooling/config.json`. `special_tokens_map.json` is
optional; the tokenizer must already contain its special tokens when omitted.
The module chain must be Transformer + mean Pooling (including prompt tokens),
optionally Normalize. Dense, last-token and other chains are rejected until
supported. The sidecar applies masked mean pooling and L2 normalization.

`max_length` defaults to 512, range 2–512, capped by model/tokenizer limits.
`intra_threads` defaults to max(1, floor(available_parallelism / 2))
per session, where available_parallelism is Rust's available logical CPU
count (1 if unavailable). Explicit values must be in 1..=available_parallelism
and sessions × intra_threads must not exceed 2 × available_parallelism;
violations return `invalid_config` with the applicable limit.
Tokenizer-internal parallelism is disabled in the sidecar; ONNX sessions
provide the parallelism instead. `sessions` defaults to
1 (conservative fixed RAM budget), range 1–4. `micro_batch` defaults to 1,
range 1–32; opt-in only for documents. `device` defaults to `cpu`;
`dml` explicitly requests Windows DirectML, with an error on registration
failure (ORT may partition unsupported graph operations onto CPU). No
automatic model/provider selection or mock fallback. `truncate_dim`, if
omitted, uses the full model dimension. Both prefixes default to empty: Java
can apply its own templates exactly once. For USER2, use `search_query: `
and `search_document: ` either in Java or configure, never both.

The success result contains:

- `configured:true`, `model_fingerprint` (lowercase SHA-256 of exact ONNX
  bytes), `file_sha256` (filename-to-SHA-256 map for every loaded file);
- `max_length` (effective tokenizer truncation), `model_dim`, `dim` (default
  output dimension), `module_chain:["mean_pooling","l2_normalize"]`;
- `device`, `intra_threads`, `sessions`, `inference_batch_size` (document
  micro-batch size), `query_batch_size:1`,
  `query_prefix`, `document_prefix`.

Each session owns an independent model instance (memory scales with sessions).
A valid configure attempt unloads all old sessions before loading new ones. A load failure leaves the process
unconfigured; malformed configuration does not replace the old model.
Include the hashes, effective limits, prefixes, chain and output dimension
in Java's cache identity. No network fetches occur in the sidecar.

### embed

```json
{"id":2,"method":"embed","params":{"texts":["search_document: first method","search_document: second method"],"role":"document","truncate_dim":256}}
```

`role` is `document` or `query` (lowercase). The optional `truncate_dim`
overrides the configured default for this request; it must be in 1..model_dim.
After taking the first d components, the vector is re-normalized. The result
is `{"dim":256,"encoding":"base64-f32le","vectors":["...","..."]}`.
Each string is standard padded Base64 of exactly `dim * 4` bytes, IEEE 754
float32, **little endian**, no header. Count and order match input. An empty
list returns an empty list. All vectors are finite and have unit, nonzero
norm; any inference/count/dimension/norm error fails the whole request.
Java can decode with Base64 and a little-endian ByteBuffer, then convert to
float16 for storage if desired.

By default every text is inferred independently at **batch 1**, across
independent sessions; a JSON batch is only a transport batch. With
`micro_batch > 1`, document texts are sorted by actual truncated token count
and grouped into small ONNX batches, then results restored to input order.
Query texts always use singletons. Micro-batching is experimental; include
its setting in the cache identity and do not enable without quality validation. Dynamic activation quantization can change a vector when its
neighbours change; singleton inference prevents incremental/full-index drift.
Do not compare batched dynamic-int8 benchmark output with persisted singleton
vectors as if identical.

**Query priority:** Java must run a separate query-only sidecar (one session,
small thread budget) alongside its bulk sidecar, with identical model hashes,
limits, prefixes and truncation. The protocol is serial, so a dedicated session
inside this process would still wait behind the stdin/stdout dispatch loop.
Send bulk work in small requests (e.g. 32 texts); do not enqueue queries on
the bulk stream. The query process costs an additional model copy but never
waits behind bulk requests.

### info / shutdown

`{"id":3,"method":"info"}` returns
`{"protocol":1,"version":"0.1.0","fastembed":true,"directml":true,"model":{...}}`
where `model` is the configure result or null and `directml` reports compiled
support, not device availability. `{"id":4,"method":"shutdown"}` returns
`{"shutdown":true}` and terminates.

### USER2 export and measurement

Scripts in `tools/` work with a local sentence-transformers snapshot and a
separate Python environment. Export requires torch, transformers, onnx and
onnxruntime; measurement also needs sentence-transformers and numpy. Use a
pinned upstream revision, no downloads during conversion or measurement.

```sh
python tools/export_modernbert.py <snapshot-dir> <output-dir>
python tools/check_modernbert.py <snapshot-dir> <output-dir> <semantic-bench-dir>
```

The export writes a self-contained fp32 graph and a rowwise-activation int8 graph
(reduced-range per-column MatMul weights, per-row embedding weights), along with tokenizer/module configs.
The raw Python check and native acceptance script use real bilingual method/query samples, including long
truncated texts. The original throughput recipe uses CPU-only ORT on 2,000 deterministic Jet
pwsd documents at 4 intra-op threads, batch 1 and 32. The benchmark corpus
is read-only and not copied into this repository. The real-model Rust test
checks the actual sidecar's int8 document invariance and fingerprint.
The optional `--dynamic-baseline` export reproduces batch-dependent per-tensor
activation quantization; it is an experiment, not the recommended model.
For actual binary throughput (same sample, including the wire protocol):

```sh
python tools/check_sidecar.py <sidecar-executable> <output-dir> <semantic-bench-dir>
```

For the revised acceptance run (200 real method descriptions and 200 real queries,
256 dimensions, actual release binary), and alternating throughput:

```sh
python tools/quantize_candidates.py <output-dir> <semantic-bench-dir> --candidate weight
python tools/quantize_candidates.py <output-dir> <semantic-bench-dir> --candidate static
python tools/measure_sidecar.py <sidecar-executable> <output-dir> <snapshot-dir> <semantic-bench-dir> --phase quality
python tools/measure_sidecar.py <sidecar-executable> <output-dir> <snapshot-dir> <semantic-bench-dir> --phase speed
python tools/check_session_identity.py <sidecar-executable> <output-dir> --harness <semantic-bench-dir>
python tools/check_session_identity.py <sidecar-executable> <output-dir> --count 48 --rounds 3 --baseline <pre-fix-executable>
```

See [measured export parity, batch drift and throughput](tools/MEASUREMENTS.md).
For the tested 12-logical-CPU VM, the recommended USER2 bulk configuration
is the rowwise model, four sessions of two intra-op threads, singleton
inference, 512 tokens and 256 dimensions; use a separate one-session/two-thread
query process. The protocol retains the conservative one-session default.
The measured embedding-only ERP projection for the bulk pool is about 121
minutes under full machine load, not tens of minutes.

### Changes for existing rcore.dll callers

- Production `configure {}` loads/downloads multilingual-e5-small unless a local
  model or supported built-in name is supplied. Loading errors now return
  `model_load_failed`, not a successful mock configuration. Lightweight builds
  without fastembed cannot load a real model.
- Indexing before configure stores lexical text but counts segments without
  embeddings as failed; no fabricated vectors are indexed.
- Dense search with an invalid/missing query embedding returns `embed_failed`.
  Hybrid search instead returns successful keyword-only hits and
  `degraded:true`, `error:{code:"embed_failed",message:"..."}` in the result.
  Scores and min_score use keyword semantics for that degraded result.
- Sidecar errors additionally include `not_configured`, `request_too_large`,
  `text_too_large` and `invalid_config`. No partial vector arrays are returned.
