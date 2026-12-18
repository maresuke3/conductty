# 開発ルール

本リポジトリで開発・改修を行う際（人間・AI エージェント共通）の必須ルールです。

---

## 1. 設計・依存原則（[ARCHITECTURE.md](../ARCHITECTURE.md) 準拠）

- **厳格な一方向依存（Strict DAG）**:
  - クレート間: `term-app` → `term-render` / `term-drawer` / `term-mux` → `term-core` の一方向のみ。
  - モジュール間: サブモジュール（例: `notify/`, `markdown_html.rs` 等）から `crate::` で親（`main.rs`）を逆参照・循環依存しない。通知クリック等のコールバックは親からクロージャ／トレイトで注入する。
- **Functional Core, Imperative Shell**:
  - ロジック・判定・変換は可能な限り純粋関数として切り出し（例: `term-core`）、副作用（OS API / ファイル I/O / プロセス起動 / GPU 描画）は外殻（`term-app` 等）に押し出す。
- **OS 固有実装の分割**:
  - OS ごとに実装が分かれる機能は、単一 OS 名のファイルを中途半端に切らず、`notify/{mod,macos,linux,windows}.rs` のように機能ディレクトリ配下に OS 別ファイルで分割し、`#[cfg(target_os = "...")]` で出し分ける（他 OS ビルドで dead code を残さない）。

---

## 2. TDD（テスト駆動開発）

- **新規機能を作る際は、必ず実装を始める前にユニットテストと E2E テストを作成してから実装に入る**。
- `make e2e`（`crates/term-app/tests/e2e_app.rs`）は `multiplexer_mode` OFF / ON 両方を対象とし、通常操作・マルチプレクサ固有機能を含め必要十分なカバレッジを維持する。

---

## 3. 検証・動作確認フロー

コードの修正・機能追加を行ったら、完了報告前に必ず以下を順番に実行する：

1. **フォーマット**: `cargo fmt --all -- --check`
2. **静的解析（全ターゲット・警告ゼロ）**: `cargo clippy --workspace --all-targets -- -D warnings`
3. **ユニットテスト**: `make test`
4. **E2E テスト**: `make e2e`（WSL 環境では自動的に `make e2e-win` で Windows 版 `e2e_app.exe` が実行される）
5. **実機確認**:
   - アプリ挙動・UI に変更がある場合は、テスト通過後に `make run`（WSL 環境では Windows 版 `make run-win` が起動する）で起動してユーザーに実機確認を依頼する。
   - テストやドキュメントのみの変更など実機確認が不要な場合は、`make` で不要なプロセスを立ち上げっぱなしにしない。

---

## 4. Git・CI・リリース運用

- **ブランチ運用（GitHub Flow）**:
  - `main` から開発用ブランチ（`feat/xxx` / `fix/xxx` / `refactor/xxx` 等）を切って開発・テストを行い、PR を作成して `main` へマージする（`develop` / 常設 `release` ブランチは作らない）。
  - PR 作成時は [`.github/PULL_REQUEST_TEMPLATE.md`](../.github/PULL_REQUEST_TEMPLATE.md) に従い、`Summary (English)` と `変更概要 (日本語)` の両方を記載する（タグ作成時の日英リリースノート生成に使用される）。
- **ユーザーの明示的な許可なく `commit` / `push` / リリース（タグ打ち）を行わない**。
- **コミット粒度**: 論理的な単位で適切に分割し、必要なら `rebase` / `squash` で履歴を整理する。
- **Push 後の CI 確認**: `origin/main` へ Push した後は GitHub Actions（`.github/workflows/ci.yml`: `Format` / `ubuntu-latest` / `macos-latest` / `windows-latest`）の通過まで確認する。
- **リリースタグ作成前のパフォーマンスチェック**:
  - リリースタグを打つ前に、必ず実機で **CPU・メモリ・電力消費** に過剰な負荷（ビジーループ、不要な高頻度再描画、メモリリーク等）がなく軽量に動作しているかを計測・確認する。
  - 異常が見つかった場合は必ず原因を特定して修正し、全テスト（`fmt` / `clippy` / `make test` / `make e2e`）とパフォーマンスチェックを再実施して問題がないことを確認してからリリースタグを作成する。
