# USER2-1C ONNX export and sidecar measurements

Measured 2026-12-07 on the Windows 12-logical-CPU AVX2 VM, CPU only. DirectML
is unmeasured. These are single wall-clock runs, not isolated benchmarks:
another semantic benchmark ran concurrently throughout, and compilation,
quantization probes and the native measurement overlapped portions of the
Python benchmark. Do not infer a controlled laptop speedup from these rates.

## Export

Source: `PruhaNLP/USER2-1C-code`, revision
`b587ab2eaf543f8c2e6bdb6a795d656feaf16ca4`. Opset 17; self-contained graphs.

| File | Bytes | SHA-256 |
|---|---:|---|
| model.onnx | 596625956 | 87c6690e151a9071e1a4fc505da65ddc09a6b8376131282f71aa7ff1b4455c2f |
| model-int8.onnx | 150616329 | ebe09d5019c837861cf75d609c79483ec62f4dc479e08a7a1c6c72ed1799102d |

The export manifest also records tokenizer and config hashes. A separate
rerun of `quantize_rowwise.py` reproduced the exact int8 file hash.
Python packages: torch 2.15.0+cpu, transformers 5.26.0,
sentence-transformers 6.3.0, tokenizers 0.23.3, ONNX 1.23.2,
ONNX Runtime 1.32.0, numpy 2.5.5. Native: fastembed 5.16.0,
ort 2.0.0-rc.12 (ORT 1.24.2).

## Conversion and batch drift

200 texts: 100 sampled Jet method headers and 100 synthetic Russian
method-like texts, shuffled, both roles, including five long texts subject
to the 512-token limit. The sentence-transformers reference uses the
named search_document/search_query prefixes, masked mean and L2
normalization, full 768 dimensions. Values shown to six decimal places.

| Model / comparison | Min | P05 | Median | Mean | Max |
|---|---:|---:|---:|---:|---:|
| fp32 b1 vs reference | 1.000000 | 1.000000 | 1.000000 | 1.000000 | 1.000000 |
| fp32 b32 vs reference | 1.000000 | 1.000000 | 1.000000 | 1.000000 | 1.000000 |
| fp32 b1 vs b32 | 1.000000 | 1.000000 | 1.000000 | 1.000000 | 1.000000 |
| Full-range dynamic int8 b1 vs reference | -0.082137 | -0.057053 | 0.017377 | 0.012593 | 0.090233 |
| Full-range dynamic int8 b32 vs reference | -0.084079 | -0.057525 | 0.017172 | 0.011707 | 0.086804 |
| Full-range dynamic int8 b1 vs b32 | 0.978318 | 0.982149 | 0.992524 | 0.991277 | 0.999796 |
| Rowwise int8 b1 vs reference | 0.992327 | 0.994495 | 0.996323 | 0.996204 | 0.997593 |
| Rowwise int8 b32 vs reference | 0.992327 | 0.994495 | 0.996323 | 0.996204 | 0.997593 |
| Rowwise int8 b1 vs b32 | 1.000000 | 1.000000 | 1.000000 | 1.000000 | 1.000000 |

The original ORT per-tensor dynamic int8 export fails both quality and
batch-invariance gates. A small 16-text probe showed reduced-range
per-tensor int8 improved but remained inadequate (min 0.923736, mean
0.954929); this was consistent with AVX2 unsigned/signed saturation.
The selected export quantizes 88 constant MatMul weights to signed int8
storage with a reduced range (-63..63) and per-column scales. Activations
use symmetric per-row scales, unsigned int8 values and a zero point of
128. Embedding-table rows use signed int8 storage and per-row scales.
This passes the 200-text numeric gates, is approximately four times
smaller than fp32, and removes the cross-neighbour activation scale.

The sidecar still runs **each text separately**, regardless of model
type. The real-model protocol test on both the experimental dynamic
and final rowwise model returned byte-identical Base64 vectors for
the same document alone and inside a mixed request; the actual native
2000-document run also checks this. The rowwise result is the preferred
candidate; raw batched execution is not exposed by the sidecar.

## Throughput (2,000 documents per configuration)

Same deterministic sample (seed 1129) of default-scope Jet documents,
pwsd = call path, split method name, signature, trimmed description,
with search_document prefix. Max length 512, four intra-op threads,
CPU only. Native output is 256-dimensional; raw Python ORT uses full
768-dimensional pooling. Time excludes model load and warmup.

