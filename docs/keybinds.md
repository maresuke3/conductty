# キーバインド一覧

`[keybinds]` セクションで任意のキーへ変更できます（空文字 `""` にすると無効化）。

## 基本・タブ・ペイン操作（通常モード）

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

---

## ペイン操作モード（`Ctrl + Shift + H`）

| キー | 動作 |
| :--- | :--- |
| `h / j / k / l` | 左 / 下 / 上 / 右のペインへ移動 |
| `z` | ズーム切替 |
| `Enter` / `Esc` | ペイン操作モードを終了（通常入力に戻る） |

---

## 左Drawer 操作モード（`Ctrl + Shift + E`）

| キー | 動作 |
| :--- | :--- |
| `j / k`（または `↓ / ↑`） | Workspace の上下選択 |
| `Enter` / `Space` | 選択した Workspace に切り替え |
| `n` | 新しい Dev Workspace を作成 |
| `r` | 選択中の Workspace 名をリネーム（`Edit` ボタンでも可） |
| `d` | 選択中の Dev Workspace を閉じる（`x` ボタンでも可 / `Master Space` は保護） |
| `c` | 左Drawerを折りたたみ / 展開（`<<` / `>` ボタンでも可） |
| `q` / `Esc` / `Ctrl + Shift + E` | 操作モードを終了（Drawer 自体は開いたまま維持） |

---

## 右Drawer 操作モード（`Ctrl + Shift + G`）

| キー | 動作 |
| :--- | :--- |
| `j / k`（または `↓ / ↑`） | PR / Issue カードの上下選択（自動スクロール追従） |
| `b` | 選択中のアイテムを **内蔵ブラウザ（`wry`）** でプレビュー |
| `o` / `Enter` | 選択中のアイテムを外部ブラウザで開く |
| `s` | 選択中のアイテム情報（`[repo #num] title (url)`）をアクティブペインへ送信 |
| `r` | GitHub 情報を再取得（Refresh） |
| `q` / `Esc` / `Ctrl + Shift + G` | 右Drawer（および内蔵ブラウザ）を閉じて通常入力に戻る |

---

## コピー＆ペースト・スクロール

| 操作 | 動作 |
| :--- | :--- |
| マウス左ドラッグ | テキスト選択 ＋ 離した瞬間に自動コピー（`copy_on_select`） |
| `Ctrl + Shift + C` / `Cmd + C` | 選択中のテキストをコピー |
| `Ctrl + V` / `Ctrl + Shift + V` / `Cmd + V` | クリップボードの内容をペースト |
| マウスホイール（ペイン上） | スクロールバック履歴を上下スクロール（最大 2000 行） |

---

## URL クリック操作（OSC 8 ＋ プレーンテキスト URL）

| 操作 | 動作 | 備考 |
| :--- | :--- | :--- |
| `Cmd`（macOS） / `Ctrl`（Win/Linux）＋ホバー | URL 上でカーソルを指アイコンにし下線を表示 | `Shift` 併用時も有効 |
| `Cmd + クリック`（macOS） / `Ctrl + クリック`（Win/Linux） | `features.url_open_target`（既定 `"floating"` / `"drawer"` / `"external"`）に従い URL を開く | `embedded_browser = false` または Linux 等非対応 OS では OS デフォルトブラウザへフォールバック |
| `Cmd + Shift + クリック`（macOS） / `Ctrl + Shift + クリック`（Win/Linux） | **OS のデフォルトブラウザ** で URL を開く | `url_open_target` の設定に関わらず一時的に外部ブラウザで開く |
| `Option / Alt` 2回押し（`double+alt`） / コマンドパレット `Toggle Floating Browser` | **Floating Browser** の表示/非表示をトグル | 既定は `keybinds.floating_browser = "double+alt"`。閉じてもページ状態を保持。`Esc` / `×` ボタンでも非表示に戻せる |

---

## フローティングブラウザ操作モード（表示中）

フローティングブラウザ表示中は背後のターミナル入力・コマンドから完全に分離され、以下のブラウザ専用ショートカットが有効になります。ページ（WebView）内をクリックしてフォーカスがある状態でも同じく動作します（IME 変換中のキーはページ側に渡します）。

| キー | 動作 |
| :--- | :--- |
| `Cmd + /` / `Alt + /` / `Cmd + L` / `Ctrl + L` | URL バーへフォーカス（全選択して即入力可能） |
| `Cmd + T` / `Ctrl + T` | 新しいタブを開く（URL バーへ自動フォーカス） |
| `Cmd + W` / `Ctrl + W` | 現在のタブを閉じる（最後のタブを閉じるとブラウザも閉じる） |
| `Ctrl + Tab` / `Ctrl + Shift + Tab` | 次 / 前のタブへ切り替え |
| `Cmd + R` / `Ctrl + R` | 現在のページをリロード |
| `Cmd + [` / `Alt + ←` | 戻る |
| `Cmd + ]` / `Alt + →` | 進む |
| `Esc` | URL バー編集中はフォーカス解除、非編集中はブラウザを閉じる（非表示・状態保持） |
| `Option / Alt` 2回押し（`double+alt`） | ブラウザを閉じる（非表示・状態保持） |
