# PR-224: Deterministic Continuous Fuzz Regression Suite & BiDi/Zero-Width Evasion Hardening for `veil-core`

## SOT

- Scope:
  - Add deterministic PRNG (`Xorshift64*`, configurable via `VEIL_FUZZ_ITERS`, default `2500`) and curated adversarial regression corpus tests in `crates/veil-core/tests/fuzz_regression.rs`.
  - Harden `veil-core` line scanning (`crates/veil-core/src/scanner/mod.rs`) against zero-width and Unicode BiDi override/isolate obfuscation (`U+200B..=U+200F`, `U+202A..=U+202E`, `U+2060`, `U+2066..=U+2069`, `U+FEFF`) while preserving exact original UTF-8 byte spans for masking and zero overhead on normal lines.
- Non-goals: No changes to `Cargo.toml`, `Cargo.lock`, `third_party/manifest.json`, or production runtime dependencies.

## What

- Added `crates/veil-core/tests/fuzz_regression.rs` exercising `scan_data`, `scan_content`, `apply_masks`, and `apply_masks_spans` across:
  - Synthetic AWS/GitHub secret detection (raw and BiDi/zero-width obfuscated) and benign zero-finding controls (`FP = 0`).
  - Unicode zero-width (`U+200B`, `U+FEFF`), BiDi RLO (`U+202E`), NUL bytes, deep nesting, and pathological repeated-token ReDoS inputs.
  - 2,500+ deterministic mutations asserting zero panics and bounded runtime.
- Updated `crates/veil-core/src/scanner/mod.rs` (`scan_line`) with `is_invisible_or_bidi` and `StrippedText` so lines containing invisible/BiDi control characters are also matched in stripped form, mapped back to exact original `FindingSpan` byte offsets, deduplicated via `seen_matches`, and masked safely without UTF-8 slicing panics.
- Added unit regression tests (`scan_content_detects_bidi_and_zero_width_obfuscated_secrets`) covering obfuscated AWS access keys, obfuscated GitHub PATs, and benign Rust/Japanese zero-FP verification.

## Verification

- `cargo fmt --all -- --check`: PASS
- `cargo clippy --workspace --locked --all-targets -- -D warnings`: PASS
- `cargo test --workspace --locked`: 532 passed, 0 failed, 1 ignored (including `scan_content_detects_bidi_and_zero_width_obfuscated_secrets`, `scan_content_does_not_apply_jp_normalization_to_secret_rules`, and `fuzz_regression` 3/3 PASS)
- Live release CLI (`veil scan --fail-on-findings 1`): raw secret fixture -> exit `1`, BiDi/zero-width obfuscated secret fixture -> exit `1`, benign Rust/Japanese fixture -> exit `0` (`FP = 0`).

## Evidence

- `git diff origin/main..HEAD -- Cargo.toml Cargo.lock` is empty.
- Zero Python files introduced.