| Runtime/model | Inference batch | Seconds | Docs/s | ERP minutes (94,438 methods) |
|---|---:|---:|---:|---:|
| Python ORT fp32 | 1 | 545.61 | 3.666 | 429.39 |
| Python ORT fp32 | 32 | 913.30 | 2.190 | 718.75 |
| Python ORT rowwise int8 | 1 | 540.08 | 3.703 | 425.03 |
| Python ORT rowwise int8 | 32 | 862.99 | 2.318 | 679.16 |
| Native sidecar rowwise int8 (JSON batches of 32) | 1 | 368.06 | 5.434 | 289.66 |

The native number includes JSON/Base64 decoding and vector validation.
The projection is embedding-only: 94,438 / docs-per-second / 60.
The target of an initial ERP index in tens of minutes is not met on
this shared VM; even one hour needs 26.23 docs/s. Mixed-length batch
padding and concurrent CPU load make the batched results slower here.
No claim of a controlled relative speedup or an isolated-laptop result.

## Reproduce

Use a separate Python environment with the packages listed above, a
local pinned source snapshot, and a read-only semantic-bench corpus:

```sh
python tools/export_modernbert.py <snapshot> <output> --source-id PruhaNLP/USER2-1C-code --revision b587ab2eaf543f8c2e6bdb6a795d656feaf16ca4 --dynamic-baseline
python tools/check_modernbert.py <snapshot> <output> <semantic-bench>
python tools/check_modernbert.py <snapshot> <output> <semantic-bench> --model model-int8-dynamic.onnx --quality-only
python tools/check_sidecar.py <sidecar-executable> <output> <semantic-bench>
```

The optional per-tensor file is a rejected experiment, not a release
model. It is not required in the final bundle.

Outstanding acceptance: locked retrieval relevance (fp32 vs int8),
second CPU class (AVX-512/VNNI), Linux release build, DirectML GPU
performance/quality, and end-to-end Java integration. No release/model
distribution is implied by the local export.
## Critic follow-up (2026-12-07): actual sidecar, 256 dimensions

The earlier tables above are historical raw-ORT/full-dimension measurements;
this section supersedes them for selection of the model and sidecar settings.
The native throughput/quality binary was a Windows release build of the new
session-pool path (`sidecar-model`, fastembed 5.16.0, ORT 1.24.2), before the
final diagnostic subscriber change. All output passed through JSON/Base64,
fastembed's tokenizer, masked mean, 256-component truncation and renormalization.
CPU only, VM with 12 logical CPUs; no DirectML measurement.

## Candidate graphs and parity

`quantize_candidates.py` produced:
- A: symmetric 8-bit MatMulNBits, block size 32, 88 constant MatMuls;
  279,534,959 bytes. Successful native inference verifies 8-bit op support
  in the pinned ORT 1.24.2 runtime (the exporter uses Python ORT 1.32.0).
- B: static QDQ of the same 88 constant MatMuls, per-channel reduced-range
  signed weights and unsigned activation scales, MinMax calibration on 100
  Jet + 100 IRP method texts (separate deterministic seed). 266,781,308 bytes.
  Constant activation scales, not a per-request dynamic quantizer.
- Existing rowwise int8: 150,616,329 bytes (3.96× smaller than fp32).
  Unlike A/B it also quantizes the embedding table. File size is measured;
  proportional process RAM savings are not asserted.

Acceptance sample: 70 Jet + 65 IRP + 65 ERP5K real exported method texts
(pwsd, seed 1129), with five concatenations of real descriptions verified to
exceed 512 tokens; all 200 ru/en query strings from en.yaml and erp.yaml.
Reference: local sentence-transformers snapshot, 512-token truncation,
role prompts, mean pooling, truncate to 256 and renormalize. Same samples
for every model, no synthetic template texts. No benchmark corpus copies.

| Model | Role | Min cosine | P05 | Median | Mean | Max |
|---|---|---:|---:|---:|---:|---:|
| FP32 | document | 1.000000 | 1.000000 | 1.000000 | 1.000000 | 1.000000 |
| FP32 | query | 1.000000 | 1.000000 | 1.000000 | 1.000000 | 1.000000 |
| A weight-only | document | 0.999817 | 0.999871 | 0.999915 | 0.999913 | 0.999947 |
| A weight-only | query | 0.999903 | 0.999925 | 0.999945 | 0.999943 | 0.999962 |
| B static | document | 0.703693 | 0.738613 | 0.821043 | 0.812226 | 0.908705 |
| B static | query | 0.829092 | 0.865279 | 0.902716 | 0.899496 | 0.937314 |
| Rowwise | document | 0.993181 | 0.994254 | 0.996548 | 0.996409 | 0.998642 |
| Rowwise | query | 0.995727 | 0.997166 | 0.997974 | 0.997873 | 0.998951 |

