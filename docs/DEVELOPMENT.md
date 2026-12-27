# Developer Guide

これは `veil-rs` の開発者およびコントリビューター向けのガイドです。
利用者向けのマニュアルは [README.md](../README.md) を参照してください。

## コミット前のSOT検査

クローン後、コミットする前にRustツールチェーンを用意してフックを有効化します。Node.js、Python、Huskyは不要です。

```bash
bash scripts/install_git_hooks.sh
```

既存のMarkdown検査を保持し、SOT Guardと共通の `tools/veil-xtask` (`check-pr-sot`) を追加します。
READMEを含む `docs/`・`.github/` 以外の変更では、PR差分に `docs/pr/PR-TBD-*.md` または `PR-<number>-*.md` の追加・更新が必要です。[SOTテンプレート](https://github.com/mt4110/veil-rs/blob/main/docs/pr/sot_template.md)を使い、文書も `git add` してください。既存・未ステージ・削除済みのSOTだけでは通りません。
検査対象はベースとのmerge-baseからコミット予定のindexまでなので、先行コミットの変更も含みます。作業ファイルを変更する処理はありません。

```bash
# 通常はorigin/main。develop向けならベースを明示する
# git config sot.baseRef origin/develop
cargo run --locked --manifest-path tools/veil-xtask/Cargo.toml -- check-pr-sot --staged
# CIと同じ、コミット済みのPR差分を確認する
cargo run --locked --manifest-path tools/veil-xtask/Cargo.toml -- check-pr-sot --base origin/main --head HEAD
```

ベース参照がない場合は失敗します。必要なベースをfetchして再実行してください。
インストールはリポジトリローカルの `core.hooksPath` に絶対パスを設定し、このリポジトリの既存worktreeにも適用します。同じ導入先への再実行は可能です。独自のglobal/local/worktree `core.hooksPath` や、既定 `.git/hooks` の実行可能フックがある場合は、既存検査を止めないよう設定を変更せず拒否します。既存のフック管理に `cargo run --quiet --locked --manifest-path <このチェックアウトの絶対パス>/tools/veil-xtask/Cargo.toml -- check-pr-sot --staged` を組み込んでください。元のフックファイルは削除・上書きしません。インストール元worktreeはフックの参照先になるため、移動・整理の前に保持するチェックアウトから再インストールしてください。
新規クローンでは再度有効化が必要です。Gitのローカルフックは迂回可能なので、CIのSOT Guardも維持します。Rustテスト等の全CI成功をこのフックだけで保証するものではありません。

## Minimum Supported Rust Version (MSRV)
We support the latest stable Rust and **MSRV 1.92.0**.
- **Patch Policy**: Patch releases never bump MSRV.
- **Minor Policy**: Minor releases may bump MSRV (documented in release notes).

## Build from Source (ソースコードからビルド)

開発に参加する場合や、最新の `main` ブランチを試したい場合の手順です。

```bash
git clone https://github.com/mt4110/veil-rs.git
cd veil-rs
```

### Nix (開発・検証用)

`nix develop` は固定された開発・検証環境です。通常CLIではGitのHTTPS/SSHとOpenSSL依存を外しました。
macOSの配布候補は標準SDKの環境でビルドし、NixやHomebrewへの動的リンクが残っていないことを検査します。[CI・リリース条件](ci/oss-cli-release.md) を参照してください。

```bash
# 1. 開発環境に入る
nix develop

# 2. ローカルでビルド
cargo build --locked --release

# またはシステムにインストール (veilコマンドを更新)
cargo install --locked --path ./crates/veil-cli
```

> [!TIP]
> **Check MSRV (1.92.0)**
> ```bash
> nix develop .#msrv
> ```

### Nixを使わない場合
Rust (1.92.0以上) がインストールされている必要があります。

```bash
cargo build --locked --release
```

バイナリは `./target/release/veil` に生成されます。

## Testing

veil-rs includes tests for secret detection rules (Slack, AWS, GitHub PATs, etc.).

To avoid GitHub Push Protection blocking pushes, new tests should generate fake tokens at runtime rather than embedding complete secret-looking literals.
Some legacy fixtures still contain fake literals; their exclusion depends on the effective scan configuration.

See [docs/TESTING_SECRETS.md](TESTING_SECRETS.md) for the full “Safety Contract”
and guidelines on adding new secret tests.

## Local OSS profile

Default `cargo build` / `cargo test` targets config, core, and CLI.
The existing Evidence Pack v1 verifier is part of default and minimal CLI checks; no governance feature is required.
Legacy service/UI/Guardian members require explicit package selection or `--workspace`.
Run `cargo run --locked --manifest-path tools/veil-xtask/Cargo.toml -- check-architecture` before changing crate dependencies.

Release candidates are checked with `cargo run --locked --manifest-path tools/veil-xtask/Cargo.toml -- check-cli-release --binary <binary>`.

## OSS CLIへの貢献

検知・ルール・マスキングは `veil-core`、引数・表示・終了条件は `veil-cli`、設定型と検証は `veil-config` に置きます。
通常の依存グラフへネットワーククライアント・ライセンス認証・サービスを追加せず、旧機能は明示したpackage/featureで分離します。[アーキテクチャ](architecture/local-oss.md)を参照してください。

変更時は発生条件、期待する結果、失敗時の振る舞い、確認方法を記載します。本物の鍵を使わず、架空の値を実行時に生成してください。
主要な新機能を追加する場合は、同じ PR でその機能の振る舞いを確認するテストを既存の自動テストスイートに追加します。
検知・マスキング・baseline・終了コードを変える場合は、異常系や境界を含む回帰確認を追加します。
依存追加は必要性・ライセンス・セキュリティへの影響を確認します。生成したレポートとbaselineのメタデータも公開前に確認してください。

リポジトリのリリース検証は Pure Rust (`tools/veil-xtask`) で実行します（Python不要）。ソースのルートで実行します。

```bash
cargo fmt --all -- --check
cargo clippy --locked -p veil-cli -p veil-core -p veil-config --all-targets -- -D warnings
cargo test --locked
cargo test --locked --manifest-path tools/veil-xtask/Cargo.toml
cargo run --locked --manifest-path tools/veil-xtask/Cargo.toml -- check-docs-taxonomy
cargo run --locked --manifest-path tools/veil-xtask/Cargo.toml -- check-architecture
```

feature境界に関係する変更では最小構成とJP機能・独立LSPも確認します。手順と対象OSは [リリース条件](ci/oss-cli-release.md)にまとめています。
チュートリアルを変更したら実CLIで手順と非ゼロ終了を確認し、失敗を成功へ変換しないでください。
リリース候補は既存作業とprivateファイルから公開する差分を分離し、PRごとのSOT・検証記録を付けます。このガイドは公開・マージの承認を代替しません。
