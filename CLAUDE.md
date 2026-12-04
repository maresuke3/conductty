# Claude Code Guidelines (`conductty`)

[AGENTS.md](AGENTS.md)、[ARCHITECTURE.md](ARCHITECTURE.md)、[docs/development-rules.md](docs/development-rules.md) のルールを厳守すること。

- **依存方向**: 一方向依存（Strict DAG）厳守。サブモジュールから `crate::` で `main.rs` を逆参照しない。OS 別処理は OS ごとにファイルを分ける。
- **TDD**: 新規機能は実装前にユニットテスト・E2E テストを先に作成する。
- **検証**: `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`make test`、`make e2e` を必ず通す。
- **Git / CI / リリース**: `main` から開発ブランチを切って PR（英語＋日本語サマリー記載）経由で `main` にマージし、リリース時のみタグ（`vX.Y.Z`）を作成する。ユーザーの許可なく `commit` / `push` / リリースしない。Push 後は CI 全ジョブの通過を確認する。リリースタグ作成前は必ず CPU・メモリ・電力のパフォーマンスチェックを実施し、問題解消後にリリースする。