All four models returned **byte-identical** vectors for 10 probes per role
embedded alone vs in mixed JSON transport requests (singleton inference).
Length-sorted micro-batch 4 was also compared against singleton outputs on
all 200 documents *per model*: min cosine 1.000000, max absolute component
delta 0, byte identical for FP32, A, B and rowwise. Thus all pass the
micro-batch-vs-alone 0.995 gate and 1e-6 tolerance on these samples.
B nevertheless fails parity to the reference badly and is rejected.

## Alternating throughput

64 identical pwsd Jet documents sampled from the 2,000-document seed-1129
set for every timed trial, transport chunks of 32, untimed model load and
warmup of 32 docs. First two cycles: FP32, A, B, rowwise, FP32, A, B, rowwise.
CPU usage measured by Windows GetSystemTimes over 500 ms before configure
AND after warmup immediately before every timed run: **100.0% for all 18
runs at both checkpoints**. Concurrent external workload varied despite
the same reported utilization; short trials show substantial spread.
No compilation or calibration was running during these timed runs.
These are exploratory paired measurements, not controlled isolated-laptop
numbers; do not treat the median of two trials as a definitive speedup.

| Model | Bytes | Trial 1 docs/s | Trial 2 docs/s | Median docs/s | ERP minutes (median) | CPU before each |
|---|---:|---:|---:|---:|---:|---:|
| FP32 | 596,625,956 | 3.235 | 5.359 | 4.297 | 366.29 | 100%, 100% |
| A weight-only | 279,534,959 | 0.714 | 1.087 | 0.901 | 1747.21 | 100%, 100% |
| B static | 266,781,308 | 3.165 | 6.480 | 4.823 | 326.38 | 100%, 100% |
| Rowwise | 150,616,329 | 4.876 | 7.041 | 5.958 | 264.16 | 100%, 100% |

One session, four intra-op threads, inference batch 1. A is excellent in
quality but drastically slower than FP32 on this path. B sometimes runs
faster but is unusable in quality. **Neither new candidate is an acceptable
speed improvement.** Rowwise beat FP32 in both adjacent cycles here
(1.51× / 1.31×), but the noisy machine and prior negative timing mean its
robust advantage remains file size, not a universal CPU speed guarantee.

## Session scaling and micro-batches

Two repeated cycles: 1×4, 2×4, 3×2, 4×2 (sessions × intra-op threads),
then 1×4 with length-sorted micro-batch 4. Rowwise model, same 64 docs,
same setup. Every CPU sample was 100% before configure and before timing.

| Sessions | Threads/session | ONNX batch | Trial 1 docs/s | Trial 2 docs/s | Median docs/s | ERP minutes |
|---:|---:|---:|---:|---:|---:|---:|
| 1 | 4 | 1 | 5.667 | 3.022 | 4.345 | 362.27 |
| 2 | 4 | 1 | 8.658 | 10.389 | 9.524 | 165.27 |
| 3 | 2 | 1 | 11.599 | 10.255 | 10.927 | 144.04 |
| 4 | 2 | 1 | 13.719 | 12.306 | 13.013 | 120.96 |
| 1 | 4 | 4 | 5.006 | 8.668 | 6.837 | 230.22 |

Micro-batch 4 met the numerical gate with zero component difference on the
200-document sample, but was 0.88× singleton in the first cycle and 2.87×
in the second. No reliable speed advantage; do not make it the default.
The generic protocol default is one session, four threads, singleton
inference, for conservative RAM usage and arbitrary local models.

Recommended **USER2 bulk config on this 12-logical-CPU VM**, given sufficient
RAM: rowwise int8, sessions=4, intra_threads=2, micro_batch=1,
max_length=512, truncate_dim=256, document prefix `search_document: `
and query prefix `search_query: ` (or let Java apply them exactly once).
Use a separate query-only sidecar with one session and two threads, same
model/limits/prefixes/dim. Four bulk sessions win both cycles; projected
94,438 / 13.013 / 60 = **121 minutes** embedding-only (115–128 from the
two trials). This does not reach the tens-of-minutes goal under the measured
load, and concurrent query activity or indexing work is additional.

Reproduce in an environment with the previous dependencies plus PyYAML:
```sh
python -B tools/quantize_candidates.py <model-dir> <semantic-bench-dir> --candidate weight
python -B tools/quantize_candidates.py <model-dir> <semantic-bench-dir> --candidate static
python -B tools/measure_sidecar.py <release-binary> <model-dir> <snapshot> <semantic-bench-dir> --phase quality
python -B tools/measure_sidecar.py <release-binary> <model-dir> <snapshot> <semantic-bench-dir> --phase speed --count 64
```
## Review findings and verification

