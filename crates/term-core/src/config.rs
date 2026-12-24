use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::cell::{Cell, Color, ColorOverrides, CursorStyle, DEFAULT_PALETTE};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    #[serde(deserialize_with = "deserialize_include_compat")]
    pub include: Option<String>,
    pub features: FeaturesConfig,
    pub appearance: AppearanceConfig,
    pub theme: ThemeColorsConfig,
    pub keybinds: KeybindsConfig,
    pub shell: ShellConfig,
    pub window: WindowConfig,
    #[serde(default = "default_plugins")]
    pub plugins: Vec<DrawerPluginConfig>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            include: None,
            features: FeaturesConfig::default(),
            appearance: AppearanceConfig::default(),
            theme: ThemeColorsConfig::default(),
            keybinds: KeybindsConfig::default(),
            shell: ShellConfig::default(),
            window: WindowConfig::default(),
            plugins: default_plugins(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum PluginSurface {
    #[default]
    Drawer,
    Floating,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct DrawerPluginConfig {
    pub id: String,
    pub name: String,
    pub category: String,
    pub command: String,
    pub args: Vec<String>,
    pub enabled: bool,
    pub show_send_to_pane: bool,
    pub surface: PluginSurface,
    pub hotkey: String,
    pub config: toml::Value,
}

impl Default for DrawerPluginConfig {
    fn default() -> Self {
        Self {
            id: "github".to_string(),
            name: "GitHub".to_string(),
            category: "tasks".to_string(),
            command: "conductty-plugin-github".to_string(),
            args: Vec::new(),
            enabled: true,
            show_send_to_pane: true,
            surface: PluginSurface::Drawer,
            hotkey: String::new(),
            config: toml::Value::Table(toml::map::Map::new()),
        }
    }
}

pub fn default_plugins() -> Vec<DrawerPluginConfig> {
    vec![
        DrawerPluginConfig::default(),
        DrawerPluginConfig {
            id: "docs".to_string(),
            name: "Docs".to_string(),
            category: "docs".to_string(),
            command: "conductty-plugin-docs".to_string(),
            args: Vec::new(),
            enabled: true,
            show_send_to_pane: true,
            surface: PluginSurface::Drawer,
            hotkey: String::new(),
            config: toml::Value::Table(toml::map::Map::new()),
        },
    ]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[derive(Default)]
pub enum LeftDrawerMode {
    #[default]
    Always,
    Collapsed,
    Hidden,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum FloatingTerminalPosition {
    Center,
    Top,
    Bottom,
    #[default]
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum UrlOpenTarget {
    #[default]
    Floating,
    Drawer,
    External,
}

/// アプリが OSC 52 でクリップボードに書き込むのを許す範囲
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Osc52Write {
    /// どのペインからでも書き込める
    Allow,
    /// フォーカスしているペインからだけ書き込める（裏のペインで動くプログラムに書き換えられない）
    #[default]
    Focused,
    /// 書き込ませない
    Deny,
}

impl Osc52Write {
    pub fn allows(self, pane_is_focused: bool) -> bool {
        match self {
            Self::Allow => true,
            Self::Focused => pane_is_focused,
            Self::Deny => false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct FeaturesConfig {
    pub multiplexer_mode: bool,
    pub left_drawer_mode: LeftDrawerMode,
    pub left_drawer_toggle_button: bool,
    pub right_drawer: bool,
    pub right_drawer_default_open: bool,
    pub right_drawer_toggle_button: bool,
    /// 右Drawerの分割数 (1..=3)
    pub right_drawer_split: usize,
    /// 右Drawerの各ペイン（上から順）に表示するプラグインID
    pub right_drawer_panes: Vec<String>,
    /// 右Drawerの各ペインの高さ比率（合計で正規化）
    pub right_drawer_ratios: Vec<f32>,
    pub embedded_browser: bool,
    pub kitty_graphics: bool,
    pub copy_on_select: bool,
    /// アプリからの通知 (OSC 9 / 777) をデスクトップの通知で出す（Ghostty の desktop-notifications）
    pub desktop_notifications: bool,
    /// ベル (BEL) が鳴ったら、Dock のアイコンで知らせ、見ていないタブに 🔔 を付ける
    pub bell: bool,
    /// ベル / AI Agent の Ask・完了時に通知音を鳴らす（既定: false）
    pub bell_sound: bool,
    /// AI Agent の Ask・完了時に OS の通知センターへデスクトップ通知を出す（既定: false）
    pub agent_desktop_notifications: bool,
    /// この秒数以上かかったコマンド (OSC 133 ; C → D) が終わったら、終了コードと時間を知らせる（0 で無効）。
    /// ウィンドウを見ていればトースト、見ていなければ desktop_notifications に従ってデスクトップの通知
    pub command_notify_after_secs: u64,
    /// macOS のカスタムタイトルバー内にタブバーを統合する（既定: true）
    pub titlebar_tabs: bool,
    /// macOS のタイトルバー右端にワークスペース名・エージェント数・ドロワートグルを表示する（既定: true）
    pub titlebar_status_badges: bool,
    /// タブ上に AI Agent の状態ドット（Ask / Done / Running）を表示する（既定: true）
    pub tab_agent_badges: bool,
    /// Floating Terminal の表示位置: "center" / "top" / "bottom" / "left" / "right"
    pub floating_terminal_position: FloatingTerminalPosition,
    /// Quick Terminal の表示位置: "center" / "top" / "bottom" / "left" / "right"
    pub quick_terminal_position: FloatingTerminalPosition,
    /// URL クリック / プレビューの開き先: "floating" / "drawer" / "external"
    pub url_open_target: UrlOpenTarget,
    /// Floating Browser の表示位置: "center" / "top" / "bottom" / "left" / "right"
    pub floating_browser_position: FloatingTerminalPosition,
    /// OSC 52 のクリップボードへの書き込み: "focused"（既定）/ "allow" / "deny"
    pub osc52_write: Osc52Write,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppearanceConfig {
    pub font_families: Vec<String>,
    pub font_size: f32,
    pub font_thicken: bool,
    pub adjust_cell_height: f32,
    pub theme: String,
    pub background_opacity: f32,
    pub window_padding_x: f32,
    pub window_padding_y: f32,
    pub window_padding_balance: bool,
    /// 太字の 0〜7 番の色を 8〜15 番の明るい色で描く（Ghostty の bold-is-bright）。未指定ならテーマに従う
    pub bold_is_bright: Option<bool>,
    /// カーソルの形: "block" / "bar" / "underline" / "block_hollow"（Ghostty の cursor-style）
    pub cursor_style: CursorStyle,
    /// カーソルを点滅させるか。未指定なら点滅し、アプリの指定に従う（Ghostty の cursor-style-blink）
    pub cursor_style_blink: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
#[derive(Default)]
pub struct ThemeColorsConfig {
    pub background: Option<String>,
    pub foreground: Option<String>,
    pub accent: Option<String>,
    pub drawer_background: Option<String>,
    pub card_background: Option<String>,
    pub cursor: Option<String>,
    /// Ghostty と同じ "N=#rrggbb"（N は 0〜255）
    pub palette: Vec<String>,
    pub cursor_text: Option<String>,
    pub selection_background: Option<String>,
    pub selection_foreground: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct KeybindsConfig {
    pub prefix: String,
    pub new_tab: String,
    pub next_tab: String,
    pub prev_tab: String,
    pub rename_tab: String,
    pub rename_pane: String,
    pub new_workspace: String,
    pub split_right: String,
    pub split_down: String,
    pub toggle_zoom: String,
    pub pane_mode: String,
    pub pane_move_mode: String,
    pub pane_resize_mode: String,
    pub goto_left: String,
    pub goto_down: String,
    pub goto_up: String,
    pub goto_right: String,
    pub toggle_left_drawer: String,
    pub toggle_right_drawer: String,
    pub drawer_next: String,
    pub drawer_prev: String,
    pub drawer_next_pane: String,
    pub drawer_prev_pane: String,
    pub drawer_toggle_zoom: String,
    pub drawer_preview: String,
    pub drawer_open: String,
    pub drawer_send_to_pane: String,
    pub drawer_refresh: String,
    pub drawer_close: String,
    pub go_to: String,
    pub go_to_next: String,
    pub go_to_prev: String,
    pub go_to_select: String,
    pub go_to_close: String,
    pub go_to_filter: String,
    /// コマンドパレット（ワークスペース・タブ・ペイン・テーマ・各操作をあいまい検索して実行）
    pub command_palette: String,
    pub copy: String,
    pub paste: String,
    pub reload_config: String,
    pub keybind_hints: String,
    /// 前・次のプロンプトへスクロールする（シェル連携が要る）
    pub jump_to_prev_prompt: String,
    pub jump_to_next_prompt: String,
    /// Floating Terminal を開く／閉じるホットキー（未設定・空文字なら無効）
    pub floating_terminal: String,
    /// 他アプリ使用中でも前面に呼び出すグローバルホットキー（未設定・空文字なら無効）
    pub quick_terminal: String,
    /// Floating Browser を開く／閉じるホットキー（未設定・空文字なら無効。コマンドパレットからは常に開ける）
    pub floating_browser: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ShellConfig {
    pub windows_default_prog: Vec<String>,
    /// zsh にシェル連携のスクリプトを読ませる（プロンプトの区切り・カレントディレクトリ・タイトル）
    pub shell_integration: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowConfig {
    pub save_state: String,
    pub split_preserve_zoom: String,
    pub macos_option_as_alt: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedTheme {
    pub bg: [u8; 3],
    pub fg: [u8; 3],
    pub accent: [u8; 3],
    pub drawer_bg: [u8; 3],
    pub card_bg: [u8; 3],
    pub cursor: [u8; 3],
    /// 256色のパレット（ANSI の 0〜15 と、256色の 16〜255）
    pub palette: [[u8; 3]; 256],
    /// カーソルの下の文字の色。None ならカーソルを半透明で重ねて文字を透かす
    pub cursor_text: Option<[u8; 3]>,
    /// 選択範囲の背景・文字の色。背景が None なら半透明の色を重ねる
    pub selection_bg: Option<[u8; 3]>,
    pub selection_fg: Option<[u8; 3]>,
    /// 太字の 0〜7 番の色を 8〜15 番の明るい色で描く
    pub bold_is_bright: bool,
}

impl ResolvedTheme {
    /// 背景色の輝度合計からライトテーマかどうかを判定する純粋関数
    pub fn is_light(&self) -> bool {
        self.bg.iter().map(|&c| c as u32).sum::<u32>() > 384
    }
}

/// プリセットが見つからないときの TokyoNight Moon
impl Default for ResolvedTheme {
    fn default() -> Self {
        Self {
            bg: [0x22, 0x24, 0x36],
            fg: [0xc8, 0xd3, 0xf5],
            accent: [0x7a, 0xa2, 0xf7],
            drawer_bg: [0x1e, 0x20, 0x30],
            card_bg: [0x2f, 0x33, 0x4d],
            cursor: [0x82, 0xaa, 0xff],
            palette: DEFAULT_PALETTE,
            cursor_text: None,
            selection_bg: None,
            selection_fg: None,
            bold_is_bright: false,
        }
    }
}

impl ResolvedTheme {
    /// OSC で変えた色を重ねたテーマ
    pub fn with_overrides(&self, overrides: &ColorOverrides) -> ResolvedTheme {
        let mut theme = *self;
        for (&i, &color) in &overrides.palette {
            theme.palette[i as usize] = color;
        }
        theme.fg = overrides.fg.unwrap_or(theme.fg);
        theme.bg = overrides.bg.unwrap_or(theme.bg);
        theme.cursor = overrides.cursor.unwrap_or(theme.cursor);
        theme
    }

    /// 色をこのテーマで RGB にする。既定色は None
    pub fn color_rgb(&self, color: Color) -> Option<[u8; 3]> {
        match color {
            Color::Default => None,
            Color::Indexed(i) => Some(self.palette[i as usize]),
            Color::Rgb(c) => Some([c.r, c.g, c.b]),
        }
    }

    /// セルを描く前景色と背景色。背景が None なら塗らない
    pub fn cell_colors(&self, cell: &Cell) -> ([u8; 3], Option<[u8; 3]>) {
        let fg = match cell.fg {
            Color::Indexed(i) if cell.bold && self.bold_is_bright && i < 8 => Color::Indexed(i + 8),
            fg => fg,
        };
        let fg = self.color_rgb(fg).unwrap_or(self.fg);
        let bg = self.color_rgb(cell.bg);
        if cell.reverse {
            (bg.unwrap_or(self.bg), Some(fg))
        } else {
            (fg, bg)
        }
    }
}

impl Default for FeaturesConfig {
    fn default() -> Self {
        Self {
            multiplexer_mode: false,
            left_drawer_mode: LeftDrawerMode::Always,
            left_drawer_toggle_button: true,
            right_drawer: true,
            right_drawer_default_open: false,
            right_drawer_toggle_button: true,
            right_drawer_split: 1,
            right_drawer_panes: Vec::new(),
            right_drawer_ratios: Vec::new(),
            embedded_browser: true,
            kitty_graphics: true,
            copy_on_select: true,
            desktop_notifications: true,
            bell: true,
            bell_sound: false,
            agent_desktop_notifications: false,
            command_notify_after_secs: 5,
            titlebar_tabs: true,
            titlebar_status_badges: true,
            tab_agent_badges: true,
            floating_terminal_position: FloatingTerminalPosition::Left,
            quick_terminal_position: FloatingTerminalPosition::Top,
            url_open_target: UrlOpenTarget::Floating,
            floating_browser_position: FloatingTerminalPosition::Center,
            osc52_write: Osc52Write::Focused,
        }
    }
}

impl Default for AppearanceConfig {
    fn default() -> Self {
        Self {
            font_families: vec![
                "Cica".to_string(),
                "FiraCode Nerd Font".to_string(),
                "Fira Code".to_string(),
            ],
            font_size: 18.0,
            font_thicken: true,
            adjust_cell_height: 2.0,
            theme: "TokyoNight Moon".to_string(),
            background_opacity: 1.0,
            window_padding_x: 10.0,
            window_padding_y: 10.0,
            window_padding_balance: true,
            bold_is_bright: None,
            cursor_style: CursorStyle::Block,
            cursor_style_blink: None,
        }
    }
}

impl Default for KeybindsConfig {
    fn default() -> Self {
        Self {
            prefix: "ctrl+b".to_string(),
            new_tab: "ctrl+t".to_string(),
            next_tab: "ctrl+tab, prefix+n".to_string(),
            prev_tab: "ctrl+shift+tab, prefix+p".to_string(),
            rename_tab: "prefix+comma".to_string(),
            rename_pane: "prefix+.".to_string(),
            new_workspace: "ctrl+shift+t".to_string(),
            split_right: "alt+d".to_string(),
            split_down: "alt+shift+d".to_string(),
            toggle_zoom: "ctrl+shift+z".to_string(),
            pane_mode: "prefix+h".to_string(),
            pane_move_mode: "ctrl+shift+h".to_string(),
            pane_resize_mode: "prefix+r".to_string(),
            goto_left: "performable:ctrl+h".to_string(),
            goto_down: "performable:ctrl+j".to_string(),
            goto_up: "performable:ctrl+k".to_string(),
            goto_right: "performable:ctrl+l".to_string(),
            toggle_left_drawer: "ctrl+shift+e".to_string(),
            toggle_right_drawer: "ctrl+shift+g".to_string(),
            drawer_next: "j, down".to_string(),
            drawer_prev: "k, up".to_string(),
            drawer_next_pane: "ctrl+j, shift+j".to_string(),
            drawer_prev_pane: "ctrl+k, shift+k".to_string(),
            drawer_toggle_zoom: "z".to_string(),
            drawer_preview: "enter, b".to_string(),
            drawer_open: "ctrl+enter, cmd+enter, o".to_string(),
            drawer_send_to_pane: "s".to_string(),
            drawer_refresh: "r".to_string(),
            drawer_close: "esc, q, c".to_string(),
            go_to: "ctrl+shift+space".to_string(),
            go_to_next: "j, down, ctrl+j, ctrl+n".to_string(),
            go_to_prev: "k, up, ctrl+k, ctrl+p".to_string(),
            go_to_select: "enter".to_string(),
            go_to_close: "esc, q".to_string(),
            go_to_filter: "/".to_string(),
            command_palette: if cfg!(target_os = "macos") {
                "cmd+shift+p"
            } else {
                "ctrl+shift+p"
            }
            .to_string(),
            copy: "ctrl+shift+c".to_string(),
            paste: "ctrl+v".to_string(),
            reload_config: "ctrl+shift+r".to_string(),
            keybind_hints: "prefix+?".to_string(),
            jump_to_prev_prompt: "cmd+up".to_string(),
            jump_to_next_prompt: "cmd+down".to_string(),
            floating_terminal: String::new(),
            quick_terminal: String::new(),
            floating_browser: "double+alt".to_string(),
        }
    }
}

impl Default for ShellConfig {
    fn default() -> Self {
        Self {
            windows_default_prog: vec!["powershell.exe".into()],
            shell_integration: true,
        }
    }
}

impl Default for WindowConfig {
    fn default() -> Self {
        Self {
            save_state: "always".to_string(),
            split_preserve_zoom: "navigation".to_string(),
            macos_option_as_alt: "left".to_string(),
        }
    }
}

/// 実行環境 OS の種別（OS 別設定ファイルおよび `[os.<name>]` 上書きの判定用）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetOs {
    MacOs,
    Windows,
    Linux,
    Wsl,
}

impl TargetOs {
    pub fn current() -> Self {
        #[cfg(target_os = "macos")]
        {
            Self::MacOs
        }
        #[cfg(target_os = "windows")]
        {
            Self::Windows
        }
        #[cfg(target_os = "linux")]
        {
            if std::env::var_os("WSL_DISTRO_NAME").is_some() {
                Self::Wsl
            } else {
                Self::Linux
            }
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        {
            Self::Linux
        }
    }

    /// `[os.<key>]` セクションで適用するキー順（WSL は `linux` の後に `wsl` を重ねる）
    pub fn override_keys(self) -> &'static [&'static str] {
        match self {
            Self::MacOs => &["macos"],
            Self::Windows => &["windows"],
            Self::Linux => &["linux"],
            Self::Wsl => &["linux", "wsl"],
        }
    }

    /// 優先して探索する OS 専用設定ファイル名（先頭ほど高優先度）
    pub fn file_names(self) -> &'static [&'static str] {
        match self {
            Self::MacOs => &["macos.conductty"],
            Self::Windows => &["windows.conductty"],
            Self::Linux => &["linux.conductty"],
            Self::Wsl => &["wsl.conductty", "linux.conductty"],
        }
    }
}

/// 設定ファイルの探索優先順位:
/// 1. `~/.config/conductty/config.conductty`
/// 2. `~/.config/config.conductty`
/// 3. `~/.conductty/config.conductty`
/// 4. `~/.config.conductty`
pub fn config_search_paths(home: &Path) -> Vec<PathBuf> {
    vec![
        home.join(".config")
            .join("conductty")
            .join("config.conductty"),
        home.join(".config").join("config.conductty"),
        home.join(".conductty").join("config.conductty"),
        home.join(".config.conductty"),
    ]
}

/// OS 専用設定ファイル（`<os>.conductty`）を優先しつつ探索するパス一覧を返す。
/// 各配置ディレクトリで `<os>.conductty` が見つかればそれを採用し、`config.conductty` は読まない。
pub fn config_search_paths_for_os(home: &Path, target_os: TargetOs) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let dirs = [
        home.join(".config").join("conductty"),
        home.join(".config"),
        home.join(".conductty"),
    ];
    for dir in dirs {
        for name in target_os.file_names() {
            paths.push(dir.join(name));
        }
        paths.push(dir.join("config.conductty"));
    }
    for name in target_os.file_names() {
        paths.push(home.join(format!(".{name}")));
    }
    paths.push(home.join(".config.conductty"));
    paths
}

fn resolve_home_dir() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(PathBuf::from)
    }
    #[cfg(not(target_os = "windows"))]
    {
        std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
    }
}

fn deserialize_include_compat<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum IncludeValue {
        One(String),
        Many(Vec<String>),
    }

    match Option::<IncludeValue>::deserialize(deserializer)? {
        None => Ok(None),
        Some(IncludeValue::One(s)) => Ok(Some(s)),
        Some(IncludeValue::Many(list)) => Ok(list.into_iter().next()),
    }
}

fn merge_plugins_array(base: &mut Vec<toml::Value>, overlay: Vec<toml::Value>) {
    for item in overlay {
        let overlay_id = item
            .as_table()
            .and_then(|t| t.get("id"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if let Some(id) = overlay_id
            && let Some(existing) = base.iter_mut().find(|b| {
                b.as_table()
                    .and_then(|t| t.get("id"))
                    .and_then(|v| v.as_str())
                    == Some(id.as_str())
            })
        {
            merge_toml(existing, item);
            continue;
        }
        base.push(item);
    }
}

fn merge_toml(base: &mut toml::Value, overlay: toml::Value) {
    match (base, overlay) {
        (toml::Value::Table(base_map), toml::Value::Table(overlay_map)) => {
            for (k, v) in overlay_map {
                if k == "include" {
                    continue;
                }
                if k == "plugins"
                    && let (Some(toml::Value::Array(base_arr)), toml::Value::Array(overlay_arr)) =
                        (base_map.get_mut(&k), &v)
                {
                    merge_plugins_array(base_arr, overlay_arr.clone());
                    continue;
                }
                if let Some(existing) = base_map.get_mut(&k) {
                    merge_toml(existing, v);
                } else {
                    base_map.insert(k, v);
                }
            }
        }
        (b, o) => *b = o,
    }
}

const MAX_CONFIG_FILE_BYTES: u64 = 1024 * 1024;

fn is_wsl_unc_path(inc: &str) -> bool {
    let norm: String = inc
        .chars()
        .map(|c| {
            if c == '/' {
                '\\'
            } else {
                c.to_ascii_lowercase()
            }
        })
        .collect();
    norm.starts_with("\\\\wsl.localhost\\") || norm.starts_with("\\\\wsl$\\")
}

fn resolve_include_path(base_dir: &Path, inc: &str) -> Result<PathBuf, String> {
    if matches!(inc.as_bytes(), [b'\\' | b'/', b'\\' | b'/', ..]) && !is_wsl_unc_path(inc) {
        return Err(format!("UNC include path is not allowed: {inc}"));
    }
    let inc_path = Path::new(inc);
    if inc_path.is_absolute() {
        Ok(inc_path.to_path_buf())
    } else {
        Ok(base_dir.join(inc_path))
    }
}

fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let (mut star_p, mut star_t) = (None, 0);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_p = Some(pi);
            star_t = ti;
            pi += 1;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn expand_glob_from(
    current: &Path,
    components: &[&str],
    out: &mut Vec<PathBuf>,
) -> Result<(), String> {
    let Some((&head, tail)) = components.split_first() else {
        if current.is_file() {
            out.push(current.to_path_buf());
        }
        return Ok(());
    };
    if !head.contains('*') && !head.contains('?') {
        let next = current.join(head);
        if next.exists() {
            return expand_glob_from(&next, tail, out);
        }
        return Ok(());
    }
    let Ok(entries) = std::fs::read_dir(current) else {
        return Ok(());
    };
    let mut children: Vec<(String, PathBuf)> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            glob_match(head, &name).then(|| (name, e.path()))
        })
        .collect();
    children.sort_by(|a, b| a.0.cmp(&b.0));
    for (_, path) in children {
        expand_glob_from(&path, tail, out)?;
    }
    Ok(())
}

fn resolve_include_paths(base_dir: &Path, inc: &str) -> Result<Vec<PathBuf>, String> {
    let resolved = resolve_include_path(base_dir, inc)?;
    if !inc.contains('*') && !inc.contains('?') {
        return Ok(vec![resolved]);
    }
    // glob パターンは先頭の非ワイルドカード親ディレクトリから順に展開する
    let mut prefix = PathBuf::new();
    let mut glob_comps: Vec<String> = Vec::new();
    let mut in_glob = false;
    for comp in resolved.components() {
        let s = comp.as_os_str().to_string_lossy();
        if !in_glob && !s.contains('*') && !s.contains('?') {
            prefix.push(comp);
        } else {
            in_glob = true;
            glob_comps.push(s.into_owned());
        }
    }
    let comp_refs: Vec<&str> = glob_comps.iter().map(String::as_str).collect();
    let mut matches = Vec::new();
    expand_glob_from(&prefix, &comp_refs, &mut matches)?;
    Ok(matches)
}

fn extract_include_specs(val: &toml::Value) -> Result<Vec<String>, String> {
    let Some(inc_val) = val.get("include") else {
        return Ok(Vec::new());
    };
    match inc_val {
        toml::Value::String(s) => Ok(vec![s.clone()]),
        toml::Value::Array(arr) => arr
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| "config include array must contain only strings".to_string())
            })
            .collect(),
        _ => Err("config include must be a string or an array of strings".to_string()),
    }
}

fn load_included_base(
    specs: &[String],
    base_dir: &Path,
    depth: u8,
    target_os: TargetOs,
    visited: &mut HashSet<PathBuf>,
) -> Result<Option<toml::Value>, String> {
    let mut merged: Option<toml::Value> = None;
    for spec in specs {
        for resolved in resolve_include_paths(base_dir, spec)? {
            let loaded = load_toml_with_include_inner(&resolved, depth + 1, target_os, visited)?;
            match &mut merged {
                Some(base) => merge_toml(base, loaded),
                None => merged = Some(loaded),
            }
        }
    }
    Ok(merged)
}

fn apply_os_overrides(
    val: &mut toml::Value,
    target_os: TargetOs,
    base_dir: Option<&Path>,
    depth: u8,
    visited: &mut HashSet<PathBuf>,
) -> Result<(), String> {
    let Some(root_map) = val.as_table_mut() else {
        return Ok(());
    };
    let Some(toml::Value::Table(mut os_map)) = root_map.remove("os") else {
        return Ok(());
    };

    for key in target_os.override_keys() {
        let Some(mut section) = os_map.remove(*key) else {
            continue;
        };
        if depth < 5
            && let Some(dir) = base_dir
        {
            let specs = extract_include_specs(&section)?;
            if let Some(mut included) = load_included_base(&specs, dir, depth, target_os, visited)?
            {
                merge_toml(&mut included, section);
                section = included;
            }
        }
        merge_toml(val, section);
    }
    Ok(())
}

fn update_theme_in_toml_text(raw: &str, theme_name: &str) -> String {
    // 改行や制御文字で行を足して別の設定を書き込まれないよう、TOML の basic string としてエスケープする
    let escaped: String = theme_name
        .chars()
        .map(|c| match c {
            '\\' => "\\\\".to_string(),
            '"' => "\\\"".to_string(),
            c if c.is_control() => format!("\\u{:04X}", c as u32),
            c => c.to_string(),
        })
        .collect();
    let new_line = format!("theme = \"{escaped}\"");
    let mut out = Vec::new();
    let mut in_appearance = false;
    let mut saw_appearance = false;
    let mut replaced = false;

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            if in_appearance && !replaced {
                out.push(new_line.clone());
                replaced = true;
            }
            in_appearance = trimmed.split('#').next().unwrap_or("").trim() == "[appearance]";
            if in_appearance {
                saw_appearance = true;
            }
            out.push(line.to_string());
            continue;
        }
        if in_appearance
            && !trimmed.starts_with('#')
            && trimmed
                .strip_prefix("theme")
                .is_some_and(|rest| rest.trim_start().starts_with('='))
        {
            if !replaced {
                out.push(new_line.clone());
                replaced = true;
            }
            continue;
        }
        out.push(line.to_string());
    }

    if in_appearance && !replaced {
        out.push(new_line.clone());
        replaced = true;
    }
    if !replaced && !saw_appearance {
        if !out.is_empty() && !out.last().is_some_and(|l| l.is_empty()) {
            out.push(String::new());
        }
        out.push("[appearance]".to_string());
        out.push(new_line);
    }

    let mut result = out.join("\n");
    if raw.ends_with('\n') || !result.is_empty() {
        result.push('\n');
    }
    result
}

#[cfg(test)]
fn load_toml_with_include(path: &Path, depth: u8) -> Result<toml::Value, String> {
    load_toml_with_include_for_os(path, depth, TargetOs::current())
}

fn load_toml_with_include_for_os(
    path: &Path,
    depth: u8,
    target_os: TargetOs,
) -> Result<toml::Value, String> {
    let mut visited = HashSet::new();
    load_toml_with_include_inner(path, depth, target_os, &mut visited)
}

fn load_toml_with_include_inner(
    path: &Path,
    depth: u8,
    target_os: TargetOs,
    visited: &mut HashSet<PathBuf>,
) -> Result<toml::Value, String> {
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if !visited.insert(canonical.clone()) {
        return Err(format!(
            "cyclic config include detected: {}",
            path.display()
        ));
    }
    let meta = std::fs::metadata(path)
        .map_err(|e| format!("config metadata error ({}): {e}", path.display()))?;
    if !meta.is_file() {
        visited.remove(&canonical);
        return Err(format!("config is not a regular file: {}", path.display()));
    }
    if meta.len() > MAX_CONFIG_FILE_BYTES {
        visited.remove(&canonical);
        return Err(format!(
            "config file too large ({} bytes): {}",
            meta.len(),
            path.display()
        ));
    }

    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("config read error ({}): {e}", path.display()))?;
    let mut val: toml::Value = raw
        .parse()
        .map_err(|e| format!("config parse error ({}): {e}", path.display()))?;

    let base_dir = path.parent().unwrap_or_else(|| Path::new("."));
    if depth < 5 {
        let specs = extract_include_specs(&val)?;
        if let Some(mut base) = load_included_base(&specs, base_dir, depth, target_os, visited)? {
            merge_toml(&mut base, val);
            val = base;
        }
    }
    apply_os_overrides(&mut val, target_os, Some(base_dir), depth + 1, visited)?;
    visited.remove(&canonical);
    Ok(val)
}

/// 利用可能なビルトインテーマ名一覧（正規名称）
pub const THEME_PRESETS: &[&str] = &[
    "Solarized Dark",
    "Solarized Light",
    "Dracula",
    "GitHub Dark",
    "GitHub Light",
    "Gruvbox Dark",
    "Gruvbox Light",
    "Gruvbox Material",
    "Tokyo Night",
    "Tokyo Night Day",
    "Tokyo Night Moon",
    "Tokyo Night Night",
    "Tokyo Night Storm",
    "Cyberpunk",
    "Cyberpunk-icy",
    "Dopagaki",
    "Mesugaki",
    "Chemical Dark",
    "Chemical Light",
];

fn normalize_theme_key(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// テーマ名からテーマを決める。プリセットに無い名前は Ghostty 形式のテーマファイルとして探す
/// （`~/.config/conductty/themes/<名前>`）
pub fn find_theme(name: &str) -> Option<(String, ResolvedTheme)> {
    if let Some((canonical, theme)) = resolve_theme_preset(name) {
        return Some((canonical.to_string(), theme));
    }
    let text = read_theme_file(&theme_file_path(name)?)?;
    Some((name.to_string(), parse_ghostty_theme(&text)))
}

const MAX_THEME_FILE_BYTES: u64 = 1024 * 1024;

/// テーマファイルを読む。普通のファイル（/dev/zero や FIFO ではない）で、大きすぎないものだけ
fn read_theme_file(path: &Path) -> Option<String> {
    use std::io::Read;
    // open() on a FIFO blocks until a writer appears, so reject non-regular files before opening
    if !std::fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_THEME_FILE_BYTES {
        return None;
    }
    let mut text = String::new();
    file.take(MAX_THEME_FILE_BYTES)
        .read_to_string(&mut text)
        .ok()?;
    Some(text)
}

fn theme_file_path(name: &str) -> Option<PathBuf> {
    // 名前は themes の中のファイルだけを指す（IPC からも渡るため、絶対パスや外のファイルへ出られないようにする）
    if name.is_empty()
        || name.contains(['/', '\\', ':'])
        || name == "."
        || name == ".."
        || name.chars().any(char::is_control)
    {
        return None;
    }
    resolve_home_dir().map(|home| home.join(".config/conductty/themes").join(name))
}

/// Ghostty のテーマファイル（`key = value` の行）を読む。知らない項目は無視する
pub fn parse_ghostty_theme(text: &str) -> ResolvedTheme {
    let mut theme = ResolvedTheme::default();
    let mut cursor = None;
    for line in text.lines().map(str::trim) {
        if line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        if key == "bold-is-bright" {
            theme.bold_is_bright = value == "true";
            continue;
        }
        if key == "palette" {
            if let Some((i, color)) = parse_palette_entry(value) {
                theme.palette[i] = color;
            }
            continue;
        }
        let Some(color) = parse_hex_rgb(value) else {
            continue;
        };
        match key {
            "background" => theme.bg = color,
            "foreground" => theme.fg = color,
            "cursor-color" => cursor = Some(color),
            "cursor-text" => theme.cursor_text = Some(color),
            "selection-background" => theme.selection_bg = Some(color),
            "selection-foreground" => theme.selection_fg = Some(color),
            _ => {}
        }
    }
    // Ghostty に無い conductty の画面の色は、テーマの色から決める
    theme.cursor = cursor.unwrap_or(theme.fg);
    theme.accent = cursor.unwrap_or(theme.palette[4]);
    theme.drawer_bg = mix_rgb(theme.bg, [0, 0, 0], 0.3);
    theme.card_bg = mix_rgb(theme.bg, theme.fg, 0.1);
    theme
}

/// Ghostty の `palette` の値（"N=#rrggbb"）を読む
fn parse_palette_entry(value: &str) -> Option<(usize, [u8; 3])> {
    let (index, color) = value.split_once('=')?;
    Some((
        index.trim().parse::<u8>().ok()? as usize,
        parse_hex_rgb(color)?,
    ))
}

fn mix_rgb(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    std::array::from_fn(|i| (a[i] as f32 + (b[i] as f32 - a[i] as f32) * t).round() as u8)
}

/// Ghostty の Cyberpunk の 16 色
const CYBERPUNK_ANSI: [[u8; 3]; 16] = [
    [0x00, 0x00, 0x00], // Black
    [0xff, 0x70, 0x92], // Red
    [0x00, 0xfb, 0xac], // Green
    [0xff, 0xfa, 0x6a], // Yellow
    [0x00, 0xbf, 0xff], // Blue
    [0xdf, 0x95, 0xff], // Magenta
    [0x86, 0xcb, 0xfe], // Cyan
    [0xff, 0xff, 0xff], // White
    [0x59, 0x59, 0x59], // Bright Black
    [0xff, 0x8a, 0xa4], // Bright Red
    [0x21, 0xf6, 0xbc], // Bright Green
    [0xff, 0xf7, 0x87], // Bright Yellow
    [0x1b, 0xcc, 0xfd], // Bright Blue
    [0xe6, 0xae, 0xfe], // Bright Magenta
    [0x99, 0xd6, 0xfc], // Bright Cyan
    [0xff, 0xff, 0xff], // Bright White
];

/// Ghostty の cyberpunk-icy の 16 色
const CYBERPUNK_ICY_ANSI: [[u8; 3]; 16] = [
    [0x1a, 0x1a, 0x2e], // Black
    [0xff, 0x00, 0x55], // Red
    [0x00, 0xff, 0x9f], // Green
    [0xff, 0xfc, 0x00], // Yellow
    [0x7b, 0x2f, 0xff], // Blue
    [0xff, 0x00, 0xff], // Magenta
    [0x00, 0xff, 0xff], // Cyan
    [0xd4, 0xb3, 0xf7], // White
    [0x44, 0x44, 0x68], // Bright Black
    [0xff, 0x33, 0x77], // Bright Red
    [0x33, 0xff, 0xb2], // Bright Green
    [0xff, 0xfe, 0x33], // Bright Yellow
    [0x99, 0x55, 0xff], // Bright Blue
    [0xff, 0x55, 0xff], // Bright Magenta
    [0x55, 0xff, 0xff], // Bright Cyan
    [0xff, 0xff, 0xff], // Bright White
];

/// テーマ名から正規名称と ResolvedTheme を解決する（大文字小文字・空白・ハイフン無視）
pub fn resolve_theme_preset(name: &str) -> Option<(&'static str, ResolvedTheme)> {
    match normalize_theme_key(name).as_str() {
        "solarizeddark" => Some((
            "Solarized Dark",
            ResolvedTheme {
                bg: [0x00, 0x2b, 0x36],
                fg: [0x83, 0x94, 0x96],
                accent: [0x26, 0x8b, 0xd2],
                drawer_bg: [0x00, 0x21, 0x2b],
                card_bg: [0x07, 0x36, 0x42],
                cursor: [0x93, 0xa1, 0xa1],
                ..ResolvedTheme::default()
            },
        )),
        "solarizedlight" => Some((
            "Solarized Light",
            ResolvedTheme {
                bg: [0xfd, 0xf6, 0xe3],
                fg: [0x58, 0x6e, 0x75],
                accent: [0x26, 0x8b, 0xd2],
                drawer_bg: [0xee, 0xe8, 0xd5],
                card_bg: [0xe4, 0xdd, 0xc8],
                cursor: [0x65, 0x7b, 0x83],
                ..ResolvedTheme::default()
            },
        )),
        "dracula" => Some((
            "Dracula",
            ResolvedTheme {
                bg: [0x28, 0x2a, 0x36],
                fg: [0xf8, 0xf8, 0xf2],
                accent: [0xbd, 0x93, 0xf9],
                drawer_bg: [0x21, 0x22, 0x2c],
                card_bg: [0x34, 0x37, 0x46],
                cursor: [0xff, 0x79, 0xc6],
                ..ResolvedTheme::default()
            },
        )),
        "githubdark" => Some((
            "GitHub Dark",
            ResolvedTheme {
                bg: [0x0d, 0x11, 0x17],
                fg: [0xe6, 0xed, 0xf3],
                accent: [0x58, 0xa6, 0xff],
                drawer_bg: [0x01, 0x04, 0x09],
                card_bg: [0x16, 0x1b, 0x22],
                cursor: [0x58, 0xa6, 0xff],
                ..ResolvedTheme::default()
            },
        )),
        "githublight" => Some((
            "GitHub Light",
            ResolvedTheme {
                bg: [0xff, 0xff, 0xff],
                fg: [0x1f, 0x23, 0x28],
                accent: [0x09, 0x69, 0xda],
                drawer_bg: [0xf6, 0xf8, 0xfa],
                card_bg: [0xea, 0xee, 0xf2],
                cursor: [0x09, 0x69, 0xda],
                ..ResolvedTheme::default()
            },
        )),
        "gruvboxdark" | "gruvbox" => Some((
            "Gruvbox Dark",
            ResolvedTheme {
                bg: [0x28, 0x28, 0x28],
                fg: [0xeb, 0xdb, 0xb2],
                accent: [0xfe, 0x80, 0x19],
                drawer_bg: [0x1d, 0x20, 0x21],
                card_bg: [0x3c, 0x38, 0x36],
                cursor: [0xfb, 0xf1, 0xc7],
                ..ResolvedTheme::default()
            },
        )),
        "gruvboxlight" => Some((
            "Gruvbox Light",
            ResolvedTheme {
                bg: [0xfb, 0xf1, 0xc7],
                fg: [0x3c, 0x38, 0x36],
                accent: [0xd6, 0x5d, 0x0e],
                drawer_bg: [0xf2, 0xe5, 0xbc],
                card_bg: [0xeb, 0xdb, 0xb2],
                cursor: [0x3c, 0x38, 0x36],
                ..ResolvedTheme::default()
            },
        )),
        "gruvboxmaterial" => Some((
            "Gruvbox Material",
            ResolvedTheme {
                bg: [0x29, 0x28, 0x28],
                fg: [0xd4, 0xbe, 0x98],
                accent: [0xe7, 0x8a, 0x4e],
                drawer_bg: [0x1d, 0x20, 0x21],
                card_bg: [0x32, 0x30, 0x2f],
                cursor: [0xd4, 0xbe, 0x98],
                ..ResolvedTheme::default()
            },
        )),
        "tokyonight" | "tokyonightnight" => Some((
            if normalize_theme_key(name) == "tokyonightnight" {
                "Tokyo Night Night"
            } else {
                "Tokyo Night"
            },
            ResolvedTheme {
                bg: [0x1a, 0x1b, 0x26],
                fg: [0xc0, 0xca, 0xf5],
                accent: [0x7a, 0xa2, 0xf7],
                drawer_bg: [0x16, 0x16, 0x1e],
                card_bg: [0x24, 0x28, 0x3b],
                cursor: [0xc0, 0xca, 0xf5],
                ..ResolvedTheme::default()
            },
        )),
        "tokyonightday" => Some((
            "Tokyo Night Day",
            ResolvedTheme {
                bg: [0xe1, 0xe2, 0xe7],
                fg: [0x37, 0x60, 0xbf],
                accent: [0x2e, 0x7d, 0xe9],
                drawer_bg: [0xd0, 0xd5, 0xe3],
                card_bg: [0xc4, 0xc8, 0xda],
                cursor: [0x37, 0x60, 0xbf],
                ..ResolvedTheme::default()
            },
        )),
        "tokyonightstorm" => Some((
            "Tokyo Night Storm",
            ResolvedTheme {
                bg: [0x24, 0x28, 0x3b],
                fg: [0xc0, 0xca, 0xf5],
                accent: [0x7a, 0xa2, 0xf7],
                drawer_bg: [0x1f, 0x23, 0x35],
                card_bg: [0x29, 0x2e, 0x42],
                cursor: [0xc0, 0xca, 0xf5],
                ..ResolvedTheme::default()
            },
        )),
        "tokyonightmoon" => Some((
            "Tokyo Night Moon",
            ResolvedTheme {
                bg: [0x22, 0x24, 0x36],
                fg: [0xc8, 0xd3, 0xf5],
                accent: [0x7a, 0xa2, 0xf7],
                drawer_bg: [0x1e, 0x20, 0x30],
                card_bg: [0x2f, 0x33, 0x4d],
                cursor: [0x82, 0xaa, 0xff],
                ..ResolvedTheme::default()
            },
        )),
        // Ghostty の Cyberpunk に合わせる
        "cyberpunk" => Some(("Cyberpunk", {
            let bg = [0x33, 0x2a, 0x57];
            let fg = [0xe5, 0xe5, 0xe5];
            let mut theme = ResolvedTheme {
                bg,
                fg,
                accent: [0x21, 0xf6, 0xbc],
                drawer_bg: mix_rgb(bg, [0, 0, 0], 0.3),
                card_bg: mix_rgb(bg, fg, 0.1),
                cursor: [0x21, 0xf6, 0xbc],
                cursor_text: Some([0x99, 0x99, 0x99]),
                selection_bg: Some([0xc1, 0xde, 0xff]),
                selection_fg: Some([0x00, 0x00, 0x00]),
                ..ResolvedTheme::default()
            };
            theme.palette[..16].copy_from_slice(&CYBERPUNK_ANSI);
            theme
        })),
        // Ghostty の cyberpunk-icy に合わせる（黒に近い背景・薄紫の文字・シアンの差し色と、16 色）
        "cyberpunkicy" => Some(("Cyberpunk-icy", {
            let mut theme = ResolvedTheme {
                bg: [0x0a, 0x0a, 0x0f],
                fg: [0xd4, 0xb3, 0xf7],
                accent: [0x00, 0xff, 0xff],
                drawer_bg: [0x05, 0x05, 0x09],
                card_bg: [0x1a, 0x1a, 0x2e],
                cursor: [0x00, 0xff, 0xff],
                ..ResolvedTheme::default()
            };
            theme.palette[..16].copy_from_slice(&CYBERPUNK_ICY_ANSI);
            theme
        })),
        "dopagaki" | "dopamine" => Some((
            "Dopagaki",
            ResolvedTheme {
                bg: [0x14, 0x05, 0x24],
                fg: [0xff, 0xf2, 0xff],
                accent: [0x39, 0xff, 0x14],
                drawer_bg: [0x0d, 0x03, 0x1a],
                card_bg: [0x24, 0x0b, 0x42],
                cursor: [0xff, 0x00, 0xc8],
                ..ResolvedTheme::default()
            },
        )),
        "mesugaki" => Some(("Mesugaki", {
            const MESUGAKI_ANSI: [[u8; 3]; 16] = [
                [0x2a, 0x14, 0x26], // black
                [0xff, 0x4d, 0x7d], // red
                [0x6e, 0xe7, 0xb7], // green
                [0xff, 0xd1, 0x66], // yellow
                [0xa5, 0xb4, 0xfc], // blue
                [0xff, 0x6e, 0xc7], // magenta
                [0x7d, 0xd3, 0xfc], // cyan
                [0xfc, 0xe7, 0xf3], // white
                [0x8f, 0x62, 0x82], // bright black
                [0xff, 0x75, 0x97], // bright red
                [0x99, 0xf6, 0xe4], // bright green
                [0xff, 0xe0, 0x8a], // bright yellow
                [0xc4, 0xb5, 0xfd], // bright blue
                [0xff, 0x94, 0xd6], // bright magenta
                [0xba, 0xe6, 0xfd], // bright cyan
                [0xff, 0xf5, 0xfb], // bright white
            ];
            let mut theme = ResolvedTheme {
                bg: [0x1a, 0x0a, 0x16],
                fg: [0xff, 0xe8, 0xf6],
                accent: [0xff, 0x4d, 0xa6],
                drawer_bg: [0x12, 0x06, 0x10],
                card_bg: [0x2b, 0x12, 0x26],
                cursor: [0xff, 0x1e, 0x8a],
                selection_bg: Some([0x59, 0x1b, 0x47]),
                ..ResolvedTheme::default()
            };
            theme.palette[..16].copy_from_slice(&MESUGAKI_ANSI);
            theme
        })),
        "chemicaldark" | "chemical" => Some(("Chemical Dark", {
            const CHEMICAL_DARK_ANSI: [[u8; 3]; 16] = [
                [0x12, 0x1c, 0x15], // black
                [0xff, 0x3b, 0x5c], // red (corrosive crimson)
                [0x7a, 0xff, 0x00], // green (acid lime)
                [0xe5, 0xff, 0x2e], // yellow (hazard amber)
                [0x38, 0x9b, 0xff], // blue (reagent cobalt)
                [0xd9, 0x46, 0xef], // magenta (phenolphthalein violet)
                [0x00, 0xf5, 0xd4], // cyan (fluorescent beaker teal)
                [0xc8, 0xe6, 0xc3], // white
                [0x4c, 0x6b, 0x51], // bright black
                [0xff, 0x6b, 0x85], // bright red
                [0xa8, 0xff, 0x4d], // bright green
                [0xf3, 0xff, 0x70], // bright yellow
                [0x70, 0xb8, 0xff], // bright blue
                [0xec, 0x79, 0xf9], // bright magenta
                [0x64, 0xff, 0xe5], // bright cyan
                [0xed, 0xff, 0xe9], // bright white
            ];
            let mut theme = ResolvedTheme {
                bg: [0x0b, 0x11, 0x0d],
                fg: [0xdc, 0xf2, 0xd8],
                accent: [0x7a, 0xff, 0x00],
                drawer_bg: [0x07, 0x0c, 0x09],
                card_bg: [0x14, 0x20, 0x17],
                cursor: [0xb4, 0xff, 0x00],
                selection_bg: Some([0x1f, 0x3f, 0x1c]),
                ..ResolvedTheme::default()
            };
            theme.palette[..16].copy_from_slice(&CHEMICAL_DARK_ANSI);
            theme
        })),
        "chemicallight" => Some(("Chemical Light", {
            const CHEMICAL_LIGHT_ANSI: [[u8; 3]; 16] = [
                [0x1a, 0x2e, 0x1d], // black
                [0xc4, 0x12, 0x3b], // red (corrosive acid red)
                [0x2e, 0x8b, 0x00], // green (toxic reagent green)
                [0x8a, 0x70, 0x00], // yellow (hazard sulfur)
                [0x00, 0x5c, 0xb8], // blue (copper sulfate blue)
                [0x9c, 0x19, 0xb5], // magenta (phenolphthalein magenta)
                [0x00, 0x7d, 0x73], // cyan (fluorescent reagent teal)
                [0xd5, 0xe3, 0xcd], // white
                [0x56, 0x70, 0x59], // bright black
                [0xe0, 0x28, 0x52], // bright red
                [0x3f, 0xad, 0x00], // bright green
                [0xa8, 0x89, 0x00], // bright yellow
                [0x1a, 0x76, 0xd2], // bright blue
                [0xba, 0x2e, 0xd4], // bright magenta
                [0x00, 0x99, 0x8c], // bright cyan
                [0xf7, 0xfc, 0xf4], // bright white
            ];
            let mut theme = ResolvedTheme {
                bg: [0xf2, 0xf7, 0xee],
                fg: [0x13, 0x24, 0x16],
                accent: [0x2e, 0x8b, 0x00],
                drawer_bg: [0xe5, 0xee, 0xdf],
                card_bg: [0xff, 0xff, 0xf8],
                cursor: [0x5a, 0xb8, 0x00],
                selection_bg: Some([0xc9, 0xeb, 0xa8]),
                ..ResolvedTheme::default()
            };
            theme.palette[..16].copy_from_slice(&CHEMICAL_LIGHT_ANSI);
            theme
        })),
        _ => None,
    }
}

fn try_with_toml_path(
    accepted: &toml::Value,
    path: &[String],
    val: toml::Value,
) -> Result<toml::Value, toml::de::Error> {
    let mut candidate = accepted.clone();
    let mut cur = &mut candidate;
    for key in &path[..path.len().saturating_sub(1)] {
        cur = match cur {
            toml::Value::Table(table) => table
                .entry(key.clone())
                .or_insert_with(|| toml::Value::Table(toml::map::Map::new())),
            _ => break,
        };
    }
    if let (Some(last), Some(table)) = (path.last(), cur.as_table_mut()) {
        table.insert(last.clone(), val);
    }
    candidate.clone().try_into::<AppConfig>()?;
    Ok(candidate)
}

fn apply_resilient_array(
    accepted: &mut toml::Value,
    path: &[String],
    arr: Vec<toml::Value>,
    warnings: &mut Vec<String>,
) {
    let mut valid = Vec::new();
    for (idx, item) in arr.into_iter().enumerate() {
        let mut next = valid.clone();
        next.push(item.clone());
        match try_with_toml_path(accepted, path, toml::Value::Array(next)) {
            Ok(_) => valid.push(item),
            Err(err) => warnings.push(format!("{}[{idx}]: {err}", path.join("."))),
        }
    }
    if !valid.is_empty()
        && let Ok(updated) = try_with_toml_path(accepted, path, toml::Value::Array(valid))
    {
        *accepted = updated;
    }
}

fn apply_resilient_table(
    accepted: &mut toml::Value,
    path: &mut Vec<String>,
    table: toml::map::Map<String, toml::Value>,
    warnings: &mut Vec<String>,
) {
    for (k, v) in table {
        path.push(k);
        match try_with_toml_path(accepted, path, v.clone()) {
            Ok(updated) => *accepted = updated,
            Err(err) => match v {
                toml::Value::Table(sub) => apply_resilient_table(accepted, path, sub, warnings),
                toml::Value::Array(arr) => apply_resilient_array(accepted, path, arr, warnings),
                _ => warnings.push(format!("{}: {err}", path.join("."))),
            },
        }
        path.pop();
    }
}

impl AppConfig {
    pub fn load() -> Self {
        Self::load_for_os(TargetOs::current())
    }

    pub fn load_for_os(target_os: TargetOs) -> Self {
        if let Some(home) = resolve_home_dir() {
            let paths = config_search_paths_for_os(&home, target_os);
            for path in &paths {
                if path.is_file() {
                    match load_toml_with_include_for_os(path, 0, target_os) {
                        Ok(val) => {
                            let (cfg, warnings) = Self::from_toml_value_resilient(val);
                            for w in warnings {
                                eprintln!("[conductty] config warning ({w})");
                            }
                            eprintln!("[conductty] loaded config: {}", path.display());
                            return cfg;
                        }
                        Err(err) => {
                            eprintln!("[conductty] {err}");
                            return Self::default();
                        }
                    }
                }
            }
            eprintln!(
                "[conductty] config not found (checked home: {}), using default",
                home.display()
            );
        }
        Self::default()
    }

    /// 設定値の一部が不正でも、不正な項目だけをデフォルト値にフォールバックし、残りの有効な設定を読み込む。
    pub fn from_toml_value_resilient(val: toml::Value) -> (Self, Vec<String>) {
        if let Ok(cfg) = val.clone().try_into::<Self>() {
            return (cfg, Vec::new());
        }
        let mut accepted = toml::Value::Table(toml::map::Map::new());
        let mut warnings = Vec::new();
        if let toml::Value::Table(table) = val {
            let mut path = Vec::new();
            apply_resilient_table(&mut accepted, &mut path, table, &mut warnings);
        } else {
            warnings.push("root: expected TOML table".to_string());
        }
        let cfg = accepted.try_into::<Self>().unwrap_or_default();
        (cfg, warnings)
    }

    pub fn from_toml_str(raw: &str) -> Result<Self, toml::de::Error> {
        Self::from_toml_str_for_os(raw, TargetOs::current())
    }

    pub fn from_toml_str_for_os(raw: &str, target_os: TargetOs) -> Result<Self, toml::de::Error> {
        let mut val: toml::Value = toml::from_str(raw)?;
        let mut visited = HashSet::new();
        let _ = apply_os_overrides(&mut val, target_os, None, 0, &mut visited);
        val.try_into()
    }

    pub fn active_config_path() -> Option<PathBuf> {
        let home = resolve_home_dir()?;
        let paths = config_search_paths_for_os(&home, TargetOs::current());
        paths.iter().find(|p| p.is_file()).cloned().or_else(|| {
            Some(
                home.join(".config")
                    .join("conductty")
                    .join("config.conductty"),
            )
        })
    }

    pub fn save_theme_to_config(theme_name: &str) -> Result<PathBuf, String> {
        let path = Self::active_config_path()
            .ok_or_else(|| "設定ファイルの保存先ホームディレクトリが見つかりません".to_string())?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("設定ディレクトリ作成失敗: {e}"))?;
        }
        let existing = if path.is_file() {
            std::fs::read_to_string(&path).map_err(|e| format!("設定ファイル読み込み失敗: {e}"))?
        } else {
            String::new()
        };
        let updated = update_theme_in_toml_text(&existing, theme_name);
        std::fs::write(&path, updated).map_err(|e| format!("設定ファイル書き込み失敗: {e}"))?;
        Ok(path)
    }

    pub fn resolve_theme(&self) -> ResolvedTheme {
        let mut base = find_theme(&self.appearance.theme)
            .map(|(_, t)| t)
            .unwrap_or_default();

        if let Some(hex) = self.theme.background.as_deref().and_then(parse_hex_rgb) {
            base.bg = hex;
        }
        if let Some(hex) = self.theme.foreground.as_deref().and_then(parse_hex_rgb) {
            base.fg = hex;
        }
        if let Some(hex) = self.theme.accent.as_deref().and_then(parse_hex_rgb) {
            base.accent = hex;
        }
        if let Some(hex) = self
            .theme
            .drawer_background
            .as_deref()
            .and_then(parse_hex_rgb)
        {
            base.drawer_bg = hex;
        }
        if let Some(hex) = self
            .theme
            .card_background
            .as_deref()
            .and_then(parse_hex_rgb)
        {
            base.card_bg = hex;
        }
        if let Some(hex) = self.theme.cursor.as_deref().and_then(parse_hex_rgb) {
            base.cursor = hex;
        }
        if let Some(v) = self.appearance.bold_is_bright {
            base.bold_is_bright = v;
        }
        for (i, color) in self
            .theme
            .palette
            .iter()
            .filter_map(|v| parse_palette_entry(v))
        {
            base.palette[i] = color;
        }
        if let Some(hex) = self.theme.cursor_text.as_deref().and_then(parse_hex_rgb) {
            base.cursor_text = Some(hex);
        }
        if let Some(hex) = self
            .theme
            .selection_background
            .as_deref()
            .and_then(parse_hex_rgb)
        {
            base.selection_bg = Some(hex);
        }
        if let Some(hex) = self
            .theme
            .selection_foreground
            .as_deref()
            .and_then(parse_hex_rgb)
        {
            base.selection_fg = Some(hex);
        }
        base
    }
}

pub fn parse_hex_rgb(s: &str) -> Option<[u8; 3]> {
    let hex = s.trim().strip_prefix('#').unwrap_or(s.trim());
    if hex.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some([r, g, b])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cell_colors_resolve_with_theme_palette_and_reverse() {
        use crate::cell::Rgb;
        let mut theme = ResolvedTheme::default();
        theme.palette[1] = [0xff, 0x00, 0x55];
        let cell = |fg, bg, reverse| Cell {
            fg,
            bg,
            reverse,
            ..Cell::default()
        };

        assert_eq!(theme.cell_colors(&Cell::default()), (theme.fg, None));
        assert_eq!(
            theme.cell_colors(&cell(
                Color::Indexed(1),
                Color::Rgb(Rgb { r: 1, g: 2, b: 3 }),
                false
            )),
            ([0xff, 0x00, 0x55], Some([1, 2, 3]))
        );
        // 反転で背景が既定色なら、前景にはテーマの背景色を使う
        assert_eq!(
            theme.cell_colors(&cell(Color::Indexed(1), Color::Default, true)),
            (theme.bg, Some([0xff, 0x00, 0x55]))
        );
    }

    #[test]
    fn parses_ghostty_theme_file() {
        let theme = parse_ghostty_theme(
            "# comment\n\
             palette = 1=#ff0055\n\
             palette = 200=00ffff\n\
             background = #0a0a0f\n\
             foreground = #d4b3f7\n\
             cursor-color = #00ffff\n\
             cursor-text = #0a0a0f\n\
             selection-background = #004d4d\n\
             selection-foreground = #0a0a0f\n\
             font-size = 14\n",
        );
        assert_eq!(theme.palette[1], [0xff, 0x00, 0x55]);
        assert_eq!(theme.palette[200], [0x00, 0xff, 0xff]);
        // 書かれていない番号は既定のまま
        assert_eq!(theme.palette[2], DEFAULT_PALETTE[2]);
        assert_eq!(
            (theme.bg, theme.fg),
            ([0x0a, 0x0a, 0x0f], [0xd4, 0xb3, 0xf7])
        );
        assert_eq!(
            (theme.cursor, theme.accent),
            ([0x00, 0xff, 0xff], [0x00, 0xff, 0xff])
        );
        assert_eq!(theme.cursor_text, Some([0x0a, 0x0a, 0x0f]));
        assert_eq!(theme.selection_bg, Some([0x00, 0x4d, 0x4d]));
        assert_eq!(theme.selection_fg, Some([0x0a, 0x0a, 0x0f]));
    }

    #[test]
    fn theme_file_path_stays_in_themes_dir() {
        assert_eq!(theme_file_path(""), None);
        assert_eq!(theme_file_path("."), None);
        assert_eq!(theme_file_path(".."), None);
        assert_eq!(theme_file_path("../config.conductty"), None);
        assert_eq!(theme_file_path("a/b"), None);
        assert_eq!(theme_file_path("a\\b"), None);
        assert_eq!(theme_file_path("/tmp/my-theme"), None);
        assert_eq!(theme_file_path("C:\\themes\\my-theme"), None);
        assert_eq!(theme_file_path("C:my-theme"), None);
        assert!(
            theme_file_path("cyberpunk-icy")
                .is_some_and(|p| p.ends_with(".config/conductty/themes/cyberpunk-icy"))
        );
    }

    #[test]
    fn theme_file_must_be_small_regular_file() {
        let dir = std::env::temp_dir().join(format!("conductty-theme-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ok = dir.join("ok");
        std::fs::write(&ok, "background = #000000\n").unwrap();
        assert!(read_theme_file(&ok).is_some());
        let big = dir.join("big");
        std::fs::write(&big, vec![b'#'; MAX_THEME_FILE_BYTES as usize + 1]).unwrap();
        assert_eq!(read_theme_file(&big), None);
        assert_eq!(read_theme_file(&dir), None);
        assert_eq!(read_theme_file(&dir.join("missing")), None);
        #[cfg(unix)]
        {
            assert_eq!(read_theme_file(Path::new("/dev/zero")), None);
            // opening a FIFO with no writer would block forever, so it must be rejected before open
            let fifo = dir.join("fifo");
            assert!(
                std::process::Command::new("mkfifo")
                    .arg(&fifo)
                    .status()
                    .unwrap()
                    .success()
            );
            assert_eq!(read_theme_file(&fifo), None);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn saving_theme_escapes_newlines_and_controls() {
        let out = update_theme_in_toml_text("", "x\"\n[evil]\nkey = 1\u{7}");
        let val: toml::Value = out.parse().unwrap();
        assert_eq!(val.as_table().unwrap().len(), 1);
        assert_eq!(
            val["appearance"]["theme"].as_str(),
            Some("x\"\n[evil]\nkey = 1\u{7}")
        );
    }

    #[test]
    fn theme_section_overrides_palette_and_selection() {
        let mut config = AppConfig::default();
        config.theme.palette = vec!["1=#ff0055".to_string(), "300=#000000".to_string()];
        config.theme.selection_background = Some("#004d4d".to_string());
        config.theme.cursor_text = Some("#0a0a0f".to_string());
        let theme = config.resolve_theme();
        assert_eq!(theme.palette[1], [0xff, 0x00, 0x55]);
        assert_eq!(theme.selection_bg, Some([0x00, 0x4d, 0x4d]));
        assert_eq!(theme.selection_fg, None);
        assert_eq!(theme.cursor_text, Some([0x0a, 0x0a, 0x0f]));
    }

    #[test]
    fn bold_is_bright_uses_bright_palette_for_bold_0_to_7() {
        let bold_red = Cell {
            fg: Color::Indexed(1),
            bold: true,
            ..Cell::default()
        };
        let theme = ResolvedTheme::default();
        assert_eq!(theme.cell_colors(&bold_red).0, DEFAULT_PALETTE[1]);

        let theme = parse_ghostty_theme("bold-is-bright = true\n");
        assert_eq!(theme.cell_colors(&bold_red).0, DEFAULT_PALETTE[9]);
        // 太字でない文字と 8 番以降は変えない
        let red = Cell {
            bold: false,
            ..bold_red
        };
        assert_eq!(theme.cell_colors(&red).0, DEFAULT_PALETTE[1]);
        let bold_bright = Cell {
            fg: Color::Indexed(9),
            ..bold_red
        };
        assert_eq!(theme.cell_colors(&bold_bright).0, DEFAULT_PALETTE[9]);

        // [appearance] の指定がテーマより優先する
        let mut config = AppConfig::default();
        config.appearance.bold_is_bright = Some(true);
        assert!(config.resolve_theme().bold_is_bright);
    }

    #[test]
    fn cyberpunk_preset_has_ghostty_cyberpunk_colors() {
        let (name, theme) = resolve_theme_preset("cyberpunk").unwrap();
        assert_eq!(name, "Cyberpunk");
        assert_eq!(theme.palette[..16], CYBERPUNK_ANSI);
        assert_eq!(theme.palette[16..], DEFAULT_PALETTE[16..]);
        let ghostty = parse_ghostty_theme(
            "palette = 0=#000000\npalette = 1=#ff7092\npalette = 2=#00fbac\npalette = 3=#fffa6a\n\
             palette = 4=#00bfff\npalette = 5=#df95ff\npalette = 6=#86cbfe\npalette = 7=#ffffff\n\
             palette = 8=#595959\npalette = 9=#ff8aa4\npalette = 10=#21f6bc\npalette = 11=#fff787\n\
             palette = 12=#1bccfd\npalette = 13=#e6aefe\npalette = 14=#99d6fc\npalette = 15=#ffffff\n\
             background = #332a57\nforeground = #e5e5e5\ncursor-color = #21f6bc\n\
             cursor-text = #999999\nselection-background = #c1deff\nselection-foreground = #000000\n",
        );
        assert_eq!(theme, ghostty);
    }

    #[test]
    fn cyberpunk_icy_preset_has_ghostty_cyberpunk_icy_16_colors() {
        let (name, theme) = resolve_theme_preset("cyberpunk-icy").unwrap();
        assert_eq!(name, "Cyberpunk-icy");
        assert_eq!(theme.palette[..16], CYBERPUNK_ICY_ANSI);
        assert_eq!(theme.palette[1], [0xff, 0x00, 0x55]);
        // 17 番以降は標準の 256 色のまま
        assert_eq!(theme.palette[16..], DEFAULT_PALETTE[16..]);
        // Ghostty のテーマファイルを読んだときと同じ 16 色になる
        let ghostty = parse_ghostty_theme(
            "palette = 0=#1a1a2e\npalette = 1=#ff0055\npalette = 2=#00ff9f\npalette = 3=#fffc00\n\
             palette = 4=#7b2fff\npalette = 5=#ff00ff\npalette = 6=#00ffff\npalette = 7=#d4b3f7\n\
             palette = 8=#444468\npalette = 9=#ff3377\npalette = 10=#33ffb2\npalette = 11=#fffe33\n\
             palette = 12=#9955ff\npalette = 13=#ff55ff\npalette = 14=#55ffff\npalette = 15=#ffffff\n",
        );
        assert_eq!(theme.palette, ghostty.palette);
    }

    #[test]
    fn search_paths_follow_exact_priority_order() {
        let home = Path::new("/home/tester");
        let paths = config_search_paths(home);
        assert_eq!(
            paths,
            vec![
                PathBuf::from("/home/tester/.config/conductty/config.conductty"),
                PathBuf::from("/home/tester/.config/config.conductty"),
                PathBuf::from("/home/tester/.conductty/config.conductty"),
                PathBuf::from("/home/tester/.config.conductty"),
            ]
        );
    }

    #[test]
    fn partial_config_preserves_defaults_and_overrides_fields() {
        let raw = r##"
[features]
multiplexer_mode = true
left_drawer_mode = "collapsed"
right_drawer = false
embedded_browser = false

[appearance]
theme = "TokyoNight"
background_opacity = 0.85

[theme]
accent = "#ff9e64"

[keybinds]
new_tab = "ctrl+shift+t"
"##;
        let cfg = AppConfig::from_toml_str(raw).unwrap();
        assert!(cfg.features.multiplexer_mode);
        assert_eq!(cfg.features.left_drawer_mode, LeftDrawerMode::Collapsed);
        assert!(!cfg.features.right_drawer);
        assert!(!cfg.features.embedded_browser);
        assert!(cfg.features.kitty_graphics); // 未指定はデフォルト維持
        assert!((cfg.appearance.background_opacity - 0.85).abs() < f32::EPSILON);
        assert_eq!(cfg.keybinds.new_tab, "ctrl+shift+t");
        assert_eq!(cfg.keybinds.split_right, "alt+d"); // 未指定はデフォルト維持

        let resolved = cfg.resolve_theme();
        assert_eq!(resolved.bg, [0x1a, 0x1b, 0x26]); // TokyoNight preset
        assert_eq!(resolved.accent, [0xff, 0x9e, 0x64]); // custom hex override
    }

    #[test]
    fn reads_cursor_style_like_ghostty() {
        let cfg = AppConfig::from_toml_str(
            "[appearance]\ncursor_style = \"block_hollow\"\ncursor_style_blink = false\n",
        )
        .unwrap();
        assert_eq!(cfg.appearance.cursor_style, CursorStyle::BlockHollow);
        assert_eq!(cfg.appearance.cursor_style_blink, Some(false));
        let default = AppConfig::from_toml_str("").unwrap();
        assert_eq!(default.appearance.cursor_style, CursorStyle::Block);
        assert_eq!(default.appearance.cursor_style_blink, None);
    }

    #[test]
    fn include_loads_target_file_and_merges_overrides() {
        let dir = std::env::temp_dir().join("conductty_include_test");
        let _ = std::fs::create_dir_all(&dir);
        let base_path = dir.join("base.conductty");
        let entry_path = dir.join("entry.conductty");
        std::fs::write(
            &base_path,
            "[features]\nleft_drawer_mode = \"hidden\"\n[appearance]\nfont_size = 20.0\n",
        )
        .unwrap();
        std::fs::write(
            &entry_path,
            format!(
                "include = \"{}\"\n[appearance]\nfont_size = 16.0\n",
                base_path.display().to_string().replace('\\', "\\\\")
            ),
        )
        .unwrap();

        let val = load_toml_with_include(&entry_path, 0).unwrap();
        let cfg: AppConfig = val.try_into().unwrap();
        assert_eq!(cfg.features.left_drawer_mode, LeftDrawerMode::Hidden);
        assert!((cfg.appearance.font_size - 16.0).abs() < f32::EPSILON);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn os_search_paths_prioritize_os_specific_file_before_config() {
        let home = Path::new("/home/tester");

        let mac_paths = config_search_paths_for_os(home, TargetOs::MacOs);
        assert_eq!(
            mac_paths[0],
            PathBuf::from("/home/tester/.config/conductty/macos.conductty")
        );
        assert_eq!(
            mac_paths[1],
            PathBuf::from("/home/tester/.config/conductty/config.conductty")
        );

        let wsl_paths = config_search_paths_for_os(home, TargetOs::Wsl);
        assert_eq!(
            wsl_paths[0],
            PathBuf::from("/home/tester/.config/conductty/wsl.conductty")
        );
        assert_eq!(
            wsl_paths[1],
            PathBuf::from("/home/tester/.config/conductty/linux.conductty")
        );
        assert_eq!(
            wsl_paths[2],
            PathBuf::from("/home/tester/.config/conductty/config.conductty")
        );
    }

    #[test]
    fn os_section_overrides_apply_only_for_matching_os_and_wsl_layers_over_linux() {
        let raw = r##"
[appearance]
font_size = 18.0
background_opacity = 0.85

[keybinds]
split_right = "alt+d"

[os.macos.appearance]
font_size = 16.0

[os.macos.keybinds]
split_right = "cmd+d"

[os.windows.appearance]
font_size = 20.0

[os.linux.features]
embedded_browser = false

[os.linux.appearance]
font_size = 17.0

[os.wsl.appearance]
background_opacity = 1.0
"##;

        let mac = AppConfig::from_toml_str_for_os(raw, TargetOs::MacOs).unwrap();
        assert!((mac.appearance.font_size - 16.0).abs() < f32::EPSILON);
        assert!((mac.appearance.background_opacity - 0.85).abs() < f32::EPSILON);
        assert_eq!(mac.keybinds.split_right, "cmd+d");
        assert!(mac.features.embedded_browser);

        let win = AppConfig::from_toml_str_for_os(raw, TargetOs::Windows).unwrap();
        assert!((win.appearance.font_size - 20.0).abs() < f32::EPSILON);
        assert_eq!(win.keybinds.split_right, "alt+d");

        let linux = AppConfig::from_toml_str_for_os(raw, TargetOs::Linux).unwrap();
        assert!((linux.appearance.font_size - 17.0).abs() < f32::EPSILON);
        assert!((linux.appearance.background_opacity - 0.85).abs() < f32::EPSILON);
        assert!(!linux.features.embedded_browser);

        // WSL は [os.linux.*] の後に [os.wsl.*] が重なる
        let wsl = AppConfig::from_toml_str_for_os(raw, TargetOs::Wsl).unwrap();
        assert!((wsl.appearance.font_size - 17.0).abs() < f32::EPSILON);
        assert!((wsl.appearance.background_opacity - 1.0).abs() < f32::EPSILON);
        assert!(!wsl.features.embedded_browser);
    }

    #[test]
    fn windows_default_shell_is_powershell_and_os_windows_shell_overrides_it() {
        assert_eq!(
            AppConfig::default().shell.windows_default_prog,
            vec!["powershell.exe"]
        );

        let raw = r#"
[os.windows.shell]
windows_default_prog = ["wsl.exe", "--cd", "~"]
"#;
        let win = AppConfig::from_toml_str_for_os(raw, TargetOs::Windows).unwrap();
        assert_eq!(win.shell.windows_default_prog, vec!["wsl.exe", "--cd", "~"]);

        let mac = AppConfig::from_toml_str_for_os(raw, TargetOs::MacOs).unwrap();
        assert_eq!(mac.shell.windows_default_prog, vec!["powershell.exe"]);
    }

    #[test]
    fn include_rejects_unc_paths_and_cycles() {
        for bad in [
            r"\\evil-server\share\a.toml",
            "//evil-server/share/a.toml",
            r"\/evil-server/share/a.toml",
            r"/\evil-server\share\a.toml",
        ] {
            let err = resolve_include_path(Path::new("/tmp"), bad).unwrap_err();
            assert!(err.contains("UNC"), "expected UNC rejection for {bad}");
        }

        // Windows から WSL 上の設定を include するローカル WSL パスは許可する
        for wsl in [
            r"\\wsl.localhost\Ubuntu\home\user\config.conductty",
            r"\\WSL$\Ubuntu\home\user\config.conductty",
            "//wsl.localhost/Ubuntu/home/user/config.conductty",
        ] {
            assert!(
                resolve_include_path(Path::new("/tmp"), wsl).is_ok(),
                "expected WSL UNC path to be allowed: {wsl}"
            );
        }

        let dir = std::env::temp_dir().join("conductty_test_cycle");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let a_path = dir.join("a.toml");
        let b_path = dir.join("b.toml");
        let big_path = dir.join("big.toml");
        std::fs::write(&a_path, "include = \"b.toml\"\n").unwrap();
        std::fs::write(&b_path, "include = \"a.toml\"\n").unwrap();
        std::fs::write(&big_path, vec![b'#'; (MAX_CONFIG_FILE_BYTES as usize) + 16]).unwrap();

        let cycle_err = load_toml_with_include(&a_path, 0).unwrap_err();
        assert!(cycle_err.contains("cyclic"));
        let big_err = load_toml_with_include(&big_path, 0).unwrap_err();
        assert!(big_err.contains("too large"));
        let dir_err = load_toml_with_include(&dir, 0).unwrap_err();
        assert!(dir_err.contains("not a regular file"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn all_theme_presets_resolve_and_update_toml() {
        for preset in THEME_PRESETS {
            let (canonical, _) = resolve_theme_preset(preset).expect("preset should resolve");
            assert_eq!(canonical, *preset);
        }
        assert_eq!(
            resolve_theme_preset("tokyo-night-storm").map(|(n, _)| n),
            Some("Tokyo Night Storm")
        );
        assert_eq!(
            resolve_theme_preset("solarized light").map(|(n, _)| n),
            Some("Solarized Light")
        );
        assert_eq!(
            resolve_theme_preset("gruvbox-material").map(|(n, _)| n),
            Some("Gruvbox Material")
        );
        assert_eq!(
            resolve_theme_preset("cyberpunk").map(|(n, _)| n),
            Some("Cyberpunk")
        );
        assert_eq!(
            resolve_theme_preset("cyberpunk-icy").map(|(n, _)| n),
            Some("Cyberpunk-icy")
        );
        assert_eq!(
            resolve_theme_preset("dopamine").map(|(n, _)| n),
            Some("Dopagaki")
        );
        assert_eq!(
            resolve_theme_preset("chemical").map(|(n, _)| n),
            Some("Chemical Dark")
        );
        assert_eq!(
            resolve_theme_preset("chemical-dark").map(|(n, _)| n),
            Some("Chemical Dark")
        );
        assert_eq!(
            resolve_theme_preset("chemical-light").map(|(n, _)| n),
            Some("Chemical Light")
        );
        assert!(THEME_PRESETS.contains(&"Chemical Dark"));
        assert!(THEME_PRESETS.contains(&"Chemical Light"));

        let raw = "[features]\nright_drawer = true\n\n[appearance]\ntheme = \"TokyoNight Moon\"\nfont_size = 18.0\n";
        let updated = update_theme_in_toml_text(raw, "Dracula");
        assert!(updated.contains("theme = \"Dracula\""));
        assert!(!updated.contains("TokyoNight Moon"));
        assert!(updated.contains("font_size = 18.0"));

        // [[plugins]] 内の theme キーは触らず、[appearance] 側に追記する
        let raw = "[appearance]\nfont_size = 18.0\n\n[[plugins]]\ntheme = \"keep\"\n";
        let updated = update_theme_in_toml_text(raw, "GitHub Light");
        let v: toml::Value = toml::from_str(&updated).expect("valid toml");
        assert_eq!(v["appearance"]["theme"].as_str(), Some("GitHub Light"));
        assert_eq!(v["plugins"][0]["theme"].as_str(), Some("keep"));

        // [appearance] が無ければ新設する
        let updated = update_theme_in_toml_text("[features]\nright_drawer = true\n", "Dracula");
        let v: toml::Value = toml::from_str(&updated).expect("valid toml");
        assert_eq!(v["appearance"]["theme"].as_str(), Some("Dracula"));
        assert_eq!(v["features"]["right_drawer"].as_bool(), Some(true));
    }

    #[test]
    fn include_array_glob_and_plugin_id_merge() {
        let dir = std::env::temp_dir().join("conductty_test_include_glob_plugins");
        let _ = std::fs::remove_dir_all(&dir);
        let plugins_dir = dir.join("plugins");
        std::fs::create_dir_all(&plugins_dir).unwrap();

        std::fs::write(dir.join("base.toml"), "[appearance]\nfont_size = 15.0\n").unwrap();
        std::fs::write(
            plugins_dir.join("01_github.toml"),
            r#"[[plugins]]
id = "github"
name = "GitHub"
category = "tasks"
command = "conductty-plugin-github"
enabled = true

[plugins.config]
limit = 15
"#,
        )
        .unwrap();
        std::fs::write(
            plugins_dir.join("02_docs.toml"),
            r#"[[plugins]]
id = "docs"
name = "Docs"
category = "docs"
command = "conductty-plugin-docs"
enabled = true

[plugins.config]
limit = 30
default_dir = "~/notes"

[[plugins]]
id = "slack"
name = "Slack"
category = "chat"
command = "conductty-plugin-slack"
enabled = true
"#,
        )
        .unwrap();

        let entry = dir.join("config.conductty");
        std::fs::write(
            &entry,
            r#"include = ["base.toml", "plugins/*.toml", "missing/*.toml"]

[[plugins]]
id = "github"
enabled = false

[plugins.config]
limit = 25

[os.windows]
[[os.windows.plugins]]
id = "slack"
enabled = false
"#,
        )
        .unwrap();

        let val = load_toml_with_include_for_os(&entry, 0, TargetOs::Windows).unwrap();
        let cfg: AppConfig = val.try_into().unwrap();
        assert_eq!(cfg.appearance.font_size, 15.0);
        assert_eq!(cfg.plugins.len(), 3);

        let github = cfg.plugins.iter().find(|p| p.id == "github").unwrap();
        assert!(!github.enabled);
        assert_eq!(github.command, "conductty-plugin-github");
        assert_eq!(
            github.config.get("limit").and_then(|v| v.as_integer()),
            Some(25)
        );

        let docs = cfg.plugins.iter().find(|p| p.id == "docs").unwrap();
        assert!(docs.enabled);
        assert_eq!(
            docs.config.get("default_dir").and_then(|v| v.as_str()),
            Some("~/notes")
        );

        let slack = cfg.plugins.iter().find(|p| p.id == "slack").unwrap();
        assert!(!slack.enabled);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn floating_terminal_position_parses_all_variants() {
        let def = AppConfig::default();
        assert_eq!(
            def.features.floating_terminal_position,
            FloatingTerminalPosition::Left
        );
        assert_eq!(
            def.features.quick_terminal_position,
            FloatingTerminalPosition::Top
        );
        for (raw, expected) in [
            ("center", FloatingTerminalPosition::Center),
            ("top", FloatingTerminalPosition::Top),
            ("bottom", FloatingTerminalPosition::Bottom),
            ("left", FloatingTerminalPosition::Left),
            ("right", FloatingTerminalPosition::Right),
        ] {
            let toml_str = format!(
                "[features]\nfloating_terminal_position = \"{raw}\"\nquick_terminal_position = \"{raw}\"\n"
            );
            let cfg: AppConfig = toml::from_str(&toml_str).unwrap();
            assert_eq!(cfg.features.floating_terminal_position, expected);
            assert_eq!(cfg.features.quick_terminal_position, expected);
        }
    }

    #[test]
    fn features_ui_toggles_default_true_and_can_be_disabled() {
        let def = AppConfig::default();
        assert!(def.features.titlebar_tabs);
        assert!(def.features.titlebar_status_badges);
        assert!(def.features.tab_agent_badges);

        let raw = r#"
[features]
titlebar_tabs = false
titlebar_status_badges = false
tab_agent_badges = false
"#;
        let cfg: AppConfig = toml::from_str(raw).unwrap();
        assert!(!cfg.features.titlebar_tabs);
        assert!(!cfg.features.titlebar_status_badges);
        assert!(!cfg.features.tab_agent_badges);
    }

    #[test]
    fn resilient_load_keeps_valid_fields_when_single_field_is_invalid() {
        let raw = r#"
[features]
multiplexer_mode = true
floating_terminal_position = "wright"

[appearance]
font_size = 20.0
theme = "Tokyo Night"
"#;
        let val: toml::Value = toml::from_str(raw).unwrap();
        let (cfg, warnings) = AppConfig::from_toml_value_resilient(val);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("features.floating_terminal_position"));
        assert!(cfg.features.multiplexer_mode);
        assert_eq!(
            cfg.features.floating_terminal_position,
            FloatingTerminalPosition::default()
        );
        assert_eq!(cfg.appearance.font_size, 20.0);
        assert_eq!(cfg.appearance.theme, "Tokyo Night");
    }

    #[test]
    fn resilient_load_skips_invalid_plugin_entry_while_keeping_valid_plugins() {
        let raw = r#"
[appearance]
font_size = 19.0

[[plugins]]
id = "github"
name = "GitHub"
category = "tasks"
command = "conductty-plugin-github"
enabled = true

[[plugins]]
id = "broken"
name = "Broken"
category = "tasks"
command = "conductty-plugin-broken"
surface = "bogus_surface"
"#;
        let val: toml::Value = toml::from_str(raw).unwrap();
        let (cfg, warnings) = AppConfig::from_toml_value_resilient(val);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("plugins[1]"));
        assert_eq!(cfg.appearance.font_size, 19.0);
        assert_eq!(cfg.plugins.len(), 1);
        assert_eq!(cfg.plugins[0].id, "github");
    }

    #[test]
    fn url_open_target_defaults_to_floating_and_parses_all_variants() {
        let def = AppConfig::default();
        assert_eq!(def.features.url_open_target, UrlOpenTarget::Floating);
        assert_eq!(
            def.features.floating_browser_position,
            FloatingTerminalPosition::Center
        );
        assert_eq!(def.keybinds.floating_browser, "double+alt");

        for (raw, expected) in [
            ("floating", UrlOpenTarget::Floating),
            ("drawer", UrlOpenTarget::Drawer),
            ("external", UrlOpenTarget::External),
        ] {
            let toml_str = format!("[features]\nurl_open_target = \"{raw}\"\n");
            let cfg: AppConfig = toml::from_str(&toml_str).unwrap();
            assert_eq!(cfg.features.url_open_target, expected);
        }

        for (raw, expected) in [
            ("center", FloatingTerminalPosition::Center),
            ("top", FloatingTerminalPosition::Top),
            ("bottom", FloatingTerminalPosition::Bottom),
            ("left", FloatingTerminalPosition::Left),
            ("right", FloatingTerminalPosition::Right),
        ] {
            let toml_str = format!("[features]\nfloating_browser_position = \"{raw}\"\n");
            let cfg: AppConfig = toml::from_str(&toml_str).unwrap();
            assert_eq!(cfg.features.floating_browser_position, expected);
        }
    }

    #[test]
    fn osc52_write_defaults_to_focused_and_parses_variants() {
        assert_eq!(
            AppConfig::default().features.osc52_write,
            Osc52Write::Focused
        );
        for (raw, expected, focused, background) in [
            ("allow", Osc52Write::Allow, true, true),
            ("focused", Osc52Write::Focused, true, false),
            ("deny", Osc52Write::Deny, false, false),
        ] {
            let cfg: AppConfig =
                toml::from_str(&format!("[features]\nosc52_write = \"{raw}\"\n")).unwrap();
            assert_eq!(cfg.features.osc52_write, expected);
            assert_eq!(
                (expected.allows(true), expected.allows(false)),
                (focused, background)
            );
        }
    }

    #[test]
    fn resilient_load_warns_and_falls_back_on_invalid_url_open_target() {
        let raw = r#"
[features]
url_open_target = "invalid_target"
"#;
        let val: toml::Value = toml::from_str(raw).unwrap();
        let (cfg, warnings) = AppConfig::from_toml_value_resilient(val);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("features.url_open_target"));
        assert_eq!(cfg.features.url_open_target, UrlOpenTarget::Floating);
    }
}
