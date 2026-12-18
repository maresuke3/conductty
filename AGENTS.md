# Agent Guidelines (`conductty`)

作業前に必ず [ARCHITECTURE.md](ARCHITECTURE.md) と [docs/development-rules.md](docs/development-rules.md) を確認し、以下を厳守すること：

1. **厳格な一方向依存 & 純粋関数分離**:
   - クレート間（`term-app` → `term-render` / `term-drawer` / `term-mux` → `term-core`）およびモジュール間の一方向依存を破らない。サブモジュールから `crate::` で `main.rs` を逆参照しない。
   - OS 固有処理は `notify/{mod,macos,linux,windows}.rs` のように OS ごとにファイルを分け、非対象 OS に dead code を残さない。
2. **TDD**: 新規機能は実装前にユニットテストと E2E テスト（[e2e_app.rs](crates/term-app/tests/e2e_app.rs)）を先に書く。
3. **検証必須**: 変更後は必ず `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`make test`、`make e2e` をすべて通す。WSL 環境でローカル起動（`make run`）や E2E テスト（`make e2e`）を実行する際は Linux 版ではなく Windows 版（`run-win` / `e2e-win`）を動かす。アプリ挙動変更時は `make run` で起動してユーザーに動作確認を依頼する。
4. **Git / CI / リリース**: `main` から開発ブランチを切って PR（英語＋日本語サマリー記載）経由で `main` にマージし、リリース時のみタグ（`vX.Y.Z`）を作成する。ユーザーの明示的な許可なく `commit` / `push` / リリースを実行しない。Push 後は GitHub Actions CI（Format・Linux・macOS・Windows）の通過まで確認する。リリースタグ作成前には必ず CPU・メモリ・電力のパフォーマンスチェックを行い、異常があれば原因特定・修正・再テスト・再計測を完了してからリリースする。
