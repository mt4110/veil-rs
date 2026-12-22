---
release: 0.22.2
epic: security
pr: TBD
status: Review
created_at: 2026-12-22
branch: refactor/replace-chrono-with-time
commit: TBD
title: Replace chrono with time across veil-core, veil-cli, and veil-pro
---

# SOT: Replace chrono with time across veil-core, veil-cli, and veil-pro

## SOT
- Title: Replace chrono with time across veil-core, veil-cli, and veil-pro
- Status: Review
- PR: TBD

## What
- Replace unmaintained `chrono` (`RUSTSEC-2026-0543`) with `time` (`0.3.55`, already present in `Cargo.lock`) across `veil-core`, `veil-cli`, and `veil-pro`.
- Preserve RFC 3339 serialization in `BaselineSnapshot`, `ExceptionEntry`, and `PackMetadata` via `time::serde::rfc3339` / `time::serde::rfc3339::option` and `veil_core::format_rfc3339`.
- Replace `Local` / `TimeZone::timestamp_opt` in `veil-cli` `scan --since` with UTC `OffsetDateTime::parse(..., &Rfc3339)` and `OffsetDateTime::from_unix_timestamp(commit.time().seconds())`.
- Refresh `third_party/manifest.json`, `THIRD_PARTY_NOTICES.md`, and `third_party/licenses/` to remove the 12 crates dropped from the `veil-cli` normal/build dependency tree (`android_system_properties`, `autocfg`, `chrono`, `core-foundation-sys`, `iana-time-zone`, `iana-time-zone-haiku`, `num-traits`, `windows-core`, `windows-implement`, `windows-interface`, `windows-result`, `windows-strings`).

## Verification
- `cargo fmt --all -- --check`
- `python3 scripts/check_architecture.py`
- `python3 scripts/check_third_party.py`
- `python3 scripts/check_cli_release.py`
- `python3 -m unittest discover -s scripts -p 'test_*.py'` (119 tests OK)
- `python3 scripts/check_docs_taxonomy.py`
- `cargo clippy --locked --offline -p veil-cli -p veil-core -p veil-config --all-targets -- -D warnings` (default and `--no-default-features`)
- `cargo test --locked --offline` (default, `--no-default-features`, `--features jp_mynumber_checksum`)
- `cargo clippy --locked --offline -p veil-lsp --all-targets -- -D warnings` & `cargo test --locked --offline -p veil-lsp`
- `cargo test --locked --offline -p veil-pro --bins` (38 passed)

## Evidence
- `cargo tree -p veil-core -e normal,build` and `cargo tree -p veil-cli -e normal,build` contain zero `chrono` entries.

## Non-goals
- Replacing transitive `chrono` inside `veil-core` `[dev-dependencies]` (`valico 4.0.0`) or `veil-pro` (`oauth2 5.0.0`).

## Rollback
- Revert this PR as a unit.
