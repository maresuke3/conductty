# conductty

macOS / Windows (WSL2) / Linux 両対応の軽量 GPU ターミナルエミュレータ。  
Ghostty 互換の操作感に加え、**左Drawer（`Master Space` / Workspace 管理）** と **右Drawer（GitHub PR/Issue 連携 + オンデマンド `wry` 内蔵ブラウザ）** を統合しています。

---

## 主な特徴

- **GPU アクセラレーション描画**: `wgpu` + `egui` + `cosmic-text` による高速なテキスト・UI レンダリングと背景透過に対応
- **Ghostty 互換の操作感**: 二分木ペイン分割、ズーム状態保持（`split_preserve_zoom`）、`performable:` キーバインド、`go_to` 番号ジャンプ、`copy_on_select` をサポート
- **左Drawer（Workspace 管理）**: `Master Space`（誤削除保護）と複数の Dev Workspace の作成・切替・リネーム・クローズをキーボード/マウスで操作可能（`always` / `collapsed` / `hidden`）
- **右Drawer（GitHub 連携 & 内蔵ブラウザ）**: `gh` CLI 経由で Review Requested PR / Assigned PR / Assigned Issue を一覧表示し、アクティブペインへの情報送信や **オンデマンド `wry` 内蔵ブラウザ**（Windows / macOS）でのプレビューに対応
- **Kitty Graphics Protocol**: ターミナル上でのインライン画像表示に対応
- **ホットリロード可能な設定**: `config.conductty`（TOML 形式、`include` 分割対応）を `Ctrl + Shift + R` で即時反映
- **マルチプレクサ構成**: `term-mux` による `conductty-server` バイナリを同梱
- **AI Agent 連携**: Claude Code / Codex / Gemini / Antigravity の状態を検出し、タブドット・タイトルバーバッジ・Ask/完了時の OS 通知に対応（macOS `.app` 版では通知クリックで対象ペインへ直接ジャンプ）
- **コマンドパレット & コマンド完了通知**: `Cmd + Shift + P` / `Ctrl + Shift + P` でワークスペース・タブ・ペイン・テーマ・分割をあいまい検索＆実行、長時間コマンド（`OSC 133;C/D`）終了時のトースト／OS 通知に対応
- **macOS カスタムタイトルバー統合**: `fullsize_content_view` によるタブバー統合と右端ステータスバッジ（`titlebar_tabs` / `titlebar_status_badges`）
- **自己アップデート**: `conductty update` で GitHub Releases から更新（macOS はローカル自己署名証明書で自動再署名し、プライバシー権限を引き継ぎ）

---

## 動作要件

