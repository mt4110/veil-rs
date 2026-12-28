# PR-224: Deterministic Continuous Fuzz Regression Suite for `veil-core`

## SOT

- Scope: Add deterministic PRNG (`Xorshift64*`, configurable via `VEIL_FUZZ_ITERS`, default `2500`) and curated adversarial regression corpus tests in `crates/veil-core/tests/fuzz_regression.rs`.
- Non-goals: No changes to `Cargo.toml`, `Cargo.lock`, `third_party/manifest.json`, or production runtime dependencies.

## What

- Added `crates/veil-core/tests/fuzz_regression.rs` exercising `scan_data`, `scan_content`, `apply_masks`, and `apply_masks_spans` across:
  - Synthetic AWS/GitHub secret detection and benign zero-finding controls (`FP = 0`).
  - Unicode zero-width (`U+200B`, `U+FEFF`), BiDi RLO (`U+202E`), NUL bytes, deep nesting, and pathological repeated-token ReDoS inputs.
  - 2,500+ deterministic mutations asserting zero panics and bounded runtime.

## Verification

- `cargo fmt --all -- --check`: PASS
- `cargo clippy --locked -p veil-core --all-targets -- -D warnings`: PASS
- `cargo test --locked -p veil-core`: 118 passed, 0 failed, 1 ignored (`fuzz_regression` 3/3 PASS in 0.38s)

## Evidence

- `git diff origin/main..HEAD -- Cargo.toml Cargo.lock` is empty.
- Zero Python files introduced.