| Finding | Implementation | Verification |
|---:|---|---|
| 1 | `tools/quantize_candidates.py`, `measure_sidecar.py`; retain rowwise export | Candidate graphs: 88 8-bit MatMulNBits; static 176 Q / 264 DQ nodes. Native cosine, identity and alternating throughput tables above. |
| 2 | `src/sidecar.rs`: independent sessions, scoped workers, order restoration, token-length-sorted document micro-batches | `real_model_batch_independence` (two sessions, cross-slot identity), `real_model_stdout_and_microbatch`, measured 1–4 sessions above. Final release probe: 16 real Jet texts on 4×2 vs 1×4, byte-identical; 4×2 alone vs mixed also byte-identical. |
| 3 | `src/sidecar.rs`: expected PID env and nonzero mismatch; README dedicated Java spawning thread / Job Object | `parent_pid_mismatch_is_error` Linux-only process test, wired to Linux CI; not run on Windows. |
| 4 | `.github/workflows/release.yml`: sidecar jobs run after add-in release and upload separate assets | Diff against HEAD confirms the original Windows add-in steps, ZIP names and release creation unchanged except exporting version to downstream jobs. CI not executed locally. |
| 5 | `Cargo.toml`: offline `sidecar-model` feature; Windows-only DirectML; CI zigbuild glibc 2.28 and objdump/ldd ABI gate | `cargo tree --locked --features sidecar-model --target x86_64-unknown-linux-gnu -e normal` has no hf-hub, native-tls, openssl or ureq. ORT's build-script download TLS is separate. WSL reports no installed distributions, so real ELF symbol/dependency inspection remains the Linux CI acceptance gate. |
| 6 | `src/sidecar.rs`, `src/protocol.rs`: bounded byte reader, strict decoding with ID preservation, blank skipping, Unicode scalar cap | `malformed_and_bounded_lines_recover` process test (invalid UTF-8, blank, unknown field/ID, oversized line, oversized Cyrillic text, next valid request). |
| 7 | `src/core.rs`, `src/lib.rs`: reject zero/invalid query vectors; hybrid keyword fallback with degraded/error, dense error | `hybrid_failed_query_degrades_to_keyword` through FFI injects dimension-correct all-zero query vector, proves same hits as keyword and dense embed_failed. |
| 8 | `README.md` Changes section; new error constants in `src/protocol.rs` used by DLL and sidecar | `configure_echoes_dim_and_config`, protocol and hybrid regression tests. |
| 9 | `tools/measure_sidecar.py`, `check_modernbert.py`: real docs, intents, truncated reference | 400 texts, all candidates through native release sidecar. Quality table above. |
| 10 | `build.rs`, `src/sidecar.rs`, `tests/sidecar_process.rs` | Feature-gated real tests report ignored when env unset, pass when valid, and invalid directory deliberately fails (exit 101). Stdout-purity process test covers configure, embed, micro-batch and load failure. |
| 11 | README: mandated separate query sidecar/small bulk requests | Serial protocol would still block a dedicated in-process session; separate process isolates the queue. Java integration remains outside this worktree. |
| 12 | README VC++ redistributable; `src/sidecar.rs` stderr tracing subscriber at WARN, explicit load failure diagnostic | Fastembed process tests assert each stdout line is JSON and stderr contains failure diagnostic. |

The Windows feature suites were run with the local model path. No DirectML
GPU or Linux runtime is available here. The Linux acceptance guard and
parent test are required before distributing that artifact, and locked
retrieval relevance and Java supervision/integration remain external gates.

### Build receipt (Windows x86_64)

| Command / condition | Result |
|---|---|
| `cargo test --locked` | 114 passed (107 lib + 5 sidecar + 2 process), 1 pre-existing ignored |
| `cargo test --release --locked --features fastembed` with valid model dir | 122 passed (113 lib + 6 sidecar + 3 process), 2 pre-existing ignored |
| `cargo test --release --locked --features sidecar-model --bin rcore-sidecar --test sidecar_process` with valid model dir | 9 passed (6 sidecar + 3 process) |
| Same offline target test command, env unset | 7 passed, 2 explicitly ignored with reason |
| Real-model unit test with invalid model dir | Expected nonzero 101, model_load_failed, no silent skip |
| `cargo build --locked --release --features fastembed --lib` | Windows rcore.dll built |
| `cargo build --locked --release --features sidecar-model --bin rcore-sidecar` | Windows offline sidecar built |
| `git diff --check` | Clean |

Final Windows package input DirectML.dll follows the ORT symlink to
18,527,776 actual bytes; CI materializes those bytes into the ZIP staging
directory. No commits or pushes.
