# 設定 (`config.conductty`)

## 配置と読み込み優先順位

設定ファイルは以下のディレクトリ優先順位で読み込まれます（見つからない場合は組み込みデフォルトを使用）。  
各ディレクトリでは **OS 専用ファイル**（`macos.conductty` / `windows.conductty` / `linux.conductty` / WSL は `wsl.conductty` → `linux.conductty`）が `config.conductty` より優先され、OS 専用ファイルが見つかった場合は `config.conductty` は読み込みません。

1. `~/.config/conductty/`（`<os>.conductty` → `config.conductty`）
2. `~/.config/`（`<os>.conductty` → `config.conductty`）
3. `~/.conductty/`（`<os>.conductty` → `config.conductty`）
4. `~/`（`.<os>.conductty` → `.config.conductty`）
5. 組み込みデフォルト設定

リポジトリルートの [`config.conductty.template`](../config.conductty.template) を `config.conductty` としてコピーして編集できます。  
`include = "base.toml"` による設定ファイルの分割・継承や、1 つの `config.conductty` 内で `[os.macos.*]` / `[os.windows.*]` / `[os.linux.*]` / `[os.wsl.*]` を使った OS 別上書き（WSL では `[os.linux.*]` の後に `[os.wsl.*]` を重ねて適用）にも対応しています。

---

## 主な設定項目

```toml
[features]
multiplexer_mode = false
left_drawer_mode = "collapsed"      # "always" | "collapsed" | "hidden"
right_drawer = true
right_drawer_default_open = false
embedded_browser = true
kitty_graphics = true
copy_on_select = true
desktop_notifications = true        # アプリからの通知 (OSC 9 / 777) を出す
agent_desktop_notifications = false # AI Agent の Ask / 完了時に OS 通知を出す
bell = true                         # ベルで Dock のアイコンとタブの 🔔 で知らせる
bell_sound = false                  # ベル / AI Agent の Ask・完了時に通知音を鳴らす
command_notify_after_secs = 5       # この秒数以上かかったコマンドの終了と終了コードを知らせる（OSC 133 が必要、0 で無効）
titlebar_tabs = true                # macOS タイトルバーにタブを統合する
titlebar_status_badges = true       # macOS タイトルバー右端にステータスバッジを表示する
tab_agent_badges = true             # タブに AI Agent の状態ドットを表示する
url_open_target = "floating"        # URL の開き先: "floating" (既定) | "drawer" | "external"
floating_browser_position = "center" # Floating Browser の表示位置: "center" | "top" | "bottom" | "left" | "right"
osc52_write = "focused"             # OSC 52 のクリップボード書き込み: "focused" (既定、フォーカス中のペインのみ) | "allow" | "deny"

[appearance]
font_families = ["Cica", "FiraCode Nerd Font", "Fira Code"]
font_size = 18.0
font_thicken = true
adjust_cell_height = 2.0
# プリセット: "TokyoNight Moon" / "TokyoNight" / "Solarized Dark" / "Mesugaki" など
# プリセットに無い名前は Ghostty 形式のテーマファイル ~/.config/conductty/themes/<名前> を読む
theme = "TokyoNight Moon"
background_opacity = 0.85
window_padding_x = 10.0
window_padding_y = 10.0
window_padding_balance = true
# bold_is_bright = false            # 太字の 0〜7 番の色を明るい 8〜15 番で描く
# cursor_style = "block"            # "block" / "bar" / "underline" / "block_hollow"
# cursor_style_blink = false        # 未指定なら点滅する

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

[keybinds]
floating_browser = "double+alt"     # Floating Browser トグル（Option / Alt 2回押し。"" で無効化）
```
