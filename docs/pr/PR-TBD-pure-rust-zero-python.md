# PR SOT: Pure Rust Zero-Python Tooling & CI Migration (`tools/veil-xtask`)

## SOT
Replace all Python CI, release, architecture, archive, installer, onboarding, and PR SOT verification scripts in `veil-rs` with a standalone Pure Rust crate (`tools/veil-xtask`), removing `actions/setup-python` from all GitHub Actions workflows while keeping root `Cargo.toml` and root `Cargo.lock` unchanged.

## What
- Added standalone crate `tools/veil-xtask/` (`#![forbid(unsafe_code)]`, `rust-version = "1.92.0"`, locked `tools/veil-xtask/Cargo.lock`, OSV 0) implementing:
  - `workspace-version`
  - `check-architecture` (plus zero-Python hygiene guard across `scripts/` and `.github/`)
  - `check-docs-taxonomy`
  - `check-third-party`
  - `check-pr-sot`
  - `check-cli-release`
  - `verify-cli-archive` (ELF/PE/link-map/source-fingerprint)
  - `check-staged-workflow`
  - `check-cli-install`
  - `check-cli-onboarding`
- Updated `.github/workflows/ai_guardrails.yml`, `oss-profile.yml`, `pr_sot_guard.yml`, `release_provenance.yml`, `.githooks/pre-commit`, and `scripts/install_git_hooks.sh` to invoke `tools/veil-xtask` with zero `actions/setup-python`.
- Removed retired `scripts/*.py` and `dev/legacy/fixtures/html_report/fake_secrets.py`.

## Verification
- `cargo fmt --manifest-path tools/veil-xtask/Cargo.toml --all -- --check`
- `cargo clippy --locked --manifest-path tools/veil-xtask/Cargo.toml --all-targets -- -D warnings`
- `cargo test --locked --manifest-path tools/veil-xtask/Cargo.toml` (9/9 unit tests passing)
- `osv-scanner scan --lockfile=tools/veil-xtask/Cargo.lock` (0 vulnerabilities)
- End-to-end Rust 1.92.0 verification against `target/release/veil`: `check-architecture`, `check-docs-taxonomy`, `check-third-party`, `check-cli-release` (bundle + ZIP), `verify-cli-archive` (472 entries), `check-staged-workflow`, `check-cli-install`, `check-cli-onboarding` (JA/EN).

## Evidence
- Root `Cargo.toml` and root `Cargo.lock` SHA-256 unchanged (`check-third-party` passes).
- `git ls-files '*.py'` returns 0 files on the branch.
