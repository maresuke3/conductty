# conductty

macOS / Windows (WSL2) / Linux 両対応の軽量 GPU ターミナルエミュレータ。  
Ghostty 互換の操作感に加え、**左Drawer（Workspace 管理）**・**右Drawer（GitHub PR/Issue 連携 + プラグイン + `wry` 内蔵ブラウザ）**・**AI Agent 連携** を統合しています。

![conductty demo](assets/showcase-demo.gif)

<details>
<summary>スクリーンショット（Dark / Light テーマ・AI Agent 状態表示）</summary>

| Dark (`Tokyo Night Moon` / Agent `RUN`) | Light (`Tokyo Night Day` / Agent `ASK`) |
| :---: | :---: |
| ![conductty dark](assets/showcase-main.png) | ![conductty light](assets/showcase-light.png) |

</details>

---

## 主な特徴

- **GPU アクセラレーション描画**: `wgpu` + `egui` + `cosmic-text` による高速描画・背景透過・macOS カスタムタイトルバー統合（`titlebar_tabs` / `titlebar_status_badges`）
- **Ghostty 互換の操作感**: 二分木ペイン分割、ズーム状態保持（`split_preserve_zoom`）、`performable:` キーバインド、`go_to`、コマンドパレット（`Cmd+Shift+P` / `Ctrl+Shift+P`）、`copy_on_select`
- **Workspace / Drawer / プラグイン**: `Master Space` 保護付きの Workspace 管理（左Drawer）と、GitHub・Docs・Obsidian Tasks・Calendar・Sessions・Code Review などのプラグイン＆内蔵ブラウザ（右Drawer）
- **AI Agent 連携 & コマンド完了通知**: Claude Code / Codex / Gemini / Antigravity の状態検出、タブドット、Ask/完了時の OS 通知（macOS `.app` ではクリックで対象ペインへジャンプ）、長時間コマンド完了通知（`OSC 133;C/D`）
- **Kitty Graphics Protocol & マルチプレクサ**: インライン画像表示、`conductty-server` によるセッション永続化＆ブロードキャスト
- **ホットリロード & 自己アップデート**: `config.conductty` の即時リロード（`Ctrl+Shift+R`）、`conductty update` による自動更新（macOS ローカル署名維持対応）

---

## ドキュメント

- [設定リファレンス (`docs/configuration.md`)](docs/configuration.md) — 設定ファイル探索順、`include` / `[os.*]` 上書き、`[features]`・`[appearance]`・`[theme]`
- [キーバインド一覧 (`docs/keybinds.md`)](docs/keybinds.md) — 通常・ペイン操作・左Drawer・右Drawer・コピー＆スクロール
- [リリース・配布ガイド (`docs/release-and-distribution.md`)](docs/release-and-distribution.md) — リリース手順・Homebrew Tap・macOS ローカル署名
- [開発ルール (`docs/development-rules.md`)](docs/development-rules.md) — 依存原則・TDD・検証フロー・Git/CI 運用
- [アーキテクチャ (`ARCHITECTURE.md`)](ARCHITECTURE.md) — クレート構成と設計原則

---

## 動作要件

- **共通**: GPU（またはソフトウェア OpenGL / Vulkan 環境）。GitHub 連携を使う場合は [GitHub CLI (`gh`)](https://cli.github.com/) が認証済みであること
- **Windows**: WebView2 ランタイム（Windows 10 / 11 は標準搭載）、WSL2 使用時は `wsl.exe`
- **ソースビルド**: Rust（`stable` / Edition 2024、`mise.toml` あり）、Linux は `pkg-config`, `libx11-dev`, `libxkbcommon-dev`, `libwayland-dev`, `libfontconfig1-dev` 等

---

## クイックスタート

### リリースバイナリから導入

[GitHub Releases](https://github.com/maresuke3/conductty/releases) から導入できます。

- **Windows**: `conductty-*-x86_64-pc-windows-msvc-setup.exe`（推奨）またはポータブル `.zip`
- **macOS**: `Conductty-*-<arch>.pkg`（推奨・`/Applications/Conductty.app` + `/usr/local/bin/conductty`）または `.tar.gz`
- **Linux**: `.deb`（`sudo apt install ./conductty-*.deb`）または `.tar.gz`（`./install.sh`）

> macOS で未公証バイナリの警告が出た場合は `xattr -cr /Applications/Conductty.app` を実行してください（`conductty update` 時は `Conductty Local Signing` で自動再署名されます）。

### ソースからビルド・テスト

```bash
# 起動（WSL 上なら自動で X11/ソフトGL、macOS/Linux ならネイティブ起動）
make run
make run-wsl
make run-win

# リリースビルド（conductty + conductty-server）
make build

# テスト & 静的解析
make test   # ユニットテスト
make e2e    # 実アプリ起動 E2E テスト（multiplexer_mode OFF / ON）
make check
make clippy
```

---

## アーキテクチャ概要

- `crates/term-core`: 純粋コア（VTパーサ・グリッド・二分木レイアウト・キー入力判定・設定・PTY 抽象化）
- `crates/term-render`: GPU レンダリング・フォント描画（`wgpu` / `cosmic-text`）
- `crates/term-drawer`: Drawer プラグイン実行・GitHub PR/Issue 取得
- `crates/term-mux`: マルチプレクサおよび `conductty-server`
- `crates/term-app`: アプリケーション本体（`winit` / `egui` / `wry` イベントループ統合）

---

## ライセンス

MIT License