- **共通**:
  - GPU（またはソフトウェア OpenGL / Vulkan 環境）
  - 右Drawer（GitHub 連携）を使う場合: [GitHub CLI (`gh`)](https://cli.github.com/) がインストールされ、`gh auth login` 済みであること
- **Windows**:
  - WebView2 ランタイム（内蔵ブラウザ用、Windows 10 / 11 は標準搭載）
  - デフォルトシェル設定で WSL2 を使用する場合は `wsl.exe` が利用可能であること（任意）
- **ソースからビルドする場合**:
  - Rust（`stable` / Edition 2024、`mise.toml` あり）
  - Linux の場合は `pkg-config`, `libx11-dev`, `libxkbcommon-dev`, `libwayland-dev`, `libfontconfig1-dev` などの開発用ライブラリ

---

## インストール / ビルドと起動

### リリースバイナリから導入

[GitHub Releases](https://github.com/maresuke3/conductty/releases) からお使いの OS / アーキテクチャ向けのインストーラーまたはアーカイブをダウンロードしてください。

- **Windows**: `conductty-*-x86_64-pc-windows-msvc-setup.exe`（推奨・`%LOCALAPPDATA%\Programs\Conductty` へ配置、スタートメニュー登録・`PATH` 追加・アンインストーラー付き）またはポータブル版 `.zip`
- **macOS**: `Conductty-*-<arch>.pkg`（推奨・`/Applications/Conductty.app` へ配置し `/usr/local/bin/conductty` も登録）または `.tar.gz`
- **Linux**: `conductty-*-x86_64-unknown-linux-gnu.deb`（Debian/Ubuntu 系向け、`sudo apt install ./conductty-*.deb` で導入）、または `.tar.gz`（展開後に `./install.sh` で `~/.local/bin` とデスクトップエントリへ導入、`./uninstall.sh` で削除）

> **macOS での初回起動について**: 本アプリは Apple の公証（Notarization）を行わずアドホック署名のみで配布しているため、`.pkg` インストーラーが Gatekeeper に止められる場合は「右クリック → 開く」または `sudo installer -pkg Conductty-*.pkg -target /` で導入してください。もし未解除の状態でアプリ起動時に警告が出た場合は、以下で検疫属性を解除できます。
>
> ```bash
> xattr -cr /Applications/Conductty.app
> ```
>
> また、`conductty update` で更新する際はローカル自己署名証明書（`Conductty Local Signing`）で自動再署名されるため、Downloads / Desktop などの macOS プライバシー権限が維持されます（旧版からの初回移行時のみ `conductty update --re-sign` を 1 回実行してください）。

### ソースからビルド・起動

```bash
# 起動（WSL 上なら自動で X11/ソフトGL、macOS/Linux ならネイティブ起動）
make run

# WSL 環境フラグを明示して起動
make run-wsl

# WSL 上から Windows ネイティブ (.exe / Vulkan + WebView2) をクロスビルドして起動
make run-win

# リリースビルド（target/release/ に conductty と conductty-server を生成）
make build
```

### 開発用コマンド

```bash
# ユニットテスト実行
make test

# 実アプリ起動 E2E テスト（multiplexer_mode OFF / ON 両方を検証）
make e2e

# 型・ビルドチェック
make check

# Clippy による静的解析
make clippy
```

---

## 設定 (`config.conductty`)

設定ファイルは以下のディレクトリ優先順位で読み込まれます（見つからない場合は組み込みデフォルトを使用）。  
各ディレクトリでは **OS 専用ファイル**（`macos.conductty` / `windows.conductty` / `linux.conductty` / WSL は `wsl.conductty` → `linux.conductty`）が `config.conductty` より優先され、OS 専用ファイルが見つかった場合は `config.conductty` は読み込みません。

1. `~/.config/conductty/`（`<os>.conductty` → `config.conductty`）
2. `~/.config/`（`<os>.conductty` → `config.conductty`）
3. `~/.conductty/`（`<os>.conductty` → `config.conductty`）
4. `~/`（`.<os>.conductty` → `.config.conductty`）
5. 組み込みデフォルト設定

リポジトリルートの [`config.conductty.template`](config.conductty.template) を `config.conductty` としてコピーして編集できます。`include = "base.toml"` による設定ファイルの分割・継承や、1 つの `config.conductty` 内で `[os.macos.*]` / `[os.windows.*]` / `[os.linux.*]` / `[os.wsl.*]` を使った OS 別上書き（WSL では `[os.linux.*]` の後に `[os.wsl.*]` を重ねて適用）にも対応しています。

### 主な設定項目

```toml
[features]
multiplexer_mode = false
left_drawer_mode = "collapsed" # "always" | "collapsed" | "hidden"
right_drawer = true
right_drawer_default_open = false
embedded_browser = true
kitty_graphics = true
copy_on_select = true
desktop_notifications = true        # アプリからの通知 (OSC 9 / 777) を出す
agent_desktop_notifications = false # AI Agent の Ask / 完了時に OS 通知を出す
bell = true                         # ベルで Dock のアイコンとタブの 🔔 で知らせる
command_notify_after_secs = 5 # この秒数以上かかったコマンドの終了と終了コードを知らせる（OSC 133 が必要、0 で無効）
titlebar_tabs = true          # macOS タイトルバーにタブを統合する
titlebar_status_badges = true # macOS タイトルバー右端にステータスバッジを表示する
tab_agent_badges = true       # タブに AI Agent の状態ドットを表示する

[appearance]
font_families = ["Cica", "FiraCode Nerd Font", "Fira Code"]
font_size = 18.0
font_thicken = true
adjust_cell_height = 2.0
# プリセット: "TokyoNight Moon" / "TokyoNight" / "Solarized Dark"
# プリセットに無い名前は Ghostty 形式のテーマファイル ~/.config/conductty/themes/<名前> を読む
theme = "TokyoNight Moon"
background_opacity = 0.85
window_padding_x = 10.0
window_padding_y = 10.0
window_padding_balance = true
# bold_is_bright = false  # 太字の 0〜7 番の色を明るい 8〜15 番で描く
# cursor_style = "block"   # "block" / "bar" / "underline" / "block_hollow"
# cursor_style_blink = false  # 未指定なら点滅する

# テーマ色を個別に上書きしたい場合
# [theme]
# background = "#222436"
# foreground = "#c8d3f5"
# accent = "#7aa2f7"
# drawer_background = "#1e2030"
# card_background = "#292e42"
# cursor = "#c8d3f5"
# cursor_text = "#222436"
# selection_background = "#2d3f76"
# selection_foreground = "#c8d3f5"
# palette = ["1=#ff757f", "4=#82aaff"]

# Windows でデフォルトシェルに WSL2 を使いたい場合のみコメントアウトを外す
# [os.windows.shell]
# windows_default_prog = ["wsl.exe", "--cd", "~"]

# zsh のシェル連携（プロンプトの区切り・カレントディレクトリ・タイトル）。既定でオン
# Cmd+↑ / Cmd+↓ で前・次のプロンプトへスクロールできる
# [shell]
# shell_integration = false

[window]
save_state = "always"
split_preserve_zoom = "navigation"
macos_option_as_alt = "left"
```

---

## キーバインド一覧

### 基本・タブ・ペイン操作（通常モード）

| キー | 動作 | 備考 |
| :--- | :--- | :--- |
| `Alt + d` | 右にペイン分割 | 新しいシェルを起動 |
| `Alt + Shift + d` | 下にペイン分割 | 新しいシェルを起動 |
| `Ctrl + h / j / k / l` | 隣接ペインへ移動（`performable:`） | 移動先にペインが無い場合はシェルへ透過 |
| `Ctrl + Shift + H` | **ペイン操作モード (`PANE MODE`)** に入る | 下記の専用キーで連続操作 |
| `Ctrl + Shift + Z` | 現在のペインをズーム / 解除 | `split_preserve_zoom` 対応 |
| `Ctrl + Shift + Space` | **`go_to`** オーバーレイ表示 | 番号キー（`1`〜`9`）でペインへ即ジャンプ / `Esc` で解除 |
| `Cmd + Shift + P`（macOS） / `Ctrl + Shift + P` | **コマンドパレット** | ワークスペース・タブ・ペイン・テーマ・分割などをあいまい検索して実行（`↑/↓` 選択 / `Enter` 実行 / `Esc` 閉じる） |
| `Ctrl + t` | 新しいタブを作成 | 現在の Workspace に追加 |
| `Ctrl + Shift + E` | **左Drawer操作モード** に入る | 折りたたまれている場合は展開 |
| `Ctrl + Shift + G` | **右Drawer（GitHub）** を開いて操作モードに入る | — |
| `Ctrl + Shift + R` | **`config.conductty` を即時リロード** | テーマ・透過・フォント・キーマップを反映 |

### ペイン操作モード（`Ctrl + Shift + H`）

| キー | 動作 |
| :--- | :--- |
| `h / j / k / l` | 左 / 下 / 上 / 右のペインへ移動 |
| `z` | ズーム切替 |
| `Enter` / `Esc` | ペイン操作モードを終了（通常入力に戻る） |

### 左Drawer 操作モード（`Ctrl + Shift + E`）

| キー | 動作 |
| :--- | :--- |
| `j / k`（または `↓ / ↑`） | Workspace の上下選択 |
| `Enter` / `Space` | 選択した Workspace に切り替え |
| `n` | 新しい Dev Workspace を作成 |
| `r` | 選択中の Workspace 名をリネーム（`Edit` ボタンでも可） |
| `d` | 選択中の Dev Workspace を閉じる（`x` ボタンでも可 / `Master Space` は保護） |
| `c` | 左Drawerを折りたたみ / 展開（`<<` / `>` ボタンでも可） |
| `q` / `Esc` / `Ctrl + Shift + E` | 操作モードを終了（Drawer 自体は開いたまま維持） |

### 右Drawer 操作モード（`Ctrl + Shift + G`）

| キー | 動作 |
| :--- | :--- |
| `j / k`（または `↓ / ↑`） | PR / Issue カードの上下選択（自動スクロール追従） |
| `b` | 選択中のアイテムを **内蔵ブラウザ（`wry`）** でプレビュー |
| `o` / `Enter` | 選択中のアイテムを外部ブラウザで開く |
| `s` | 選択中のアイテム情報（`[repo #num] title (url)`）をアクティブペインへ送信 |
| `r` | GitHub 情報を再取得（Refresh） |
| `q` / `Esc` / `Ctrl + Shift + G` | 右Drawer（および内蔵ブラウザ）を閉じて通常入力に戻る |

### コピー＆ペースト・スクロール

| 操作 | 動作 |
| :--- | :--- |
| マウス左ドラッグ | テキスト選択 ＋ 離した瞬間に自動コピー（`copy_on_select`） |
| `Ctrl + Shift + C` / `Cmd + C` | 選択中のテキストをコピー |
| `Ctrl + V` / `Ctrl + Shift + V` / `Cmd + V` | クリップボードの内容をペースト |
| マウスホイール（ペイン上） | スクロールバック履歴を上下スクロール（最大 2000 行） |

---

## アーキテクチャ

一方向依存（Strict DAG）と Functional Core, Imperative Shell 原則に基づいて設計されています。詳細は [`ARCHITECTURE.md`](ARCHITECTURE.md) を参照してください。

- `crates/term-core`: 純粋コア（VTパーサ・グリッド・二分木レイアウト・キー入力判定・設定・PTY抽象化）
- `crates/term-render`: GPU レンダリング・フォント描画（`wgpu` / `cosmic-text`）
- `crates/term-drawer`: GitHub PR/Issue 取得（`gh` CLI 連携）
- `crates/term-mux`: マルチプレクサおよび `conductty-server`
- `crates/term-app`: アプリケーション本体（`winit` / `egui` / `wry` イベントループ統合）

---

## リリース手順

通常の `main` ブランチへの push ではリリースビルドは走りません。リリースタグの push または GitHub Actions の `workflow_dispatch` によって、GitHub Actions（[`.github/workflows/release.yml`](.github/workflows/release.yml)）上でビルドと GitHub Release 作成を実行します。

### 1. 3 OS 一斉リリース（Windows / macOS / Linux）

```bash
git tag v0.1.0
git push origin v0.1.0
```

### 2. OS 個別リリース（Windows のみ / macOS のみ / Linux のみ）

#### 方法A: OS サフィックス付きタグで個別リリース

```bash
# Windows のみビルド・リリース
git tag v0.1.0-windows && git push origin v0.1.0-windows

# macOS (.pkg / .tar.gz) のみビルド・リリース
git tag v0.1.0-macos && git push origin v0.1.0-macos

# Linux のみビルド・リリース
git tag v0.1.0-linux && git push origin v0.1.0-linux
```

#### 方法B: 同一タグ（例: `v0.1.0`）に対して特定 OS だけビルド・追加反映

GitHub の Actions 画面（`Release` ワークフローの **Run workflow**）または `gh` CLI から `platform`（`all` / `windows` / `macos` / `linux`）を指定して実行できます。

```bash
gh workflow run release.yml -f tag=v0.1.0 -f platform=windows
gh workflow run release.yml -f tag=v0.1.0 -f platform=macos
gh workflow run release.yml -f tag=v0.1.0 -f platform=linux
```

### 3. macOS 配布方針（Homebrew Tap）

macOS 向けには Apple Developer Program による有償の署名・公証を行わず、**アドホック署名 + Homebrew Tap（Cask）** による配布方針とします。

- **Tap リポジトリ構成**: `maresuke3/homebrew-tap`（`Casks/conductty.rb`）を用意し、`aarch64-apple-darwin` / `x86_64-apple-darwin` の `.pkg`（または `.tar.gz`）と `SHA256SUMS*.txt` に合わせて更新する（将来的にはリリースワークフローから自動 PR / 更新を連携）。
- **ユーザー向け導入手順**: `--no-quarantine` オプション付きでインストールすることで、手動の `xattr -cr` を不要にします。

```bash
brew tap maresuke3/tap
brew install --cask --no-quarantine conductty
```

---

## ライセンス

MIT License
