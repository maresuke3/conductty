use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;

use serde::{Deserialize, Serialize};
use vte::{Params, Parser, Perform};

pub use crate::cell::{
    Cell, Color, ColorOverrides, CursorStyle, DEFAULT_PALETTE, Rgb, Semantic, Underline,
};
use crate::config::ResolvedTheme;
use crate::kitty::{KittySegment, KittyState};
use crate::osc::OscAgentState;
use crate::url::HoveredLink;

const MAX_SCROLLBACK: usize = 2000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GridSnapshot {
    pub cols: usize,
    pub rows: usize,
    pub cursor_col: usize,
    pub cursor_row: usize,
    pub cursor_visible: bool,
    pub bracketed_paste: bool,
    #[serde(default)]
    pub modes: TerminalModes,
    #[serde(default)]
    pub synchronized_output: bool,
    #[serde(default)]
    pub generation: u64,
    pub cells: Vec<Cell>,
    /// 行ごとに、次の行へ自動折り返しで続いているか（選択コピーで改行を入れない）
    #[serde(default)]
    pub row_wrapped: Vec<bool>,
    #[serde(default)]
    pub color_overrides: ColorOverrides,
    /// OSC 0 / 2 のタイトル
    #[serde(default)]
    pub title: Option<String>,
    /// OSC 7 で知らされたカレントディレクトリ
    #[serde(default)]
    pub cwd: Option<String>,
    /// 画面に出ているセルが指す OSC 8 のリンク（cells の link はこの番号）
    #[serde(default)]
    pub links: Vec<String>,
    /// 画面に出ているセルが指す結合文字列（cells の grapheme_id は 1 始まりの番号）
    #[serde(default)]
    pub graphemes: Vec<String>,
    /// OSC 52 でクリップボードに書くよう頼まれた最後の文字列と、その通し番号
    #[serde(default)]
    pub clipboard_write: Option<(u64, String)>,
    /// ベル (BEL) が鳴った回数
    #[serde(default)]
    pub bell_seq: u64,
    /// OSC 9 / 777 で頼まれた最後の通知（通し番号、タイトル、本文）
    #[serde(default)]
    pub notification: Option<(u64, String, String)>,
    /// OSC 133 で最後に終わったコマンド（通し番号、終了コード、C から D までの時間）
    #[serde(default)]
    pub command_finished: Option<(u64, Option<i32>, Duration)>,
    /// OSC 7501 (Program Status Protocol) で通知されたエージェント状態
    #[serde(default)]
    pub agent_status: Option<OscAgentState>,
    /// PTY で動くシェルの PID（エージェント検出のプロセスツリー走査の根）
    #[serde(default)]
    pub shell_pid: Option<u32>,
}

impl GridSnapshot {
    /// セルが結合文字等を含む場合はその文字列、単一文字の場合は `None` を返す。
    pub fn cell_grapheme(&self, cell: &Cell) -> Option<&str> {
        if cell.grapheme_id == 0 {
            None
        } else {
            self.graphemes
                .get(cell.grapheme_id as usize - 1)
                .map(String::as_str)
        }
    }

    /// スナップショットの選択範囲 `(start_col, start_row)..=(end_col, end_row)` の文字列を抽出する。
    pub fn extract_text(&self, a: (usize, usize), b: (usize, usize)) -> String {
        extract_text_with(
            self.cols,
            self.rows,
            a,
            b,
            |col, row| self.cells.get(row * self.cols + col),
            |row| self.row_wrapped.get(row).copied().unwrap_or(false),
            |cell| self.cell_grapheme(cell),
        )
    }

    /// 指定 `(col, row)` にあるリンク（OSC 8 優先 + プレーンテキスト URL）を返す。
    pub fn link_at(&self, col: usize, row: usize) -> Option<HoveredLink> {
        if row >= self.rows {
            return None;
        }
        crate::url::link_at_in_row(
            self.cols,
            row,
            col,
            |c| self.cells.get(row * self.cols + c),
            &self.links,
        )
    }
}

/// 自動折り返しの行の右端が、次の行の頭の全角文字が入りきらずに空いた 1 列か
/// shortcut: 空白をちょうど右端に書いた直後に全角文字が続くと、その空白も詰めてしまう。
///           問題になったら Ghostty の spacer_head のように空き列をセルで区別する
fn is_wide_wrap_pad<'a>(
    cols: usize,
    row: usize,
    cell_at: impl Fn(usize, usize) -> Option<&'a Cell>,
) -> bool {
    cols >= 2
        && cell_at(cols - 1, row).is_some_and(|c| *c == Cell::default())
        && cell_at(1, row + 1).is_some_and(|c| c.ch == '\0')
}

fn extract_text_with<'a, F, W, G>(
    cols: usize,
    rows: usize,
    a: (usize, usize),
    b: (usize, usize),
    cell_at: F,
    wrapped_at: W,
    grapheme_at: G,
) -> String
where
    F: Fn(usize, usize) -> Option<&'a Cell>,
    W: Fn(usize) -> bool,
    G: Fn(&Cell) -> Option<&'a str>,
{
    let ((sc, sr), (ec, er)) = if (a.1, a.0) <= (b.1, b.0) {
        (a, b)
    } else {
        (b, a)
    };
    let er = er.min(rows.saturating_sub(1));
    let mut text = String::new();
    for row in sr..=er {
        // 次の行へ折り返しで続く行は、改行を入れず末尾の空白も残す
        let wrapped = row < er && wrapped_at(row);
        let c_start = if row == sr { sc } else { 0 };
        let mut c_end = if row == er {
            ec.min(cols.saturating_sub(1))
        } else {
            cols.saturating_sub(1)
        };
        if wrapped && is_wide_wrap_pad(cols, row, &cell_at) {
            c_end = c_end.saturating_sub(1);
        }
        let mut line = String::new();
        for col in c_start..=c_end {
            if let Some(cell) = cell_at(col, row)
                && cell.ch != '\0'
            {
                if let Some(g) = grapheme_at(cell) {
                    line.push_str(g);
                } else {
                    line.push(cell.ch);
                }
            }
        }
        if wrapped {
            text.push_str(&line);
        } else {
            text.push_str(line.trim_end());
            if row < er {
                text.push('\n');
            }
        }
    }
    text
}

/// マウスの報告の範囲 (CSI ?9 / ?1000 / ?1002 / ?1003 h)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum MouseTracking {
    #[default]
    Off,
    /// ボタンを押したときだけ（修飾キーなし）
    X10,
    /// 押したときと離したとき
    Normal,
    /// それに加えて、ボタンを押したまま動かしたとき
    ButtonEvent,
    /// それに加えて、ボタンを押していなくても動かしたとき
    AnyEvent,
}

/// アプリが CSI ? h / l で切り替える、キー・マウスの送り方のモード
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TerminalModes {
    /// カーソルキーのアプリケーションモード (?1)。矢印・Home・End を SS3 で送る
    pub app_cursor_keys: bool,
    pub mouse_tracking: MouseTracking,
    /// マウスの報告を SGR の形（CSI < b ; x ; y M）で送る (?1006)
    pub mouse_sgr: bool,
    /// フォーカスの出入りを CSI I / CSI O で知らせる (?1004)
    pub focus_events: bool,
    /// 代替画面でマウスの報告がオフのとき、ホイールを矢印キーとして送る (?1007。Ghostty と同じく既定でオン)
    pub alt_scroll: bool,
    /// 代替画面 (?1049) を使っているか
    pub alt_screen: bool,
    /// アプリが DECSCUSR (CSI Ps SP q) で決めたカーソルの形。None なら設定の形
    pub cursor_style: Option<CursorStyle>,
    /// アプリが決めたカーソルの点滅（DECSCUSR / ?12）。None なら設定に従う
    pub cursor_blink: Option<bool>,
    /// キティのキーボードプロトコルのフラグ（今の画面のスタックのいちばん上）
    pub kitty_keyboard: u8,
}

impl Default for TerminalModes {
    fn default() -> Self {
        Self {
            app_cursor_keys: false,
            mouse_tracking: MouseTracking::Off,
            mouse_sgr: false,
            focus_events: false,
            alt_scroll: true,
            alt_screen: false,
            cursor_style: None,
            cursor_blink: None,
            kitty_keyboard: 0,
        }
    }
}

/// SGR 38 / 48 / 58 の色を読み、使った引数のぶん i を進める
/// `38;5;N` `38;2;R;G;B`（; 区切り）と `38:5:N` `38:2:R:G:B` `38:2::R:G:B`（: 区切り）を受け付ける
fn parse_sgr_color(params: &[&[u16]], i: &mut usize) -> Option<Color> {
    let rgb = |v: &[u16]| {
        Color::Rgb(Rgb {
            r: v[0] as u8,
            g: v[1] as u8,
            b: v[2] as u8,
        })
    };
    let p = params[*i];
    if p.len() > 1 {
        return match (p[1], p.len()) {
            (5, 3..) => Some(Color::Indexed(p[2] as u8)),
            // 色空間の ID が入る形（38:2::R:G:B）と入らない形（38:2:R:G:B）
            (2, 6..) => Some(rgb(&p[3..6])),
            (2, 5) => Some(rgb(&p[2..5])),
            _ => None,
        };
    }
    let next = |n: usize| params.get(*i + n).map(|v| v[0]);
    match next(1)? {
        5 => {
            let index = next(2)?;
            *i += 2;
            Some(Color::Indexed(index as u8))
        }
        2 => {
            let (r, g, b) = (next(2)?, next(3)?, next(4)?);
            *i += 4;
            Some(rgb(&[r, g, b]))
        }
        _ => None,
    }
}

/// G0 / G1 に割り当てる文字セット
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Charset {
    Ascii,
    /// DEC の罫線・記号 (ESC ( 0)
    DecSpecial,
    /// イギリス (ESC ( A)。# が £ になる
    British,
}

impl Charset {
    fn from_final(byte: u8) -> Self {
        match byte {
            b'0' => Charset::DecSpecial,
            b'A' => Charset::British,
            _ => Charset::Ascii,
        }
    }

    fn map(self, c: char) -> char {
        match (self, c) {
            (Charset::British, '#') => '£',
            (Charset::DecSpecial, '_'..='~') => {
                const TABLE: [char; 32] = [
                    ' ', '◆', '▒', '␉', '␌', '␍', '␊', '°', '±', '␤', '␋', '┘', '┐', '┌', '└', '┼',
                    '⎺', '⎻', '─', '⎼', '⎽', '├', '┤', '┴', '┬', '│', '≤', '≥', 'π', '≠', '£', '·',
                ];
                TABLE[c as usize - '_' as usize]
            }
            _ => c,
        }
    }
}

const MAX_TITLE_CHARS: usize = 1024;
const MAX_NOTIFICATION_TITLE_CHARS: usize = 256;
const MAX_NOTIFICATION_BODY_CHARS: usize = 1024;
const MAX_LINKS: usize = 4096;
/// OSC 8 の URI 1 つの長さの上限
const MAX_LINK_URI_BYTES: usize = 8 * 1024;
/// OSC 7 の URI の長さの上限
const MAX_CWD_BYTES: usize = 4096;
/// 1 つのセルに付ける結合文字などを含めた文字数の上限。超えた分は捨てる
const MAX_GRAPHEME_CHARS: usize = 32;
/// 結合文字列の表の大きさの上限
const MAX_GRAPHEMES: usize = 16 * 1024;
/// 表が満杯のとき、詰め直す（全セルを見る）のはこの回数の追加ごとに 1 度まで
const TABLE_GC_INTERVAL: usize = 1024;
/// OSC 52 で受け取る base64 の上限（元のデータで約 6MB）
const MAX_CLIPBOARD_BASE64_BYTES: usize = 8 * 1024 * 1024;

/// OSC 7 の `file://ホスト/パス` からパスを取り出す（%XX は戻す）。
/// ホストが空・localhost・このマシン（`local_host`、短い名前とも比べる）のときだけ受け付け、ssh 先などのパスは使わない
fn parse_osc7_path(uri: &str, local_host: Option<&str>) -> Option<String> {
    if uri.len() > MAX_CWD_BYTES {
        return None;
    }
    let rest = uri.strip_prefix("file://")?;
    let slash = rest.find('/')?;
    let host = &rest[..slash];
    let short = |h: &str| h.split('.').next().unwrap_or_default().to_string();
    let is_local = host.is_empty()
        || host.eq_ignore_ascii_case("localhost")
        || local_host.is_some_and(|l| {
            host.eq_ignore_ascii_case(l)
                || host.eq_ignore_ascii_case(&short(l))
                || short(host).eq_ignore_ascii_case(l)
        });
    if !is_local {
        return None;
    }
    let path = &rest[slash..];
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes
            .get(i + 1..i + 3)
            .and_then(|h| std::str::from_utf8(h).ok());
        match (bytes[i], hex.and_then(|h| u8::from_str_radix(h, 16).ok())) {
            (b'%', Some(b)) => {
                out.push(b);
                i += 3;
            }
            (b, _) => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

/// 8 列ごとのタブの位置
fn default_tab_stops(cols: usize) -> Vec<bool> {
    (0..cols).map(|c| c > 0 && c % 8 == 0).collect()
}

fn parse_number<T: std::str::FromStr>(bytes: &[u8]) -> Option<T> {
    std::str::from_utf8(bytes).ok()?.parse().ok()
}

/// OSC の色の指定を読む。`rgb:R/G/B`（各 1〜4 桁、桁数に合わせて拡大する）と
/// `#RGB` / `#RRGGBB` / `#RRRGGGBBB` / `#RRRRGGGGBBBB`（上位の桁を使う。XParseColor と同じ）
/// shortcut: X11 の色名（red など）は読まない。色名で指定するアプリが出てきたら対応する
pub fn parse_color_spec(spec: &[u8]) -> Option<[u8; 3]> {
    let spec = std::str::from_utf8(spec).ok()?;
    if let Some(rest) = spec.strip_prefix("rgb:") {
        let mut parts = rest.split('/');
        let mut color = [0u8; 3];
        for c in &mut color {
            let part = parts.next()?;
            if part.is_empty() || part.len() > 4 {
                return None;
            }
            let max = (1u32 << (4 * part.len())) - 1;
            *c = (u32::from_str_radix(part, 16).ok()? * 255 / max) as u8;
        }
        return parts.next().is_none().then_some(color);
    }
    let hex = spec.strip_prefix('#')?;
    if hex.is_empty() || hex.len() % 3 != 0 || hex.len() > 12 {
        return None;
    }
    let n = hex.len() / 3;
    let mut color = [0u8; 3];
    for (i, c) in color.iter_mut().enumerate() {
        let v = u32::from_str_radix(&hex[i * n..(i + 1) * n], 16).ok()?;
        // 上位 8 ビットを取る。1 桁のときは左へずらす（#f00 は #f00000）
        *c = if n == 1 {
            (v << 4) as u8
        } else {
            (v >> (4 * (n - 2))) as u8
        };
    }
    Some(color)
}

/// xterm と同じ `rgb:rrrr/gggg/bbbb` の形にする
fn rgb_spec([r, g, b]: [u8; 3]) -> String {
    format!(
        "rgb:{:04x}/{:04x}/{:04x}",
        r as u16 * 257,
        g as u16 * 257,
        b as u16 * 257
    )
}

/// 副作用ゼロの端末グリッド状態マシン。
/// VT バイト列を `feed_bytes` で食わせると、セル配列・スクロールバック・カーソル位置を更新する。
pub struct TerminalGrid {
    pub cols: usize,
    pub rows: usize,
    pub cursor_col: usize,
    pub cursor_row: usize,
    pub cursor_visible: bool,
    pub bracketed_paste: bool,
    pub modes: TerminalModes,
    pub synchronized_output: bool,
    pub generation: u64,
    pub cells: Vec<Cell>,
    /// 画面の行ごとに、次の行へ自動折り返しで続いているか
    pub row_wrapped: Vec<bool>,
    /// 履歴の行と、その行が次の行へ自動折り返しで続いているか
    pub scrollback: VecDeque<(Vec<Cell>, bool)>,
    pub scroll_offset: usize,
    pub pending_replies: Vec<Vec<u8>>,
    pub kitty: KittyState,
    pub color_overrides: ColorOverrides,
    /// OSC の問い合わせに答えるためのテーマ。描画するテーマと同じものを set_theme で渡す
    theme: ResolvedTheme,
    pub title: Option<String>,
    pub cwd: Option<String>,
    /// OSC 8 のリンクの URI（セルの link はこの番号）と、同じ URI を探すための表
    pub links: Vec<String>,
    link_ids: HashMap<String, u32>,
    /// 結合文字・異体字セレクタ・ZWJ 等を含むセルの拡張文字列（1 始まり、grapheme_id - 1）
    pub graphemes: Vec<String>,
    grapheme_ids: HashMap<String, u32>,
    /// 前にリンク・結合文字列の表を詰め直してから、表に入れようとした回数
    table_inserts_since_gc: usize,
    last_cell_pos: Option<(usize, usize)>,
    /// OSC 52 でクリップボードに書くよう頼まれた最後の文字列と、その通し番号
    pub clipboard_write: Option<(u64, String)>,
    clipboard_seq: u64,
    /// ベル (BEL) が鳴った回数
    pub bell_seq: u64,
    /// OSC 9 / 777 で頼まれた最後の通知（通し番号、タイトル、本文）
    pub notification: Option<(u64, String, String)>,
    /// OSC 133 で最後に終わったコマンド（通し番号、終了コード、C から D までの時間）
    pub command_finished: Option<(u64, Option<i32>, Duration)>,
    /// OSC 7501 (Program Status Protocol) で通知されたエージェント状態
    pub agent_status: Option<OscAgentState>,
    /// PTY で動くシェルの PID（ペイン生成時に設定する）
    pub shell_pid: Option<u32>,
    /// OSC 133 ; C でコマンドが動き出した時刻
    command_started: Option<Instant>,
    /// いま処理しているバイト列を受け取った時刻。`feed_bytes_at` が入れ、OSC 133 の時間計測はこれだけを使う
    fed_at: Option<Instant>,
    /// これから書く文字の色と属性（SGR で変わる）。ch は使わない
    pen: Cell,
    pending_wrap: bool,
    /// 右端で次の行に折り返す (?7)
    autowrap: bool,
    /// カーソルの位置をスクロール範囲の中で数える (?6)
    origin_mode: bool,
    /// 書くときに右の文字をずらして挿入する (CSI 4 h)
    insert_mode: bool,
    /// 列ごとのタブの止まる位置
    tab_stops: Vec<bool>,
    /// CSI b（直前の文字を繰り返す）のために覚えておく、最後に書いた文字
    last_printed: Option<char>,
    /// キティのキーボードプロトコルのフラグのスタック。メインの画面と代替画面で別に持つ
    kitty_keyboard: [Vec<u8>; 2],
    scroll_top: usize,
    scroll_bottom: usize,
    saved_cursor: (usize, usize),
    /// G0 / G1 に割り当てた文字セット (ESC ( F / ESC ) F)
    charsets: [Charset; 2],
    /// 使っている文字セット。0 = G0（SI）、1 = G1（SO）
    active_charset: usize,
    /// 代替画面にいる間、退避したメインの画面（セル・行の折り返し・カーソル）
    alt_screen: Option<(Vec<Cell>, Vec<bool>, usize, usize)>,
    parser: Parser,
}

impl TerminalGrid {
    pub fn new(cols: usize, rows: usize) -> Self {
        let cols = cols.max(1);
        let rows = rows.max(1);
        Self {
            cols,
            rows,
            cursor_col: 0,
            cursor_row: 0,
            cursor_visible: true,
            bracketed_paste: false,
            modes: TerminalModes::default(),
            synchronized_output: false,
            generation: 0,
            cells: vec![Cell::default(); cols * rows],
            row_wrapped: vec![false; rows],
            scrollback: VecDeque::new(),
            scroll_offset: 0,
            pending_replies: Vec::new(),
            kitty: KittyState::new(),
            color_overrides: ColorOverrides::default(),
            theme: ResolvedTheme::default(),
            title: None,
            cwd: None,
            links: Vec::new(),
            link_ids: HashMap::new(),
            graphemes: Vec::new(),
            grapheme_ids: HashMap::new(),
            table_inserts_since_gc: 0,
            last_cell_pos: None,
            clipboard_write: None,
            clipboard_seq: 0,
            bell_seq: 0,
            notification: None,
            command_finished: None,
            agent_status: None,
            shell_pid: None,
            command_started: None,
            fed_at: None,
            pen: Cell::default(),
            pending_wrap: false,
            autowrap: true,
            origin_mode: false,
            insert_mode: false,
            tab_stops: default_tab_stops(cols),
            last_printed: None,
            kitty_keyboard: [Vec::new(), Vec::new()],
            scroll_top: 0,
            scroll_bottom: rows - 1,
            saved_cursor: (0, 0),
            charsets: [Charset::Ascii; 2],
            active_charset: 0,
            alt_screen: None,
            parser: Parser::new(),
        }
    }

    /// 時刻を取る唯一の境界。状態遷移そのものは `feed_bytes_at` に任せる
    pub fn feed_bytes(&mut self, bytes: &[u8]) {
        self.feed_bytes_at(bytes, Instant::now());
    }

    /// `now` をバイト列を受け取った時刻として処理する（時計を読まない純粋な状態遷移）
    pub fn feed_bytes_at(&mut self, bytes: &[u8], now: Instant) {
        self.fed_at = Some(now);
        let mut replies = Vec::new();
        let segments = self.kitty.split_stream(bytes);
        let mut parser = std::mem::replace(&mut self.parser, Parser::new());

        for seg in segments {
            match seg {
                KittySegment::Normal(normal_bytes) => {
                    parser.advance(self, &normal_bytes);
                }
                KittySegment::Command(cmd) => {
                    self.kitty.handle_kitty_command(
                        &cmd,
                        self.cursor_col,
                        self.cursor_row,
                        &mut replies,
                    );
                }
                KittySegment::ITerm(cmd) => {
                    self.kitty
                        .handle_iterm_command(&cmd, self.cursor_col, self.cursor_row);
                }
            }
        }
        self.parser = parser;

        const MAX_PENDING_REPLIES: usize = 256;
        if !replies.is_empty() {
            self.pending_replies.extend(replies);
            if self.pending_replies.len() > MAX_PENDING_REPLIES {
                let excess = self.pending_replies.len() - MAX_PENDING_REPLIES;
                self.pending_replies.drain(..excess);
            }
        }
        if !bytes.is_empty() {
            self.generation = self.generation.wrapping_add(1);
        }
    }

    /// `conductty agent-report` 等で直接報告されたエージェント状態を OSC 7501 と同じ枠に入れる（OSC 133;A で消える）
    pub fn set_agent_status(&mut self, status: Option<OscAgentState>) {
        self.agent_status = status.map(OscAgentState::capped);
        self.generation = self.generation.wrapping_add(1);
    }

    /// `ASK` 状態のペインへ Enter 入力が送られたとき、ユーザーが応答したとみなして `Running` に戻す。
    /// 状態が変わったときだけ `true` を返し、再判定のため `generation` を進める
    pub fn on_pty_input(&mut self, bytes: &[u8]) -> bool {
        let Some(ref mut st) = self.agent_status else {
            return false;
        };
        if st.status != crate::agent::AgentStatus::Ask || !crate::agent::input_contains_enter(bytes)
        {
            return false;
        }
        st.status = crate::agent::AgentStatus::Running;
        st.message = None;
        self.generation = self.generation.wrapping_add(1);
        true
    }

    pub fn take_replies(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.pending_replies)
    }

    pub fn snapshot(&self) -> GridSnapshot {
        let mut cells = Vec::with_capacity(self.cols * self.rows);
        // NOTE: server から毎回送るため、リンクは画面に出ているセルが指すものだけを番号を振り直して入れる
        let mut links = Vec::new();
        let mut renumber = HashMap::new();
        let mut graphemes = Vec::new();
        let mut renumber_graphemes = HashMap::new();
        for row in 0..self.rows {
            for col in 0..self.cols {
                let mut cell = self.visible_cell(col, row).copied().unwrap_or_default();
                if let Some(id) = cell.link {
                    cell.link = self.links.get(id as usize).map(|uri| {
                        *renumber.entry(id).or_insert_with(|| {
                            links.push(uri.clone());
                            links.len() as u32 - 1
                        })
                    });
                }
                if cell.grapheme_id > 0 {
                    cell.grapheme_id = self
                        .graphemes
                        .get(cell.grapheme_id as usize - 1)
                        .map(|g| {
                            *renumber_graphemes
                                .entry(cell.grapheme_id)
                                .or_insert_with(|| {
                                    graphemes.push(g.clone());
                                    graphemes.len() as u32
                                })
                        })
                        .unwrap_or(0);
                }
                cells.push(cell);
            }
        }
        GridSnapshot {
            cols: self.cols,
            rows: self.rows,
            cursor_col: self.cursor_col,
            cursor_row: self.cursor_row,
            cursor_visible: self.cursor_visible,
            bracketed_paste: self.bracketed_paste,
            modes: self.modes,
            synchronized_output: self.synchronized_output,
            generation: self.generation,
            cells,
            row_wrapped: (0..self.rows)
                .map(|r| self.visible_row_wrapped(r))
                .collect(),
            color_overrides: self.color_overrides.clone(),
            title: self.title.clone(),
            cwd: self.cwd.clone(),
            links,
            graphemes,
            clipboard_write: self.clipboard_write.clone(),
            bell_seq: self.bell_seq,
            notification: self.notification.clone(),
            command_finished: self.command_finished,
            agent_status: self.agent_status.clone(),
            shell_pid: self.shell_pid,
        }
    }

    pub fn set_theme(&mut self, theme: &ResolvedTheme) {
        self.theme = *theme;
    }

    fn push_reply(&mut self, reply: Vec<u8>) {
        const MAX_PENDING_REPLIES: usize = 256;
        self.pending_replies.push(reply);
        if self.pending_replies.len() > MAX_PENDING_REPLIES {
            let excess = self.pending_replies.len() - MAX_PENDING_REPLIES;
            self.pending_replies.drain(..excess);
        }
    }

    /// OSC 4 / 104 / 10〜12 / 110〜112（パレットと前景・背景・カーソルの色の変更・問い合わせ・リセット）
    fn handle_color_osc(&mut self, params: &[&[u8]], bell_terminated: bool) {
        let Some(code) = params.first().and_then(|p| parse_number::<u16>(p)) else {
            return;
        };
        // 問い合わせには、問い合わせと同じ終端（BEL か ST）で返す
        let st = if bell_terminated { "\x07" } else { "\x1b\\" };
        let args = &params[1..];
        match code {
            // OSC 4 ; 番号 ; 色 [; 番号 ; 色 ...]。色が ? なら今の色を返す
            4 => {
                for pair in args.chunks(2) {
                    let [index, spec] = pair else { break };
                    let Some(i) = parse_number::<u8>(index) else {
                        continue;
                    };
                    if *spec == b"?" {
                        let color = self.current_theme().palette[i as usize];
                        let reply = format!("\x1b]4;{i};{}{st}", rgb_spec(color));
                        self.push_reply(reply.into_bytes());
                    } else if let Some(color) = parse_color_spec(spec) {
                        self.color_overrides.palette.insert(i, color);
                    }
                }
            }
            104 if args.iter().all(|a| a.is_empty()) => self.color_overrides.palette.clear(),
            104 => {
                for i in args.iter().filter_map(|a| parse_number::<u8>(a)) {
                    self.color_overrides.palette.remove(&i);
                }
            }
            // OSC 10 ; 色 ; 色 ... は 10, 11, 12 の順に続けて指定できる
            10..=12 => {
                for (code, spec) in (code..=12).zip(args) {
                    if *spec == b"?" {
                        let theme = self.current_theme();
                        let color = match code {
                            10 => theme.fg,
                            11 => theme.bg,
                            _ => theme.cursor,
                        };
                        let reply = format!("\x1b]{code};{}{st}", rgb_spec(color));
                        self.push_reply(reply.into_bytes());
                    } else if let Some(color) = parse_color_spec(spec) {
                        *self.dynamic_color(code) = Some(color);
                    }
                }
            }
            110..=112 => *self.dynamic_color(code - 100) = None,
            _ => {}
        }
    }

    fn dynamic_color(&mut self, code: u16) -> &mut Option<[u8; 3]> {
        match code {
            10 => &mut self.color_overrides.fg,
            11 => &mut self.color_overrides.bg,
            _ => &mut self.color_overrides.cursor,
        }
    }

    /// DECRQM に答えるモードの状態。set_private_mode で切り替えられるモードと同じものを並べる
    fn private_mode_state(&self, mode: u16) -> Option<bool> {
        let tracking = self.modes.mouse_tracking;
        Some(match mode {
            1 => self.modes.app_cursor_keys,
            9 => tracking == MouseTracking::X10,
            1000 => tracking == MouseTracking::Normal,
            1002 => tracking == MouseTracking::ButtonEvent,
            1003 => tracking == MouseTracking::AnyEvent,
            25 => self.cursor_visible,
            1004 => self.modes.focus_events,
            1006 => self.modes.mouse_sgr,
            1007 => self.modes.alt_scroll,
            6 => self.origin_mode,
            7 => self.autowrap,
            47 | 1047 | 1049 => self.modes.alt_screen,
            2004 => self.bracketed_paste,
            2026 => self.synchronized_output,
            _ => return None,
        })
    }

    fn set_private_mode(&mut self, mode: u16, on: bool) {
        match mode {
            1 => self.modes.app_cursor_keys = on,
            // カーソルの点滅 (AT&T 610)
            12 => self.modes.cursor_blink = Some(on),
            9 | 1000 | 1002 | 1003 => {
                self.modes.mouse_tracking = match (on, mode) {
                    (false, _) => MouseTracking::Off,
                    (true, 9) => MouseTracking::X10,
                    (true, 1000) => MouseTracking::Normal,
                    (true, 1002) => MouseTracking::ButtonEvent,
                    (true, _) => MouseTracking::AnyEvent,
                }
            }
            25 => self.cursor_visible = on,
            1004 => self.modes.focus_events = on,
            1006 => self.modes.mouse_sgr = on,
            1007 => self.modes.alt_scroll = on,
            6 => {
                self.origin_mode = on;
                self.cursor_col = 0;
                self.cursor_row = self.origin_row(0);
                self.pending_wrap = false;
            }
            7 => self.autowrap = on,
            // 代替画面。1049 は入る前のカーソルを覚えて戻し、47 / 1047 はカーソルを動かさない
            47 | 1047 | 1049 if on => {
                if self.alt_screen.is_none() {
                    let saved = std::mem::replace(
                        &mut self.cells,
                        vec![Cell::default(); self.cols * self.rows],
                    );
                    let wrapped = std::mem::replace(&mut self.row_wrapped, vec![false; self.rows]);
                    self.alt_screen = Some((saved, wrapped, self.cursor_col, self.cursor_row));
                    if mode == 1049 {
                        self.cursor_col = 0;
                        self.cursor_row = 0;
                    }
                    // 代替画面のスタックは入るたびに空から始める
                    self.kitty_keyboard[1].clear();
                }
                self.reset_scroll();
                self.modes.alt_screen = true;
                self.sync_kitty_keyboard();
            }
            47 | 1047 | 1049 => {
                if let Some((saved, wrapped, col, row)) = self.alt_screen.take() {
                    if saved.len() == self.cols * self.rows {
                        self.cells = saved;
                        self.row_wrapped = wrapped;
                        self.row_wrapped.resize(self.rows, false);
                    }
                    if mode == 1049 {
                        self.cursor_col = col.min(self.cols - 1);
                        self.cursor_row = row.min(self.rows - 1);
                    }
                }
                self.modes.alt_screen = false;
                self.sync_kitty_keyboard();
            }
            // カーソルの位置を覚える・戻す（ESC 7 / ESC 8 と同じ）
            1048 if on => self.save_cursor(),
            1048 => self.restore_cursor(),
            2004 => self.bracketed_paste = on,
            2026 => self.synchronized_output = on,
            _ => {}
        }
    }

    /// リンクの URI の番号。同じ URI は同じ番号にする
    fn link_id(&mut self, uri: String) -> Option<u32> {
        if uri.is_empty() || uri.len() > MAX_LINK_URI_BYTES {
            return None;
        }
        if let Some(&id) = self.link_ids.get(&uri) {
            return Some(id);
        }
        if !self.table_has_room(|g| g.links.len(), MAX_LINKS) {
            return None;
        }
        let id = self.links.len() as u32;
        self.links.push(uri.clone());
        self.link_ids.insert(uri, id);
        Some(id)
    }

    /// 表に新しく入れる前に呼ぶ。満杯なら（間隔を空けて）使われていないものを捨てて詰め直し、それでも満杯なら false
    fn table_has_room(&mut self, len: fn(&Self) -> usize, max: usize) -> bool {
        self.table_inserts_since_gc = self.table_inserts_since_gc.saturating_add(1);
        if len(self) >= max && self.table_inserts_since_gc >= TABLE_GC_INTERVAL {
            self.compact_tables();
        }
        len(self) < max
    }

    /// 画面・履歴・退避中の画面・ペンが使っているリンクと結合文字列だけを残し、番号を振り直す
    fn compact_tables(&mut self) {
        self.table_inserts_since_gc = 0;
        let old_links = std::mem::take(&mut self.links);
        let old_graphemes = std::mem::take(&mut self.graphemes);
        let mut link_map: HashMap<u32, Option<u32>> = HashMap::new();
        let mut grapheme_map: HashMap<u32, u32> = HashMap::new();
        let (links, graphemes) = (&mut self.links, &mut self.graphemes);
        let mut remap = |cell: &mut Cell| {
            if let Some(id) = cell.link {
                cell.link = *link_map.entry(id).or_insert_with(|| {
                    let uri = old_links.get(id as usize)?;
                    links.push(uri.clone());
                    Some(links.len() as u32 - 1)
                });
            }
            let gid = cell.grapheme_id;
            if gid > 0 {
                cell.grapheme_id = *grapheme_map.entry(gid).or_insert_with(|| {
                    old_graphemes.get(gid as usize - 1).map_or(0, |g| {
                        graphemes.push(g.clone());
                        graphemes.len() as u32
                    })
                });
            }
        };
        let history = self
            .scrollback
            .iter_mut()
            .flat_map(|(row, _)| row.iter_mut());
        let saved = self
            .alt_screen
            .iter_mut()
            .flat_map(|(cells, ..)| cells.iter_mut());
        for cell in self
            .cells
            .iter_mut()
            .chain(history)
            .chain(saved)
            .chain(std::iter::once(&mut self.pen))
        {
            remap(cell);
        }
        self.link_ids = (self.links.iter().cloned()).zip(0..).collect();
        self.grapheme_ids = (self.graphemes.iter().cloned()).zip(1..).collect();
    }

    fn notify(&mut self, title: String, body: String) {
        let seq = self.notification.as_ref().map_or(0, |n| n.0) + 1;
        let title = title.chars().take(MAX_NOTIFICATION_TITLE_CHARS).collect();
        let body = body.chars().take(MAX_NOTIFICATION_BODY_CHARS).collect();
        self.notification = Some((seq, title, body));
    }

    /// OSC 52 ; 種類 ; base64。書き込みだけを受け付ける
    /// shortcut: 読み出し（? の問い合わせ）は、ほかのプログラムにクリップボードを読まれないよう答えない。
    ///           Ghostty のように毎回確かめる画面を作るときに対応する
    fn handle_clipboard_osc(&mut self, params: &[&[u8]]) {
        let Some(data) = params.get(2) else {
            return;
        };
        if *data == b"?" || data.len() > MAX_CLIPBOARD_BASE64_BYTES {
            return;
        }
        if let Ok(bytes) = BASE64.decode(data) {
            self.clipboard_seq += 1;
            // NUL などの制御文字は JSON で 6 バイトに膨らむので、改行とタブ以外は入れない
            let text = String::from_utf8_lossy(&bytes)
                .chars()
                .filter(|&c| matches!(c, '\t' | '\n' | '\r') || !c.is_control())
                .collect();
            self.clipboard_write = Some((self.clipboard_seq, text));
        }
    }

    fn handle_kitty_keyboard(&mut self, kind: u8, params: &Params) {
        const MAX_DEPTH: usize = 16;
        let mut values = params.iter().map(|p| p[0]);
        let first = values.next().unwrap_or(0);
        let stack = &mut self.kitty_keyboard[self.alt_screen.is_some() as usize];
        match kind {
            b'>' => {
                // いっぱいなら古いものから捨てる
                if stack.len() >= MAX_DEPTH {
                    stack.remove(0);
                }
                stack.push(first as u8);
            }
            b'<' => stack.truncate(stack.len().saturating_sub(first.max(1) as usize)),
            b'=' => {
                let flags = first as u8;
                let current = stack.last().copied().unwrap_or(0);
                // 1 は置き換え、2 は足す、3 は取り除く
                let new = match values.next().unwrap_or(1) {
                    2 => current | flags,
                    3 => current & !flags,
                    _ => flags,
                };
                match stack.last_mut() {
                    Some(top) => *top = new,
                    None => stack.push(new),
                }
            }
            _ => {
                let reply = format!("\x1b[?{}u", stack.last().copied().unwrap_or(0));
                self.push_reply(reply.into_bytes());
            }
        }
        self.sync_kitty_keyboard();
    }

    /// 今の画面のフラグを、アプリへ渡すモードに写す
    fn sync_kitty_keyboard(&mut self) {
        let stack = &self.kitty_keyboard[self.alt_screen.is_some() as usize];
        self.modes.kitty_keyboard = stack.last().copied().unwrap_or(0);
    }

    fn save_cursor(&mut self) {
        self.saved_cursor = (self.cursor_col, self.cursor_row);
    }

    fn restore_cursor(&mut self) {
        self.cursor_col = self.saved_cursor.0.min(self.cols - 1);
        self.cursor_row = self.saved_cursor.1.min(self.rows - 1);
        self.pending_wrap = false;
    }

    /// カーソルを置く行。原点モード (?6) ではスクロール範囲の上端から数え、範囲の中に収める
    fn origin_row(&self, row: usize) -> usize {
        if self.origin_mode {
            (self.scroll_top + row).min(self.scroll_bottom)
        } else {
            row.min(self.rows - 1)
        }
    }

    /// カーソルの位置に n 個の空白を挿入し、右の文字をずらす（右端からはみ出た文字は消える）
    fn insert_blanks(&mut self, n: usize) {
        let n = n.min(self.cols - self.cursor_col);
        let row_start = self.cursor_row * self.cols;
        let start = row_start + self.cursor_col;
        let row_end = row_start + self.cols;
        self.cells[start..row_end].rotate_right(n);
        for c in &mut self.cells[start..start + n] {
            *c = Cell::default();
        }
    }

    /// n 個先のタブの位置へ。無ければ右端へ
    fn tab_forward(&mut self, n: usize) {
        self.pending_wrap = false;
        for _ in 0..n {
            self.cursor_col = (self.cursor_col + 1..self.cols)
                .find(|&c| self.tab_stops[c])
                .unwrap_or(self.cols - 1);
        }
    }

    /// n 個前のタブの位置へ。無ければ左端へ
    fn tab_backward(&mut self, n: usize) {
        self.pending_wrap = false;
        for _ in 0..n {
            self.cursor_col = (0..self.cursor_col)
                .rev()
                .find(|&c| self.tab_stops[c])
                .unwrap_or(0);
        }
    }

    fn current_theme(&self) -> ResolvedTheme {
        self.theme.with_overrides(&self.color_overrides)
    }

    /// 前 (delta < 0)・次 (delta > 0) のプロンプトが画面のいちばん上に来るようにスクロールする
    /// プロンプトか入力の印があるひと続きの行の、最初の行をプロンプトとみなす
    /// NOTE: zle がプロンプトを描き直すと、印が入力に変わることがあるため、入力の行もまとめて数える
    pub fn jump_to_prompt(&mut self, delta: isize) {
        if self.alt_screen.is_some() {
            return;
        }
        let history = self.scrollback.len();
        let total = history + self.rows;
        let is_prompt_line = |line: usize| {
            let cells = if line < history {
                &self.scrollback[line].0[..]
            } else {
                let start = (line - history) * self.cols;
                &self.cells[start..start + self.cols]
            };
            cells.iter().any(|c| c.semantic != Semantic::Output)
        };
        let is_start =
            |line: usize| is_prompt_line(line) && (line == 0 || !is_prompt_line(line - 1));
        let mut top = history - self.scroll_offset.min(history);
        for _ in 0..delta.unsigned_abs() {
            let found = if delta < 0 {
                (0..top).rev().find(|&l| is_start(l))
            } else {
                (top + 1..total).find(|&l| is_start(l))
            };
            match found {
                Some(line) => top = line,
                None => break,
            }
        }
        // 画面の中のプロンプトなら、いちばん下まで戻す（スクロールしていない状態）
        let next = history.saturating_sub(top);
        if next != self.scroll_offset {
            self.scroll_offset = next;
            self.generation = self.generation.wrapping_add(1);
        }
    }

    pub fn scroll_up(&mut self, lines: usize) {
        if self.alt_screen.is_some() {
            return;
        }
        let next = (self.scroll_offset + lines).min(self.scrollback.len());
        if next != self.scroll_offset {
            self.scroll_offset = next;
            self.generation = self.generation.wrapping_add(1);
        }
    }

    pub fn scroll_down(&mut self, lines: usize) {
        let next = self.scroll_offset.saturating_sub(lines);
        if next != self.scroll_offset {
            self.scroll_offset = next;
            self.generation = self.generation.wrapping_add(1);
        }
    }

    pub fn reset_scroll(&mut self) {
        if self.scroll_offset != 0 {
            self.scroll_offset = 0;
            self.generation = self.generation.wrapping_add(1);
        }
    }

    /// 現在のスクロール位置を考慮した表示セルを返す。
    pub fn visible_cell(&self, col: usize, row: usize) -> Option<&Cell> {
        if col >= self.cols || row >= self.rows {
            return None;
        }
        if self.scroll_offset == 0 || self.alt_screen.is_some() {
            return self.cell(col, row);
        }
        let sb_len = self.scrollback.len();
        let top_sb_idx = sb_len.saturating_sub(self.scroll_offset);
        let abs_row = top_sb_idx + row;
        if abs_row < sb_len {
            self.scrollback.get(abs_row).and_then(|r| r.0.get(col))
        } else {
            self.cell(col, abs_row - sb_len)
        }
    }

    /// 現在のスクロール位置で見えている行が、次の行へ自動折り返しで続いているか
    pub fn visible_row_wrapped(&self, row: usize) -> bool {
        if row >= self.rows {
            return false;
        }
        let screen_row = if self.scroll_offset == 0 || self.alt_screen.is_some() {
            row
        } else {
            let sb_len = self.scrollback.len();
            let abs_row = sb_len.saturating_sub(self.scroll_offset) + row;
            if abs_row < sb_len {
                return self.scrollback[abs_row].1;
            }
            abs_row - sb_len
        };
        self.row_wrapped.get(screen_row).copied().unwrap_or(false)
    }

    /// 指定 `(col, row)` にあるリンク（OSC 8 優先 + プレーンテキスト URL）を返す。
    pub fn link_at(&self, col: usize, row: usize) -> Option<HoveredLink> {
        if row >= self.rows {
            return None;
        }
        crate::url::link_at_in_row(
            self.cols,
            row,
            col,
            |c| self.visible_cell(c, row),
            &self.links,
        )
    }

    pub fn cell(&self, col: usize, row: usize) -> Option<&Cell> {
        if col < self.cols && row < self.rows {
            Some(&self.cells[row * self.cols + col])
        } else {
            None
        }
    }

    /// 選択範囲 `(start_col, start_row)..=(end_col, end_row)` の文字列を抽出する。
    pub fn extract_text(&self, a: (usize, usize), b: (usize, usize)) -> String {
        extract_text_with(
            self.cols,
            self.rows,
            a,
            b,
            |col, row| self.visible_cell(col, row),
            |row| self.visible_row_wrapped(row),
            |cell| {
                if cell.grapheme_id == 0 {
                    None
                } else {
                    self.graphemes
                        .get(cell.grapheme_id as usize - 1)
                        .map(String::as_str)
                }
            },
        )
    }

    pub fn resize(&mut self, new_cols: usize, new_rows: usize) {
        const MAX_GRID_DIM: usize = 1000;
        let new_cols = new_cols.clamp(1, MAX_GRID_DIM);
        let new_rows = new_rows.clamp(1, MAX_GRID_DIM);
        if new_cols == self.cols && new_rows == self.rows {
            return;
        }
        // 残る列のタブの位置はそのままにし、増えた列は 8 列ごとにする
        let mut tab_stops = default_tab_stops(new_cols);
        let keep = self.cols.min(new_cols);
        tab_stops[..keep].copy_from_slice(&self.tab_stops[..keep]);
        self.tab_stops = tab_stops;

        let Some(total) = new_cols.checked_mul(new_rows) else {
            return;
        };

        if self.alt_screen.is_some() {
            let mut new_cells = vec![Cell::default(); total];
            let copy_cols = self.cols.min(new_cols);
            let copy_rows = self.rows.min(new_rows);
            for r in 0..copy_rows {
                for c in 0..copy_cols {
                    new_cells[r * new_cols + c] = self.cells[r * self.cols + c];
                }
            }
            self.cols = new_cols;
            self.rows = new_rows;
            self.cells = new_cells;
            // 代替画面は並べ直さず切り詰めるだけなので、折り返しのつながりは保てない
            self.row_wrapped = vec![false; new_rows];
            self.cursor_col = self.cursor_col.min(new_cols - 1);
            self.cursor_row = self.cursor_row.min(new_rows - 1);
            self.scroll_top = 0;
            self.scroll_bottom = new_rows - 1;
            self.pending_wrap = false;
            return;
        }

        let default_cell = Cell::default();
        let mut last_active_row = self.cursor_row.min(self.rows.saturating_sub(1));
        for r in (0..self.rows).rev() {
            let row_slice = &self.cells[r * self.cols..(r + 1) * self.cols];
            if row_slice.iter().any(|c| *c != default_cell) {
                last_active_row = last_active_row.max(r);
                break;
            }
        }

        // 新しい行と、その行が次の行へ折り返しで続いているか
        let mut reflowed: Vec<(Vec<Cell>, bool)> = Vec::with_capacity(last_active_row + 1);
        let mut new_cursor_row = 0usize;
        let mut new_cursor_col = self.cursor_col.min(new_cols - 1);

        let mut r = 0;
        while r <= last_active_row {
            // 折り返しでつながった行をひとつの論理行にまとめてから、新しい幅で並べ直す
            let mut line: Vec<Cell> = Vec::with_capacity(self.cols);
            let mut cursor_src = None;
            loop {
                if r == self.cursor_row {
                    cursor_src = Some(line.len() + self.cursor_col);
                }
                let wrapped = r < last_active_row && self.row_wrapped[r];
                let pad = wrapped && is_wide_wrap_pad(self.cols, r, |c, row| self.cell(c, row));
                let start = r * self.cols;
                line.extend_from_slice(&self.cells[start..start + self.cols - pad as usize]);
                r += 1;
                if !wrapped {
                    break;
                }
            }
            let mut content_len = line
                .iter()
                .rposition(|c| *c != default_cell)
                .map(|idx| idx + 1)
                .unwrap_or(0);
            if let Some(cursor) = cursor_src {
                content_len = content_len.max(cursor.min(line.len()));
            }

            if content_len == 0 {
                if cursor_src.is_some() {
                    new_cursor_row = reflowed.len();
                    new_cursor_col = 0;
                }
                reflowed.push((vec![default_cell; new_cols], false));
                continue;
            }

            let mut cur_line = vec![default_cell; new_cols];
            let mut dst_col = 0usize;
            let mut src_col = 0usize;
            let mut cursor_placed = false;

            while src_col < content_len {
                let is_wide_start = src_col + 1 < line.len()
                    && line[src_col + 1].ch == '\0'
                    && line[src_col].ch != '\0';
                let cell_width = if is_wide_start { 2 } else { 1 };

                if dst_col + cell_width > new_cols && dst_col > 0 {
                    reflowed.push((cur_line, true));
                    cur_line = vec![default_cell; new_cols];
                    dst_col = 0;
                }

                if !cursor_placed && cursor_src == Some(src_col) {
                    new_cursor_row = reflowed.len();
                    new_cursor_col = dst_col.min(new_cols - 1);
                    cursor_placed = true;
                }

                cur_line[dst_col] = line[src_col];
                if is_wide_start && dst_col + 1 < new_cols {
                    if !cursor_placed && cursor_src == Some(src_col + 1) {
                        new_cursor_row = reflowed.len();
                        new_cursor_col = (dst_col + 1).min(new_cols - 1);
                        cursor_placed = true;
                    }
                    cur_line[dst_col + 1] = line[src_col + 1];
                    dst_col += 2;
                    src_col += 2;
                } else {
                    dst_col += 1;
                    src_col += 1;
                }
            }

            if cursor_src.is_some() && !cursor_placed {
                if dst_col >= new_cols {
                    reflowed.push((cur_line, true));
                    cur_line = vec![default_cell; new_cols];
                    dst_col = 0;
                }
                new_cursor_row = reflowed.len();
                new_cursor_col = dst_col.min(new_cols - 1);
            }

            reflowed.push((cur_line, false));
        }

        if reflowed.len() > new_rows {
            let overflow = reflowed.len() - new_rows;
            for line in reflowed.drain(..overflow) {
                if self.scrollback.len() >= MAX_SCROLLBACK {
                    self.scrollback.pop_front();
                }
                self.scrollback.push_back(line);
            }
            if self.scroll_offset > 0 {
                self.scroll_offset = (self.scroll_offset + overflow).min(self.scrollback.len());
            }
            new_cursor_row = new_cursor_row.saturating_sub(overflow);
        }

        let mut new_cells = vec![default_cell; total];
        let mut row_wrapped = vec![false; new_rows];
        for (r, (line, wrapped)) in reflowed.into_iter().take(new_rows).enumerate() {
            let start = r * new_cols;
            new_cells[start..start + new_cols].copy_from_slice(&line);
            row_wrapped[r] = wrapped;
        }

        self.cols = new_cols;
        self.rows = new_rows;
        self.cells = new_cells;
        self.row_wrapped = row_wrapped;
        self.cursor_col = new_cursor_col.min(new_cols - 1);
        self.cursor_row = new_cursor_row.min(new_rows - 1);
        self.scroll_top = 0;
        self.scroll_bottom = new_rows - 1;
        self.pending_wrap = false;
        self.generation = self.generation.wrapping_add(1);
    }

    fn clear_wide_overlap(&mut self, row: usize, col: usize) {
        if col >= self.cols || row >= self.rows {
            return;
        }
        let idx = row * self.cols + col;
        if self.cells[idx].ch == '\0' && col > 0 {
            self.cells[idx - 1].ch = ' ';
            self.cells[idx].ch = ' ';
        } else if col + 1 < self.cols && self.cells[idx + 1].ch == '\0' {
            self.cells[idx + 1].ch = ' ';
        }
    }

    fn scroll_up_region(&mut self, top: usize, bottom: usize, count: usize) {
        let top = top.min(self.rows.saturating_sub(1));
        let bottom = bottom.min(self.rows.saturating_sub(1));
        if top > bottom {
            return;
        }
        let region_rows = bottom - top + 1;
        let n = count.clamp(1, region_rows);

        if top == 0 && bottom + 1 == self.rows && self.alt_screen.is_none() {
            for r in 0..n {
                let row_slice = self.cells[r * self.cols..(r + 1) * self.cols].to_vec();
                if self.scrollback.len() >= MAX_SCROLLBACK {
                    self.scrollback.pop_front();
                }
                self.scrollback.push_back((row_slice, self.row_wrapped[r]));
                if self.scroll_offset > 0 {
                    self.scroll_offset = (self.scroll_offset + 1).min(self.scrollback.len());
                }
            }
            self.kitty.scroll_up_placements(n, MAX_SCROLLBACK);
        }

        let start = top * self.cols;
        let end = (bottom + 1) * self.cols;
        let shift = n * self.cols;
        self.cells[start..end].rotate_left(shift);
        for c in &mut self.cells[end - shift..end] {
            *c = Cell::default();
        }
        self.row_wrapped[top..=bottom].rotate_left(n);
        self.row_wrapped[bottom + 1 - n..=bottom].fill(false);
        // 範囲の上の行の続きはずれたので、つながりを切る
        if top > 0 {
            self.row_wrapped[top - 1] = false;
        }
    }

    fn scroll_down_region(&mut self, top: usize, bottom: usize, count: usize) {
        let top = top.min(self.rows.saturating_sub(1));
        let bottom = bottom.min(self.rows.saturating_sub(1));
        if top > bottom {
            return;
        }
        let region_rows = bottom - top + 1;
        let n = count.clamp(1, region_rows);
        let start = top * self.cols;
        let end = (bottom + 1) * self.cols;
        let shift = n * self.cols;
        self.cells[start..end].rotate_right(shift);
        for c in &mut self.cells[start..start + shift] {
            *c = Cell::default();
        }
        self.row_wrapped[top..=bottom].rotate_right(n);
        self.row_wrapped[top.saturating_sub(1)..top + n].fill(false);
    }

    fn newline(&mut self) {
        let bottom = self.scroll_bottom.min(self.rows.saturating_sub(1));
        if self.cursor_row == bottom {
            self.scroll_up_region(self.scroll_top, bottom, 1);
        } else if self.cursor_row + 1 < self.rows {
            self.cursor_row += 1;
        }
    }

    fn reverse_index(&mut self) {
        self.pending_wrap = false;
        let top = self.scroll_top.min(self.rows.saturating_sub(1));
        let bottom = self.scroll_bottom.min(self.rows.saturating_sub(1));
        if self.cursor_row == top {
            self.scroll_down_region(top, bottom, 1);
        } else if self.cursor_row > 0 {
            self.cursor_row -= 1;
        }
    }

    fn clear_all(&mut self) {
        for c in &mut self.cells {
            *c = Cell::default();
        }
        self.row_wrapped.fill(false);
    }

    fn apply_sgr(&mut self, params: &Params) {
        // NOTE: 1 つの引数に `:` で区切った値が入ることがある（4:3、38:2::r:g:b など）
        let params: Vec<&[u16]> = params.iter().collect();
        if params.is_empty() {
            self.reset_sgr();
            return;
        }
        let pen = &mut self.pen;
        let mut i = 0;
        while i < params.len() {
            let p = params[i];
            match p[0] {
                // NOTE: リンク (OSC 8) とシェル連携の役割 (OSC 133) は文字の飾りではないので SGR 0 では戻さない
                0 => {
                    *pen = Cell {
                        link: pen.link,
                        semantic: pen.semantic,
                        ..Cell::default()
                    }
                }
                1 => pen.bold = true,
                2 => pen.dim = true,
                3 => pen.italic = true,
                4 => {
                    pen.underline = match p.get(1) {
                        Some(0) => Underline::None,
                        Some(2) => Underline::Double,
                        Some(3) => Underline::Curly,
                        Some(4) => Underline::Dotted,
                        Some(5) => Underline::Dashed,
                        _ => Underline::Single,
                    }
                }
                7 => pen.reverse = true,
                8 => pen.invisible = true,
                9 => pen.strikethrough = true,
                21 => pen.underline = Underline::Double,
                22 => (pen.bold, pen.dim) = (false, false),
                23 => pen.italic = false,
                24 => pen.underline = Underline::None,
                27 => pen.reverse = false,
                28 => pen.invisible = false,
                29 => pen.strikethrough = false,
                30..=37 => pen.fg = Color::Indexed((p[0] - 30) as u8),
                39 => pen.fg = Color::Default,
                40..=47 => pen.bg = Color::Indexed((p[0] - 40) as u8),
                49 => pen.bg = Color::Default,
                53 => pen.overline = true,
                55 => pen.overline = false,
                59 => pen.underline_color = Color::Default,
                90..=97 => pen.fg = Color::Indexed((p[0] - 90 + 8) as u8),
                100..=107 => pen.bg = Color::Indexed((p[0] - 100 + 8) as u8),
                38 | 48 | 58 => {
                    if let Some(color) = parse_sgr_color(&params, &mut i) {
                        match p[0] {
                            38 => pen.fg = color,
                            48 => pen.bg = color,
                            _ => pen.underline_color = color,
                        }
                    }
                }
                // NOTE: 点滅 (5 / 6 / 25) は Ghostty と同じく描かない
                _ => {}
            }
            i += 1;
        }
    }

    fn reset_sgr(&mut self) {
        self.pen = Cell {
            link: self.pen.link,
            semantic: self.pen.semantic,
            ..Cell::default()
        };
    }
}

fn is_grapheme_attach(c: char) -> bool {
    let cp = c as u32;
    (0x0300..=0x036f).contains(&cp)
        || (0x1ab0..=0x1aff).contains(&cp)
        || (0x1dc0..=0x1dff).contains(&cp)
        || (0x200c..=0x200d).contains(&cp)
        || (0x20d0..=0x20ff).contains(&cp)
        || cp == 0x20e3
        || (0xfe00..=0xfe0f).contains(&cp)
        || (0xfe20..=0xfe2f).contains(&cp)
        || (0x1f3fb..=0x1f3ff).contains(&cp)
        || (0xe0020..=0xe007f).contains(&cp)
        || (0xe0100..=0xe01ef).contains(&cp)
}

fn is_regional_indicator(c: char) -> bool {
    (0x1f1e6..=0x1f1ff).contains(&(c as u32))
}

fn char_display_width(c: char) -> usize {
    let cp = c as u32;
    // 制御文字・ゼロ幅文字・結合文字
    if cp < 0x20
        || (0x7f..=0x9f).contains(&cp)
        || (0x200b..=0x200f).contains(&cp)
        || cp == 0xfeff
        || is_grapheme_attach(c)
    {
        return 0;
    }
    // 東アジア全角文字 (CJK / ひらがな / カタカナ / 全角英数記号 / ハングル / 絵文字)
    let is_wide = (0x1100..=0x115f).contains(&cp)
        || cp == 0x2329
        || cp == 0x232a
        || (0x2e80..=0x303e).contains(&cp)
        || (0x3040..=0x33ff).contains(&cp)
        || (0x3400..=0x4dbf).contains(&cp)
        || (0x4e00..=0x9fff).contains(&cp)
        || (0xa000..=0xa4cf).contains(&cp)
        || (0xac00..=0xd7a3).contains(&cp)
        || (0xf900..=0xfaff).contains(&cp)
        || (0xfe10..=0xfe19).contains(&cp)
        || (0xfe30..=0xfe6f).contains(&cp)
        || (0xff00..=0xff60).contains(&cp)
        || (0xffe0..=0xffe6).contains(&cp)
        || (0x1f1e6..=0x1f1ff).contains(&cp)
        || (0x1f300..=0x1f9ff).contains(&cp)
        || (0x1fa00..=0x1faff).contains(&cp)
        || (0x20000..=0x3fffd).contains(&cp);
    if is_wide { 2 } else { 1 }
}

impl TerminalGrid {
    fn intern_grapheme(&mut self, s: &str) -> Option<u32> {
        if let Some(&id) = self.grapheme_ids.get(s) {
            return Some(id);
        }
        if !self.table_has_room(|g| g.graphemes.len(), MAX_GRAPHEMES) {
            return None;
        }
        let id = self.graphemes.len() as u32 + 1;
        self.graphemes.push(s.to_string());
        self.grapheme_ids.insert(s.to_string(), id);
        Some(id)
    }

    fn cell_grapheme_str(&self, cell: &Cell) -> Option<&str> {
        if cell.grapheme_id == 0 {
            None
        } else {
            self.graphemes
                .get(cell.grapheme_id as usize - 1)
                .map(String::as_str)
        }
    }

    /// 直前に印字したセルへ結合文字 / 異体字セレクタ / ZWJ 後続絵文字を結合する。
    fn try_attach_to_last_cell(&mut self, c: char) -> bool {
        let Some((row, col)) = self.last_cell_pos else {
            return false;
        };
        if row != self.cursor_row {
            return false;
        }
        let idx = row * self.cols + col;
        let Some(cell) = self.cells.get(idx).copied() else {
            return false;
        };
        if cell.ch == ' ' || cell.ch == '\0' {
            return false;
        }
        let current = self.cell_grapheme_str(&cell);
        let should_attach = if is_grapheme_attach(c) {
            true
        } else if let Some(g) = current {
            g.ends_with('\u{200d}')
                || (is_regional_indicator(c)
                    && g.chars().count() == 1
                    && g.chars().next().is_some_and(is_regional_indicator))
        } else {
            is_regional_indicator(c) && is_regional_indicator(cell.ch)
        };
        if !should_attach {
            return false;
        }
        // 結合文字を際限なく付けてメモリを使い切らせないよう、上限を超えた分は捨てる
        if current.map_or(1, |g| g.chars().count()) >= MAX_GRAPHEME_CHARS {
            return true;
        }

        let mut next_str = match current {
            Some(g) => g.to_string(),
            None => cell.ch.to_string(),
        };
        next_str.push(c);
        let Some(new_id) = self.intern_grapheme(&next_str) else {
            return true;
        };
        if let Some(target) = self.cells.get_mut(idx) {
            target.grapheme_id = new_id;
        }

        // U+FE0F (Emoji Presentation) が幅 1 の文字に付いた場合、右隣が空いていれば幅 2 に拡張する
        if c == '\u{fe0f}'
            && col + 1 < self.cols
            && self.cursor_col == col + 1
            && self.cells.get(idx + 1).is_some_and(|n| n.ch != '\0')
        {
            if self.insert_mode {
                self.insert_blanks(1);
            }
            if let Some(cont) = self.cells.get_mut(idx + 1) {
                *cont = Cell {
                    ch: '\0',
                    ..self.pen
                };
            }
            if col + 2 >= self.cols {
                self.cursor_col = self.cols - 1;
                self.pending_wrap = self.autowrap;
            } else {
                self.cursor_col = col + 2;
            }
        }
        true
    }
}

impl Perform for TerminalGrid {
    fn print(&mut self, c: char) {
        self.last_printed = Some(c);
        let c = self.charsets[self.active_charset].map(c);
        if self.try_attach_to_last_cell(c) {
            return;
        }
        let width = char_display_width(c);
        if width == 0 {
            return;
        }
        if self.pending_wrap || self.cursor_col >= self.cols {
            self.row_wrapped[self.cursor_row] = true;
            self.cursor_col = 0;
            self.newline();
            self.pending_wrap = false;
        }
        if width == 2 && self.cols >= 2 && self.cursor_col + 1 >= self.cols {
            if self.autowrap {
                let idx = self.cursor_row * self.cols + self.cursor_col;
                if let Some(cell) = self.cells.get_mut(idx) {
                    *cell = Cell::default();
                }
                self.row_wrapped[self.cursor_row] = true;
                self.cursor_col = 0;
                self.newline();
            } else {
                // 折り返さないときは、右端の 2 列に書く
                self.cursor_col = self.cols - 2;
            }
        }
        if self.insert_mode {
            self.insert_blanks(width);
        }
        self.clear_wide_overlap(self.cursor_row, self.cursor_col);
        let written_col = self.cursor_col;
        let idx = self.cursor_row * self.cols + self.cursor_col;
        if let Some(cell) = self.cells.get_mut(idx) {
            *cell = Cell { ch: c, ..self.pen };
        }
        self.last_cell_pos = Some((self.cursor_row, written_col));

        if width == 2 && self.cursor_col + 1 < self.cols {
            self.clear_wide_overlap(self.cursor_row, self.cursor_col + 1);
            if let Some(cont) = self.cells.get_mut(idx + 1) {
                *cont = Cell {
                    ch: '\0',
                    ..self.pen
                };
            }
            if self.cursor_col + 2 >= self.cols {
                self.cursor_col = self.cols - 1;
                self.pending_wrap = self.autowrap;
            } else {
                self.cursor_col += 2;
            }
        } else if self.cursor_col + 1 >= self.cols {
            // 折り返さないときは右端に留まり、次の文字で上書きする
            self.pending_wrap = self.autowrap;
        } else {
            self.cursor_col += 1;
        }
    }

    fn execute(&mut self, byte: u8) {
        match byte {
            b'\n' => {
                self.pending_wrap = false;
                self.newline();
            }
            b'\r' => {
                self.pending_wrap = false;
                self.cursor_col = 0;
            }
            0x08 => {
                self.pending_wrap = false;
                self.cursor_col = self.cursor_col.saturating_sub(1);
            }
            b'\t' => self.tab_forward(1),
            0x07 => self.bell_seq = self.bell_seq.wrapping_add(1),
            // SO / SI: G1 / G0 の文字セットに切り替える
            0x0e => self.active_charset = 1,
            0x0f => self.active_charset = 0,
            _ => {}
        }
    }

    fn osc_dispatch(&mut self, params: &[&[u8]], bell_terminated: bool) {
        // NOTE: 値に ; が入ることがあり、vte が ; で分けてしまうので、2 つ目からはつなぎ直す
        let rest = |from: usize| -> String {
            let joined = params.get(from..).unwrap_or_default().join(&b';');
            String::from_utf8_lossy(&joined).into_owned()
        };
        match params.first().and_then(|p| parse_number::<u16>(p)) {
            // タイトル（1 はアイコン名なので使わない）
            Some(0 | 2) => {
                let title = crate::sanitize::clean_display_text(&rest(1));
                self.title = Some(title.chars().take(MAX_TITLE_CHARS).collect());
            }
            Some(7) => self.cwd = parse_osc7_path(&rest(1), crate::proc::local_hostname()),
            // OSC 8 ; 引数 ; URI。URI が空ならリンクを閉じる
            Some(8) => self.pen.link = self.link_id(rest(2)),
            Some(52) => self.handle_clipboard_osc(params),
            // iTerm2 の通知: OSC 9 ; 本文。OSC 9 ; 4 ; … は ConEmu の進み具合の表示なので通知にしない
            Some(9) if params.get(1).is_none_or(|p| *p != b"4") => {
                self.notify(String::new(), rest(1))
            }
            // rxvt の通知: OSC 777 ; notify ; タイトル ; 本文
            Some(777) if params.get(1).is_some_and(|p| *p == b"notify") => {
                let title = String::from_utf8_lossy(params.get(2).copied().unwrap_or_default());
                self.notify(title.into_owned(), rest(3));
            }
            // シェル連携: A プロンプトの始まり、B 入力の始まり、C 出力の始まり、D コマンドの終わり
            Some(133) => match params.get(1).and_then(|p| p.first()) {
                Some(b'A') => {
                    self.pen.semantic = Semantic::Prompt;
                    // D の来なかったコマンドの時刻を、次の C の無い D に使わない
                    self.command_started = None;
                    // シェルプロンプトに戻ったら残った OSC 7501 状態をクリアする
                    self.agent_status = None;
                }
                Some(b'B') => self.pen.semantic = Semantic::Input,
                Some(b'C') => {
                    self.pen.semantic = Semantic::Output;
                    self.command_started = self.fed_at;
                }
                // D ; 終了コード。C の無い D（空のコマンド）は数えない
                Some(b'D') => {
                    self.pen.semantic = Semantic::Output;
                    if let Some(started) = self.command_started.take() {
                        let seq = self.command_finished.map_or(0, |c| c.0) + 1;
                        let code = params.get(2).and_then(|p| parse_number(p));
                        let took = self
                            .fed_at
                            .map_or(Duration::ZERO, |now| now.saturating_duration_since(started));
                        self.command_finished = Some((seq, code, took));
                    }
                }
                _ => {}
            },
            // OSC 7501 (Program Status Protocol): AI Agent 等の状態通知
            Some(7501) => {
                if let Some(parsed) = crate::osc::parse_osc_7501(params) {
                    self.agent_status = parsed.map(OscAgentState::capped);
                }
            }
            _ => self.handle_color_osc(params, bell_terminated),
        }
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], _ignore: bool, byte: u8) {
        match intermediates {
            [b'('] => self.charsets[0] = Charset::from_final(byte),
            [b')'] => self.charsets[1] = Charset::from_final(byte),
            _ => {}
        }
        // NOTE: ESC ( c や ESC # 8 を、記号の無い ESC c（リセット）や ESC 8 として扱わない
        if !intermediates.is_empty() {
            return;
        }
        match byte {
            b'7' => self.save_cursor(),
            b'8' => self.restore_cursor(),
            // HTS: 今の列をタブの止まる位置にする
            b'H' => self.tab_stops[self.cursor_col] = true,
            b'D' => {
                self.pending_wrap = false;
                self.newline();
            }
            b'E' => {
                self.pending_wrap = false;
                self.cursor_col = 0;
                self.newline();
            }
            b'M' => {
                self.reverse_index();
            }
            b'c' => {
                self.color_overrides = ColorOverrides::default();
                self.charsets = [Charset::Ascii; 2];
                self.active_charset = 0;
                self.autowrap = true;
                self.origin_mode = false;
                self.insert_mode = false;
                self.tab_stops = default_tab_stops(self.cols);
                self.kitty_keyboard = [Vec::new(), Vec::new()];
                self.modes = TerminalModes {
                    alt_screen: self.alt_screen.is_some(),
                    ..TerminalModes::default()
                };
                self.clear_all();
                self.cursor_col = 0;
                self.cursor_row = 0;
                self.scroll_top = 0;
                self.scroll_bottom = self.rows.saturating_sub(1);
                self.pending_wrap = false;
                self.reset_sgr();
                self.pen.link = None;
                self.last_printed = None;
                self.compact_tables();
            }
            _ => {}
        }
    }

    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], _ignore: bool, action: char) {
        let first = params
            .iter()
            .next()
            .and_then(|p| p.first().copied())
            .unwrap_or(0) as usize;
        let is_private = intermediates.contains(&b'?');
        // 問い合わせ（端末の種類・版・モードの状態）。返答は Ghostty と同じ
        let reply = match (intermediates, action) {
            // DA1: VT220 でカラーとクリップボードの書き込み (OSC 52) に対応
            ([], 'c') if first == 0 => Some("\x1b[?62;22;52c".to_string()),
            // DA2
            ([b'>'], 'c') if first == 0 => Some("\x1b[>1;10;0c".to_string()),
            // XTVERSION: 端末の名前と版
            ([b'>'], 'q') if first == 0 => Some(format!(
                "\x1bP>|conductty {}\x1b\\",
                env!("CARGO_PKG_VERSION")
            )),
            // DECRQM: モードの状態（1 = オン、2 = オフ、0 = 知らないモード）
            ([b'?', b'$'], 'p') => {
                let state = match self.private_mode_state(first as u16) {
                    Some(true) => 1,
                    Some(false) => 2,
                    None => 0,
                };
                Some(format!("\x1b[?{first};{state}$y"))
            }
            ([b'$'], 'p') => {
                let state = match (first, self.insert_mode) {
                    (4, true) => 1,
                    (4, false) => 2,
                    _ => 0,
                };
                Some(format!("\x1b[{first};{state}$y"))
            }
            _ => None,
        };
        if let Some(reply) = reply {
            self.push_reply(reply.into_bytes());
            return;
        }
        // キティのキーボードプロトコル: CSI > f u（積む）/ CSI < n u（n 個降ろす）/ CSI = f ; m u（変える）/ CSI ? u（問い合わせ）
        if action == 'u' && matches!(intermediates, [b'>' | b'<' | b'=' | b'?']) {
            self.handle_kitty_keyboard(intermediates[0], params);
            return;
        }
        // DECSCUSR (CSI Ps SP q): カーソルの形。0 は設定に戻し、1・3・5 は点滅、2・4・6 は点滅しない
        if intermediates == b" " && action == 'q' {
            let (style, blink) = match first {
                0 => (None, None),
                1 | 2 => (Some(CursorStyle::Block), Some(first == 1)),
                3 | 4 => (Some(CursorStyle::Underline), Some(first == 3)),
                5 | 6 => (Some(CursorStyle::Bar), Some(first == 5)),
                _ => return,
            };
            self.modes.cursor_style = style;
            self.modes.cursor_blink = blink;
            return;
        }
        // NOTE: CSI > 4 ; 2 m（modifyOtherKeys）などを、記号の無い CSI m（SGR）として扱わない
        if intermediates.iter().any(|&b| b != b'?') {
            return;
        }
        match action {
            'A' => {
                self.pending_wrap = false;
                self.cursor_row = self.cursor_row.saturating_sub(first.max(1));
            }
            'B' => {
                self.pending_wrap = false;
                self.cursor_row = (self.cursor_row + first.max(1)).min(self.rows - 1);
            }
            'C' => {
                self.pending_wrap = false;
                self.cursor_col = (self.cursor_col + first.max(1)).min(self.cols - 1);
            }
            'D' => {
                self.pending_wrap = false;
                self.cursor_col = self.cursor_col.saturating_sub(first.max(1));
            }
            'E' => {
                self.pending_wrap = false;
                self.cursor_row = (self.cursor_row + first.max(1)).min(self.rows - 1);
                self.cursor_col = 0;
            }
            'F' => {
                self.pending_wrap = false;
                self.cursor_row = self.cursor_row.saturating_sub(first.max(1));
                self.cursor_col = 0;
            }
            'G' | '`' => {
                self.pending_wrap = false;
                self.cursor_col = first.saturating_sub(1).min(self.cols - 1);
            }
            'd' => {
                self.pending_wrap = false;
                self.cursor_row = self.origin_row(first.saturating_sub(1));
            }
            'H' | 'f' => {
                self.pending_wrap = false;
                let mut it = params.iter();
                let r = it
                    .next()
                    .and_then(|p| p.first().copied())
                    .unwrap_or(1)
                    .max(1) as usize;
                let c = it
                    .next()
                    .and_then(|p| p.first().copied())
                    .unwrap_or(1)
                    .max(1) as usize;
                self.cursor_row = self.origin_row(r - 1);
                self.cursor_col = (c - 1).min(self.cols - 1);
            }
            's' if !is_private => {
                self.saved_cursor = (self.cursor_col, self.cursor_row);
            }
            'u' if !is_private => {
                self.cursor_col = self.saved_cursor.0.min(self.cols - 1);
                self.cursor_row = self.saved_cursor.1.min(self.rows - 1);
                self.pending_wrap = false;
            }
            'P' => {
                // DCH: Delete N characters at cursor, shifting remaining cells left
                let n = first.max(1).min(self.cols - self.cursor_col);
                let row_start = self.cursor_row * self.cols;
                let start = row_start + self.cursor_col;
                let row_end = row_start + self.cols;
                self.cells[start..row_end].rotate_left(n);
                for c in &mut self.cells[row_end - n..row_end] {
                    *c = Cell::default();
                }
            }
            // ICH: Insert N blank characters at cursor, shifting remaining cells right
            '@' => self.insert_blanks(first.max(1)),
            // REP: 直前の文字を N 回繰り返す
            'b' if !is_private => {
                if let Some(c) = self.last_printed {
                    // 画面を埋める回数より多く繰り返しても見た目は変わらない
                    for _ in 0..first.max(1).min(self.cols * self.rows) {
                        self.print(c);
                    }
                }
            }
            // CHT / CBT: N 個先・前のタブの位置へ
            'I' if !is_private => self.tab_forward(first.max(1)),
            'Z' if !is_private => self.tab_backward(first.max(1)),
            // TBC: 0 は今の列、3 はすべてのタブの位置を消す
            'g' if !is_private => match first {
                0 => self.tab_stops[self.cursor_col] = false,
                3 => self.tab_stops.fill(false),
                _ => {}
            },
            // ANSI のモード。挿入モード (4) だけを扱う
            'h' | 'l' if !is_private => {
                if params.iter().any(|p| p[0] == 4) {
                    self.insert_mode = action == 'h';
                }
            }
            'J' => match first {
                0 => {
                    let start = self.cursor_row * self.cols + self.cursor_col;
                    for c in &mut self.cells[start..] {
                        *c = Cell::default();
                    }
                    self.row_wrapped[self.cursor_row..].fill(false);
                }
                1 => {
                    let end =
                        (self.cursor_row * self.cols + self.cursor_col + 1).min(self.cells.len());
                    for c in &mut self.cells[..end] {
                        *c = Cell::default();
                    }
                    self.row_wrapped[..self.cursor_row].fill(false);
                }
                2 | 3 => self.clear_all(),
                _ => {}
            },
            'K' => {
                let row_start = self.cursor_row * self.cols;
                let row_end = (self.cursor_row + 1) * self.cols;
                // 行の右端まで消すと、その行は次の行へ続かない
                if first != 1 {
                    self.row_wrapped[self.cursor_row] = false;
                }
                match first {
                    0 => {
                        for c in &mut self.cells[row_start + self.cursor_col..row_end] {
                            *c = Cell::default();
                        }
                    }
                    1 => {
                        let end = (row_start + self.cursor_col + 1).min(row_end);
                        for c in &mut self.cells[row_start..end] {
                            *c = Cell::default();
                        }
                    }
                    2 => {
                        for c in &mut self.cells[row_start..row_end] {
                            *c = Cell::default();
                        }
                    }
                    _ => {}
                }
            }
            'X' => {
                // ECH: Erase N characters
                let count = first.max(1);
                let start = self.cursor_row * self.cols + self.cursor_col;
                let end = (start + count).min((self.cursor_row + 1) * self.cols);
                for c in &mut self.cells[start..end] {
                    *c = Cell::default();
                }
            }
            'L' => {
                // IL: Insert N blank lines at cursor_row
                let n = first.max(1).min(self.rows - self.cursor_row);
                let start = self.cursor_row * self.cols;
                self.cells[start..].rotate_right(n * self.cols);
                for c in &mut self.cells[start..start + n * self.cols] {
                    *c = Cell::default();
                }
                self.row_wrapped[self.cursor_row..].rotate_right(n);
                self.row_wrapped[self.cursor_row.saturating_sub(1)..self.cursor_row + n]
                    .fill(false);
            }
            'M' => {
                // DL: Delete N lines at cursor_row within scroll region
                let bottom = self.scroll_bottom.min(self.rows - 1);
                if self.cursor_row <= bottom {
                    self.scroll_up_region(self.cursor_row, bottom, first.max(1));
                }
            }
            'S' if !is_private => {
                // SU: Scroll Up N lines
                self.scroll_up_region(self.scroll_top, self.scroll_bottom, first.max(1));
            }
            'T' if !is_private => {
                // SD: Scroll Down N lines
                self.scroll_down_region(self.scroll_top, self.scroll_bottom, first.max(1));
            }
            'r' if !is_private => {
                // DECSTBM: Set Top and Bottom Margins
                let mut it = params.iter();
                let top = it
                    .next()
                    .and_then(|p| p.first().copied())
                    .unwrap_or(1)
                    .max(1) as usize;
                let bottom = it
                    .next()
                    .and_then(|p| p.first().copied())
                    .unwrap_or(self.rows as u16) as usize;
                let top_idx = (top - 1).min(self.rows - 1);
                let bottom_idx = if bottom == 0 {
                    self.rows - 1
                } else {
                    (bottom - 1).min(self.rows - 1)
                };
                if top_idx < bottom_idx {
                    self.scroll_top = top_idx;
                    self.scroll_bottom = bottom_idx;
                } else {
                    self.scroll_top = 0;
                    self.scroll_bottom = self.rows - 1;
                }
                self.cursor_col = 0;
                self.cursor_row = self.origin_row(0);
                self.pending_wrap = false;
            }
            // NOTE: CSI ?1000;1006h のように 1 回で複数のモードを切り替えることがある
            'h' | 'l' if is_private => {
                for mode in params.iter().map(|p| p[0]) {
                    self.set_private_mode(mode, action == 'h');
                }
            }
            // DSR 5: 端末の状態。いつも「問題なし」
            'n' if first == 5 => self.push_reply(b"\x1b[0n".to_vec()),
            'n' if first == 6 => {
                let reply = format!("\x1b[{};{}R", self.cursor_row + 1, self.cursor_col + 1);
                self.push_reply(reply.into_bytes());
            }
            'm' => self.apply_sgr(params),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feeds_text_and_handles_cr_lf() {
        let mut grid = TerminalGrid::new(10, 4);
        grid.feed_bytes(b"hi\r\nrust");
        assert_eq!(grid.cell(0, 0).unwrap().ch, 'h');
        assert_eq!(grid.cell(1, 0).unwrap().ch, 'i');
        assert_eq!(grid.cell(0, 1).unwrap().ch, 'r');
        assert_eq!(grid.cell(3, 1).unwrap().ch, 't');
        assert_eq!((grid.cursor_col, grid.cursor_row), (4, 1));
    }

    #[test]
    fn responds_to_dsr_cursor_position_query() {
        let mut grid = TerminalGrid::new(10, 4);
        grid.feed_bytes(b"abc\x1b[6n");
        let replies = grid.take_replies();
        assert_eq!(replies, vec![b"\x1b[1;4R".to_vec()]);
    }

    #[test]
    fn parses_sgr_truecolor_and_scrollback() {
        let mut grid = TerminalGrid::new(10, 2);
        grid.feed_bytes(b"\x1b[38;2;10;20;30mA\r\nB\r\nC");
        assert_eq!(grid.scrollback.len(), 1);
        assert_eq!(grid.scrollback[0].0[0].ch, 'A');
        assert_eq!(
            grid.scrollback[0].0[0].fg,
            Color::Rgb(Rgb {
                r: 10,
                g: 20,
                b: 30
            })
        );
        grid.scroll_up(1);
        assert_eq!(grid.visible_cell(0, 0).unwrap().ch, 'A');
        grid.scroll_down(1);
        assert_eq!(grid.visible_cell(0, 0).unwrap().ch, 'B');
    }

    #[test]
    fn keeps_sgr_colors_as_palette_index_and_reverse_flag() {
        let mut grid = TerminalGrid::new(10, 1);
        grid.feed_bytes(b"\x1b[31;42mA\x1b[38;5;200;48;5;17mB\x1b[39;49;7mC\x1b[0mD");
        let cell = |col| *grid.cell(col, 0).unwrap();
        assert_eq!(
            (cell(0).fg, cell(0).bg),
            (Color::Indexed(1), Color::Indexed(2))
        );
        assert_eq!(
            (cell(1).fg, cell(1).bg),
            (Color::Indexed(200), Color::Indexed(17))
        );
        assert_eq!(
            (cell(2).fg, cell(2).bg, cell(2).reverse),
            (Color::Default, Color::Default, true)
        );
        assert_eq!(
            cell(3),
            Cell {
                ch: 'D',
                ..Cell::default()
            }
        );
    }

    #[test]
    fn default_palette_matches_xterm_cube_and_grays() {
        assert_eq!(DEFAULT_PALETTE[16], [0, 0, 0]);
        assert_eq!(DEFAULT_PALETTE[17], [0, 0, 95]);
        assert_eq!(DEFAULT_PALETTE[231], [255, 255, 255]);
        assert_eq!(DEFAULT_PALETTE[232], [8, 8, 8]);
        assert_eq!(DEFAULT_PALETTE[255], [238, 238, 238]);
    }

    #[test]
    fn osc_4_sets_queries_and_104_resets_palette() {
        let mut grid = TerminalGrid::new(10, 1);
        grid.feed_bytes(b"\x1b]4;1;rgb:ff/00/55;2;#00ff9f\x07");
        assert_eq!(
            grid.color_overrides.palette.get(&1),
            Some(&[0xff, 0x00, 0x55])
        );
        assert_eq!(
            grid.color_overrides.palette.get(&2),
            Some(&[0x00, 0xff, 0x9f])
        );

        // 問い合わせと同じ終端で返す（BEL と ST）
        grid.feed_bytes(b"\x1b]4;1;?\x07\x1b]4;3;?\x1b\\");
        let expected_3 = format!("\x1b]4;3;{}\x1b\\", rgb_spec(DEFAULT_PALETTE[3]));
        assert_eq!(
            grid.take_replies(),
            vec![
                b"\x1b]4;1;rgb:ffff/0000/5555\x07".to_vec(),
                expected_3.into_bytes()
            ]
        );

        grid.feed_bytes(b"\x1b]104;1\x07");
        assert_eq!(
            grid.color_overrides.palette.keys().collect::<Vec<_>>(),
            vec![&2]
        );
        grid.feed_bytes(b"\x1b]104\x07");
        assert!(grid.color_overrides.palette.is_empty());
    }

    #[test]
    fn osc_10_to_12_set_query_and_reset_dynamic_colors() {
        let mut grid = TerminalGrid::new(10, 1);
        grid.set_theme(&ResolvedTheme {
            bg: [0x0a, 0x0a, 0x0f],
            ..ResolvedTheme::default()
        });

        // 変えていない背景色はテーマの色を返す
        grid.feed_bytes(b"\x1b]11;?\x07");
        assert_eq!(
            grid.take_replies(),
            vec![b"\x1b]11;rgb:0a0a/0a0a/0f0f\x07".to_vec()]
        );

        // OSC 10 に続けて書いた色は 11, 12 に入る
        grid.feed_bytes(b"\x1b]10;#d4b3f7;#000000;#00ffff\x07");
        assert_eq!(grid.color_overrides.fg, Some([0xd4, 0xb3, 0xf7]));
        assert_eq!(grid.color_overrides.bg, Some([0, 0, 0]));
        assert_eq!(grid.color_overrides.cursor, Some([0x00, 0xff, 0xff]));
        grid.feed_bytes(b"\x1b]10;?\x07");
        assert_eq!(
            grid.take_replies(),
            vec![b"\x1b]10;rgb:d4d4/b3b3/f7f7\x07".to_vec()]
        );

        grid.feed_bytes(b"\x1b]111\x07");
        assert_eq!(grid.color_overrides.bg, None);
        // 全体のリセット (ESC c) で OSC の色も戻る
        grid.feed_bytes(b"\x1bc");
        assert_eq!(grid.color_overrides, ColorOverrides::default());
    }

    #[test]
    fn parses_osc_color_specs() {
        assert_eq!(parse_color_spec(b"rgb:f/0/5"), Some([0xff, 0x00, 0x55]));
        assert_eq!(
            parse_color_spec(b"rgb:ffff/0000/5555"),
            Some([0xff, 0x00, 0x55])
        );
        assert_eq!(parse_color_spec(b"#f05"), Some([0xf0, 0x00, 0x50]));
        assert_eq!(parse_color_spec(b"#ff0055"), Some([0xff, 0x00, 0x55]));
        assert_eq!(parse_color_spec(b"#ff0000555"), Some([0xff, 0x00, 0x55]));
        assert_eq!(parse_color_spec(b"#ffff00005555"), Some([0xff, 0x00, 0x55]));
        assert_eq!(parse_color_spec(b"rgb:ff/00"), None);
        assert_eq!(parse_color_spec(b"rgb:ff/00/55/00"), None);
        assert_eq!(parse_color_spec(b"#ff00"), None);
        assert_eq!(parse_color_spec(b"red"), None);
    }

    #[test]
    fn private_modes_toggle_mouse_focus_and_alt_screen() {
        let mut grid = TerminalGrid::new(4, 2);
        assert!(grid.modes.alt_scroll);
        // 1 回で複数のモードを切り替える
        grid.feed_bytes(b"\x1b[?1000;1006;1004h");
        assert_eq!(grid.modes.mouse_tracking, MouseTracking::Normal);
        assert!(grid.modes.mouse_sgr && grid.modes.focus_events);
        grid.feed_bytes(b"\x1b[?1003h");
        assert_eq!(grid.modes.mouse_tracking, MouseTracking::AnyEvent);
        grid.feed_bytes(b"\x1b[?1003l\x1b[?1007l");
        assert_eq!(grid.modes.mouse_tracking, MouseTracking::Off);
        assert!(!grid.modes.alt_scroll);

        grid.feed_bytes(b"\x1b[?1049;25l");
        assert!(!grid.modes.alt_screen && !grid.cursor_visible);
        grid.feed_bytes(b"\x1b[?1049h");
        assert!(grid.snapshot().modes.alt_screen);
        // 全体のリセットでモードは戻るが、代替画面にいることは変わらない
        grid.feed_bytes(b"\x1bc");
        assert_eq!(
            grid.modes,
            TerminalModes {
                alt_screen: true,
                ..TerminalModes::default()
            }
        );
        grid.feed_bytes(b"\x1b[?1049l");
        assert!(!grid.modes.alt_screen);
    }

    #[test]
    fn dec_special_graphics_draws_lines_and_switches_with_so_si() {
        let mut grid = TerminalGrid::new(10, 2);
        let row = |grid: &TerminalGrid, row| {
            (0..grid.cols)
                .map(|col| grid.cell(col, row).unwrap().ch)
                .collect::<String>()
        };
        // G0 を罫線にして書き、ESC ( B で戻す
        grid.feed_bytes(b"\x1b(0lqkx\x1b(Bq");
        assert_eq!(row(&grid, 0).trim_end(), "┌─┐│q");
        // G1 を罫線にして、SO で G1・SI で G0 に切り替える。イギリスの # は £
        grid.feed_bytes(b"\r\n\x1b)0\x0eqn\x0fq\x1b(A#");
        assert_eq!(row(&grid, 1).trim_end(), "─┼q£");
        // 全体のリセットで ASCII に戻る
        grid.feed_bytes(b"\x1bc\x1b)0\x0eq\x1bcq");
        assert_eq!(grid.cell(0, 0).unwrap().ch, 'q');
    }

    #[test]
    fn esc_with_intermediates_is_not_treated_as_plain_esc() {
        let mut grid = TerminalGrid::new(10, 2);
        grid.feed_bytes(b"abc\x1b(c");
        // ESC ( c はリセットではない
        assert_eq!(grid.cell(0, 0).unwrap().ch, 'a');
        grid.feed_bytes(b"\x1b7\r\nxy\x1b#8");
        // ESC # 8 はカーソルを戻す ESC 8 ではない（戻すなら ESC 7 で覚えた列 3・行 0 に行く）
        assert_eq!((grid.cursor_col, grid.cursor_row), (2, 1));
    }

    #[test]
    fn answers_device_attribute_version_and_mode_queries() {
        let mut grid = TerminalGrid::new(4, 1);
        grid.feed_bytes(
            b"\x1b[c\x1b[>c\x1b[>q\x1b[5n\x1b[?2004h\x1b[?2004$p\x1b[?25l\x1b[?25$p\x1b[?9999$p",
        );
        let version = format!("\x1bP>|conductty {}\x1b\\", env!("CARGO_PKG_VERSION"));
        assert_eq!(
            grid.take_replies(),
            vec![
                b"\x1b[?62;22;52c".to_vec(),
                b"\x1b[>1;10;0c".to_vec(),
                version.into_bytes(),
                b"\x1b[0n".to_vec(),
                b"\x1b[?2004;1$y".to_vec(),
                b"\x1b[?25;2$y".to_vec(),
                b"\x1b[?9999;0$y".to_vec(),
            ]
        );
    }

    #[test]
    fn csi_with_unknown_intermediates_is_ignored() {
        let mut grid = TerminalGrid::new(4, 1);
        // modifyOtherKeys を有効にする CSI > 4 ; 2 m を、SGR（下線・薄字）として扱わない
        grid.feed_bytes(b"\x1b[>4;2mA");
        assert_eq!(
            *grid.cell(0, 0).unwrap(),
            Cell {
                ch: 'A',
                ..Cell::default()
            }
        );
    }

    #[test]
    fn decscusr_and_mode_12_set_cursor_style_and_blink() {
        let mut grid = TerminalGrid::new(4, 1);
        grid.feed_bytes(b"\x1b[6 q");
        assert_eq!(
            (grid.modes.cursor_style, grid.modes.cursor_blink),
            (Some(CursorStyle::Bar), Some(false))
        );
        grid.feed_bytes(b"\x1b[3 q");
        assert_eq!(
            (grid.modes.cursor_style, grid.modes.cursor_blink),
            (Some(CursorStyle::Underline), Some(true))
        );
        grid.feed_bytes(b"\x1b[?12l");
        assert_eq!(grid.modes.cursor_blink, Some(false));
        // 0 で設定の形に戻す
        grid.feed_bytes(b"\x1b[0 q");
        assert_eq!(
            (grid.modes.cursor_style, grid.modes.cursor_blink),
            (None, None)
        );
    }

    #[test]
    fn osc_sets_title_and_cwd() {
        let mut grid = TerminalGrid::new(4, 1);
        grid.feed_bytes(b"\x1b]2;vim; main.rs\x07\x1b]7;file://localhost/Users/me/my%20dir\x1b\\");
        assert_eq!(grid.title.as_deref(), Some("vim; main.rs"));
        assert_eq!(grid.cwd.as_deref(), Some("/Users/me/my dir"));
        grid.feed_bytes(b"\x1b]0;zsh\x07\x1b]7;not-a-file-uri\x07");
        let snap = grid.snapshot();
        assert_eq!((snap.title.as_deref(), snap.cwd), (Some("zsh"), None));
    }

    #[test]
    fn osc_8_links_cells_and_snapshot_keeps_only_visible_links() {
        let mut grid = TerminalGrid::new(10, 1);
        grid.feed_bytes(
            b"\x1b]8;id=a;https://example.com/a;b\x1b\\A\x1b[0mB\x1b]8;;\x1b\\C\x1b]8;;https://example.com/a;b\x07D",
        );
        let link = |col| grid.cell(col, 0).unwrap().link;
        // SGR 0 ではリンクを閉じない。同じ URI には同じ番号を使う
        assert_eq!(
            [link(0), link(1), link(2), link(3)],
            [Some(0), Some(0), None, Some(0)]
        );
        assert_eq!(grid.links, vec!["https://example.com/a;b".to_string()]);

        grid.feed_bytes(b"\r\x1b]8;;https://example.com/b\x07XYZW\x1b]8;;\x07");
        let snap = grid.snapshot();
        // 画面から消えた a は入らず、b が 0 番になる
        assert_eq!(snap.links, vec!["https://example.com/b".to_string()]);
        assert_eq!(snap.cells[0].link, Some(0));
    }

    #[test]
    fn osc_52_writes_clipboard_but_ignores_reads() {
        let mut grid = TerminalGrid::new(4, 1);
        grid.feed_bytes(b"\x1b]52;c;44GT44KT44Gr44Gh44Gv\x07");
        assert_eq!(grid.clipboard_write, Some((1, "こんにちは".to_string())));
        grid.feed_bytes(b"\x1b]52;c;?\x07\x1b]52;c;!!!\x07");
        assert_eq!(grid.clipboard_write.as_ref().map(|w| w.0), Some(1));
        assert!(grid.take_replies().is_empty());
        // NUL などは入れない（mux の JSON で膨らむ）。改行とタブは残す
        let data = BASE64.encode("a\0b\tc\nd\x1b");
        grid.feed_bytes(format!("\x1b]52;c;{data}\x07").as_bytes());
        assert_eq!(grid.clipboard_write, Some((2, "ab\tc\nd".to_string())));
    }

    #[test]
    fn combining_marks_per_cell_are_capped() {
        let mut grid = TerminalGrid::new(4, 1);
        let mut s = String::from("a");
        s.extend(std::iter::repeat_n('\u{301}', 500));
        grid.feed_bytes(s.as_bytes());
        let snap = grid.snapshot();
        let g = snap.cell_grapheme(&snap.cells[0]).unwrap();
        assert_eq!(g.chars().count(), MAX_GRAPHEME_CHARS);
        assert!(grid.graphemes.len() <= MAX_GRAPHEME_CHARS);
        assert_eq!(grid.cursor_col, 1);
    }

    #[test]
    fn rep_is_capped_to_screen_size() {
        let mut grid = TerminalGrid::new(10, 3);
        grid.feed_bytes(b"x\x1b[65535b");
        // 1 + 30 文字までしか書かないので、履歴へ押し出されるのは 1 行だけ
        assert!(grid.scrollback.len() <= 1);
        // 結合文字を繰り返しても 1 セルの文字列は上限で止まる
        let mut grid = TerminalGrid::new(10, 3);
        grid.feed_bytes("a\u{301}\x1b[65535b".as_bytes());
        let snap = grid.snapshot();
        let g = snap.cell_grapheme(&snap.cells[0]).unwrap();
        assert_eq!(g.chars().count(), MAX_GRAPHEME_CHARS);
    }

    #[test]
    fn grapheme_table_is_compacted_and_bounded() {
        let mut grid = TerminalGrid::new(4, 1);
        let marks: Vec<char> = (0x300..0x370).filter_map(char::from_u32).collect();
        // 毎回違う結合文字列を (0,0) に書き、古いものは画面から消える
        let total = MAX_GRAPHEMES + 5000;
        for i in 0..total {
            let s = format!(
                "\x1b[Ha{}{}{}",
                marks[i % marks.len()],
                marks[(i / marks.len()) % marks.len()],
                marks[i / (marks.len() * marks.len())]
            );
            grid.feed_bytes(s.as_bytes());
        }
        assert!(grid.graphemes.len() <= MAX_GRAPHEMES);
        assert_eq!(grid.graphemes.len(), grid.grapheme_ids.len());
        let snap = grid.snapshot();
        assert_eq!(
            snap.cell_grapheme(&snap.cells[0]).unwrap().chars().count(),
            4
        );
    }

    #[test]
    fn reset_frees_unused_links_and_graphemes() {
        let mut grid = TerminalGrid::new(10, 2);
        grid.feed_bytes("\x1b]8;;https://a.example\x07A\u{301}\x1b]8;;\x07\r\n".as_bytes());
        grid.feed_bytes("\x1b]8;;https://b.example\x07B\u{302}\x1b]8;;\x07".as_bytes());
        assert_eq!((grid.links.len(), grid.graphemes.len()), (2, 2));
        // 1 行目は履歴に押し出されてから ESC c で画面が消える。履歴のぶんは残す
        grid.feed_bytes(b"\r\n\x1bc");
        assert_eq!(grid.links, vec!["https://a.example".to_string()]);
        assert_eq!(grid.graphemes, vec!["A\u{301}".to_string()]);
        let (row, _) = &grid.scrollback[0];
        assert_eq!(row[0].link, Some(0));
        assert_eq!(row[0].grapheme_id, 1);
    }

    #[test]
    fn link_table_is_compacted_when_full() {
        let mut grid = TerminalGrid::new(4, 1);
        for i in 0..(MAX_LINKS + 100) {
            grid.feed_bytes(
                format!("\x1b[H\x1b]8;;https://e.example/{i}\x07A\x1b]8;;\x07").as_bytes(),
            );
        }
        assert!(grid.links.len() <= MAX_LINKS);
        let last = format!("https://e.example/{}", MAX_LINKS + 99);
        assert_eq!(grid.link_at(0, 0).map(|l| l.url), Some(last));
    }

    #[test]
    fn osc_8_ignores_overlong_uri() {
        let mut grid = TerminalGrid::new(4, 1);
        let uri = format!("https://e.example/{}", "a".repeat(MAX_LINK_URI_BYTES));
        grid.feed_bytes(format!("\x1b]8;;{uri}\x07A").as_bytes());
        assert_eq!(grid.cell(0, 0).unwrap().link, None);
        assert!(grid.links.is_empty());
    }

    #[test]
    fn osc_7_checks_host_and_length() {
        let host = Some("MyMac.local");
        let p = |uri: &str| parse_osc7_path(uri, host);
        assert_eq!(p("file:///tmp/a").as_deref(), Some("/tmp/a"));
        assert_eq!(p("file://localhost/tmp/a").as_deref(), Some("/tmp/a"));
        assert_eq!(p("file://mymac/tmp/a").as_deref(), Some("/tmp/a"));
        assert_eq!(p("file://MyMac.local/tmp/a").as_deref(), Some("/tmp/a"));
        assert_eq!(p("file://evil.example/tmp/a"), None);
        assert_eq!(parse_osc7_path("file://mymac/tmp/a", None), None);
        let long = format!("file:///{}", "a".repeat(MAX_CWD_BYTES));
        assert_eq!(p(&long), None);
    }

    #[test]
    fn title_strips_c1_and_bidi_controls() {
        let mut grid = TerminalGrid::new(4, 1);
        grid.feed_bytes("\x1b]2;a\u{202e}b\u{2066}c\u{9b}d\u{200f}e\x07".as_bytes());
        assert_eq!(grid.title.as_deref(), Some("abcde"));
    }

    #[test]
    fn osc_7501_message_is_capped() {
        let mut grid = TerminalGrid::new(4, 1);
        let msg = "あ".repeat(3_000);
        grid.feed_bytes(format!("\x1b]7501;working;{msg}\x07").as_bytes());
        let m = grid.agent_status.unwrap().message.unwrap();
        assert_eq!(m.chars().count(), crate::agent::MAX_AGENT_MESSAGE_CHARS);
    }

    fn row_text(grid: &TerminalGrid, row: usize) -> String {
        (0..grid.cols)
            .map(|col| grid.cell(col, row).unwrap().ch)
            .collect::<String>()
            .trim_end()
            .to_string()
    }

    #[test]
    fn autowrap_off_overwrites_last_column() {
        let mut grid = TerminalGrid::new(5, 2);
        grid.feed_bytes(b"\x1b[?7labcdefg");
        assert_eq!(row_text(&grid, 0), "abcdg");
        assert_eq!((grid.cursor_col, grid.cursor_row), (4, 0));
        grid.feed_bytes(b"\x1b[?7h\rabcdefg");
        assert_eq!(
            (row_text(&grid, 0), row_text(&grid, 1)),
            ("abcde".into(), "fg".into())
        );
    }

    #[test]
    fn insert_mode_shifts_text_right() {
        let mut grid = TerminalGrid::new(10, 1);
        grid.feed_bytes(b"abcdef\r\x1b[4hXY\x1b[4lZ");
        assert_eq!(row_text(&grid, 0), "XYZbcdef");
        grid.feed_bytes(b"\x1b[4$p\x1b[4h\x1b[4$p");
        assert_eq!(
            grid.take_replies(),
            vec![b"\x1b[4;2$y".to_vec(), b"\x1b[4;1$y".to_vec()]
        );
    }

    #[test]
    fn origin_mode_positions_cursor_inside_scroll_region() {
        let mut grid = TerminalGrid::new(10, 6);
        grid.feed_bytes(b"\x1b[2;4r\x1b[?6h");
        assert_eq!((grid.cursor_col, grid.cursor_row), (0, 1));
        grid.feed_bytes(b"\x1b[2;3H");
        assert_eq!((grid.cursor_col, grid.cursor_row), (2, 2));
        // スクロール範囲より下は範囲の下端に収める
        grid.feed_bytes(b"\x1b[9;1H");
        assert_eq!(grid.cursor_row, 3);
        grid.feed_bytes(b"\x1b[?6l");
        assert_eq!((grid.cursor_col, grid.cursor_row), (0, 0));
    }

    #[test]
    fn tab_stops_can_be_set_cleared_and_moved_between() {
        let mut grid = TerminalGrid::new(30, 1);
        grid.feed_bytes(b"\t");
        assert_eq!(grid.cursor_col, 8);
        grid.feed_bytes(b"\r\x1b[2I");
        assert_eq!(grid.cursor_col, 16);
        grid.feed_bytes(b"\x1b[Z");
        assert_eq!(grid.cursor_col, 8);
        // すべて消してから 3 列目にだけ置く
        grid.feed_bytes(b"\x1b[3g\r\x1b[3C\x1bH\r\t");
        assert_eq!(grid.cursor_col, 3);
        grid.feed_bytes(b"\t");
        assert_eq!(grid.cursor_col, 29);
        // 今の列のタブの位置だけを消す
        grid.feed_bytes(b"\r\x1b[3C\x1b[g\r\t");
        assert_eq!(grid.cursor_col, 29);
    }

    #[test]
    fn rep_repeats_last_printed_char() {
        let mut grid = TerminalGrid::new(10, 1);
        grid.feed_bytes(b"ab\x1b[3b\x1b(0q\x1b[2b");
        assert_eq!(row_text(&grid, 0), "abbbb───");
    }

    #[test]
    fn alt_screen_47_keeps_cursor_and_1048_saves_cursor() {
        let mut grid = TerminalGrid::new(10, 3);
        grid.feed_bytes(b"main\x1b[?47h");
        assert!(grid.modes.alt_screen);
        assert_eq!((grid.cursor_col, row_text(&grid, 0)), (4, String::new()));
        grid.feed_bytes(b"\r\nalt\x1b[?47l");
        assert_eq!(row_text(&grid, 0), "main");
        assert_eq!((grid.cursor_col, grid.cursor_row), (3, 1));
        grid.feed_bytes(b"\x1b[?1048h\x1b[3;8H\x1b[?1048l");
        assert_eq!((grid.cursor_col, grid.cursor_row), (3, 1));
        grid.feed_bytes(b"\x1b[?7$p\x1b[?6$p\x1b[?47$p");
        assert_eq!(
            grid.take_replies(),
            vec![
                b"\x1b[?7;1$y".to_vec(),
                b"\x1b[?6;2$y".to_vec(),
                b"\x1b[?47;2$y".to_vec()
            ]
        );
    }

    #[test]
    fn kitty_keyboard_flags_push_pop_set_query_per_screen() {
        let mut grid = TerminalGrid::new(4, 1);
        grid.feed_bytes(b"\x1b[>1u\x1b[>11u\x1b[?u");
        assert_eq!(grid.modes.kitty_keyboard, 11);
        grid.feed_bytes(b"\x1b[=4;2u");
        assert_eq!(grid.modes.kitty_keyboard, 15);
        grid.feed_bytes(b"\x1b[=8;3u");
        assert_eq!(grid.modes.kitty_keyboard, 7);
        grid.feed_bytes(b"\x1b[<u");
        assert_eq!(grid.modes.kitty_keyboard, 1);
        // 代替画面は別のスタック
        grid.feed_bytes(b"\x1b[?1049h");
        assert_eq!(grid.modes.kitty_keyboard, 0);
        grid.feed_bytes(b"\x1b[>31u\x1b[?1049l");
        assert_eq!(grid.modes.kitty_keyboard, 1);
        grid.feed_bytes(b"\x1b[<5u\x1b[?u");
        assert_eq!(grid.modes.kitty_keyboard, 0);
        assert_eq!(
            grid.take_replies(),
            vec![b"\x1b[?11u".to_vec(), b"\x1b[?0u".to_vec()]
        );
        // CSI u（記号なし）はカーソルを戻す命令のまま
        grid.feed_bytes(b"\x1b[sab\x1b[u");
        assert_eq!(grid.cursor_col, 0);
    }

    #[test]
    fn osc_133_marks_prompts_and_jumps_between_them() {
        let mut grid = TerminalGrid::new(10, 3);
        // 3 つのコマンドを打ち、それぞれ 2 行ずつ出力する
        for cmd in ["ls", "pwd", "date"] {
            grid.feed_bytes(b"\x1b]133;A\x07$ \x1b[1m\x1b]133;B\x07\x1b[0m");
            grid.feed_bytes(cmd.as_bytes());
            grid.feed_bytes(b"\r\n\x1b]133;C\x07out1\r\nout2\r\n\x1b]133;D;0\x07");
        }
        grid.feed_bytes(b"\x1b]133;A\x07$ ");
        // SGR 0 のあとも入力の印は残る
        assert_eq!(grid.scrollback[0].0[2].semantic, Semantic::Input);
        assert_eq!(grid.scrollback[1].0[0].semantic, Semantic::Output);

        let top_text = |grid: &TerminalGrid| {
            (0..grid.cols)
                .map(|c| grid.visible_cell(c, 0).unwrap().ch)
                .collect::<String>()
        };
        grid.jump_to_prompt(-1);
        assert!(top_text(&grid).starts_with("$ date"));
        grid.jump_to_prompt(-2);
        assert!(top_text(&grid).starts_with("$ ls"));
        // もう前には無いので動かない
        grid.jump_to_prompt(-1);
        assert!(top_text(&grid).starts_with("$ ls"));
        grid.jump_to_prompt(1);
        assert!(top_text(&grid).starts_with("$ pwd"));
        // 最後のプロンプトは画面の中にあるので、スクロールしていない状態に戻る
        grid.jump_to_prompt(5);
        assert_eq!(grid.scroll_offset, 0);
    }

    #[test]
    fn osc_133_c_to_d_records_finished_command() {
        let mut grid = TerminalGrid::new(10, 3);
        // C の無い D（空のコマンド）は記録しない
        grid.feed_bytes(b"\x1b]133;A\x07$ \x1b]133;B\x07\x1b]133;D;0\x07");
        assert_eq!(grid.command_finished, None);

        // 時刻は呼び出し側から渡すので、経過時間はちょうど渡した差になる
        let t0 = Instant::now();
        grid.feed_bytes_at(b"\x1b]133;C\x07", t0);
        grid.feed_bytes_at(b"\x1b]133;D;1\x07", t0 + Duration::from_secs(12));
        let (seq, code, took) = grid.snapshot().command_finished.unwrap();
        assert_eq!((seq, code), (1, Some(1)));
        assert_eq!(took, Duration::from_secs(12));

        // 終了コードが無くても記録する。D は一度だけ数える
        grid.feed_bytes(b"\x1b]133;C\x07\x1b]133;D\x07\x1b]133;D;0\x07");
        assert_eq!(grid.command_finished.map(|c| (c.0, c.1)), Some((2, None)));

        // D の来なかったコマンドは、次のプロンプトで捨てる
        grid.feed_bytes(b"\x1b]133;C\x07\x1b]133;A\x07\x1b]133;D;0\x07");
        assert_eq!(grid.command_finished.map(|c| c.0), Some(2));
    }

    #[test]
    fn osc_133_duration_saturates_when_clock_goes_backwards() {
        let mut grid = TerminalGrid::new(10, 3);
        let t0 = Instant::now();
        grid.feed_bytes_at(b"\x1b]133;C\x07", t0 + Duration::from_secs(5));
        grid.feed_bytes_at(b"\x1b]133;D;0\x07", t0);
        assert_eq!(grid.command_finished, Some((1, Some(0), Duration::ZERO)));
    }

    #[test]
    fn osc_7501_records_and_clears_agent_status() {
        let mut grid = TerminalGrid::new(20, 4);
        grid.feed_bytes("\x1b]7501;working;今日の予定を立てています\x07".as_bytes());
        let st = grid.snapshot().agent_status.unwrap();
        assert_eq!(st.status, crate::agent::AgentStatus::Running);
        assert_eq!(st.message.as_deref(), Some("今日の予定を立てています"));

        grid.feed_bytes(b"\x1b]7501;blocked\x07");
        assert_eq!(
            grid.snapshot().agent_status.unwrap().status,
            crate::agent::AgentStatus::Ask
        );

        grid.feed_bytes(b"\x1b]7501;clear\x07");
        assert_eq!(grid.snapshot().agent_status, None);

        // シェルプロンプト (OSC 133;A) に戻ったら残った OSC 7501 もクリアする
        grid.feed_bytes(b"\x1b]7501;working\x07\x1b]133;A\x07");
        assert_eq!(grid.snapshot().agent_status, None);
    }

    #[test]
    fn reported_agent_status_bumps_generation_and_clears_on_prompt() {
        let mut grid = TerminalGrid::new(20, 4);
        let before = grid.generation;
        grid.set_agent_status(Some(crate::agent::OscAgentState {
            status: crate::agent::AgentStatus::Ask,
            message: Some("承認待ち".to_string()),
            kind_hint: Some("claude".to_string()),
        }));
        assert_ne!(grid.generation, before, "再判定のため generation を進める");
        assert_eq!(
            grid.snapshot().agent_status.unwrap().status,
            crate::agent::AgentStatus::Ask
        );

        // シェルプロンプト (OSC 133;A) に戻ったら直接報告された状態もクリアする
        grid.feed_bytes(b"\x1b]133;A\x07");
        assert_eq!(grid.snapshot().agent_status, None);
    }

    #[test]
    fn pty_enter_transitions_ask_status_back_to_running() {
        let mut grid = TerminalGrid::new(20, 4);
        grid.set_agent_status(Some(crate::agent::OscAgentState {
            status: crate::agent::AgentStatus::Ask,
            message: Some("承認待ち".to_string()),
            kind_hint: Some("claude".to_string()),
        }));
        let gen_ask = grid.generation;

        // Enter 以外の入力や Shift+Enter では ASK のまま
        assert!(!grid.on_pty_input(b"y"));
        assert!(!grid.on_pty_input(b"\x1b[13;2u"));
        assert_eq!(grid.generation, gen_ask);
        assert_eq!(
            grid.snapshot().agent_status.unwrap().status,
            crate::agent::AgentStatus::Ask
        );

        // Enter 送信で Running に戻り、古い Ask 用サマリーは消える
        assert!(grid.on_pty_input(b"\r"));
        assert_ne!(grid.generation, gen_ask);
        let st = grid.snapshot().agent_status.unwrap();
        assert_eq!(st.status, crate::agent::AgentStatus::Running);
        assert_eq!(st.message, None);
        assert_eq!(st.kind_hint.as_deref(), Some("claude"));

        // Running / Waiting / None では Enter を送っても変化しない
        let gen_run = grid.generation;
        assert!(!grid.on_pty_input(b"\r"));
        assert_eq!(grid.generation, gen_run);

        grid.set_agent_status(Some(crate::agent::OscAgentState {
            status: crate::agent::AgentStatus::Waiting,
            message: None,
            kind_hint: None,
        }));
        assert!(!grid.on_pty_input(b"\r"));
    }

    #[test]
    fn bell_and_osc_9_777_notifications() {
        let mut grid = TerminalGrid::new(4, 1);
        // OSC の終わりの BEL はベルとして数えない
        grid.feed_bytes(b"\x07a\x07\x1b]2;title\x07");
        assert_eq!(grid.bell_seq, 2);
        grid.feed_bytes("\x1b]9;ビルドが終わりました\x07".as_bytes());
        assert_eq!(
            grid.notification,
            Some((1, String::new(), "ビルドが終わりました".to_string()))
        );
        // ConEmu の進み具合 (OSC 9 ; 4) は通知にしない
        grid.feed_bytes(b"\x1b]9;4;1;50\x07");
        assert_eq!(grid.notification.as_ref().map(|n| n.0), Some(1));
        grid.feed_bytes("\x1b]777;notify;テスト;本文; 続き\x1b\\".as_bytes());
        let snap = grid.snapshot();
        assert_eq!(
            snap.notification,
            Some((2, "テスト".to_string(), "本文; 続き".to_string()))
        );
        assert_eq!(snap.bell_seq, 2);
    }

    #[test]
    fn decckm_toggles_app_cursor_keys() {
        let mut grid = TerminalGrid::new(4, 1);
        grid.feed_bytes(b"\x1b[?1h");
        assert!(grid.snapshot().modes.app_cursor_keys);
        grid.feed_bytes(b"\x1b[?1l");
        assert!(!grid.modes.app_cursor_keys);
    }

    #[test]
    fn sgr_sets_and_clears_text_attributes() {
        let mut grid = TerminalGrid::new(10, 1);
        grid.feed_bytes(b"\x1b[1;2;3;4;7;8;9;53mA\x1b[22;23;24;27;28;29;55mB");
        let a = *grid.cell(0, 0).unwrap();
        assert!(
            a.bold
                && a.dim
                && a.italic
                && a.reverse
                && a.invisible
                && a.strikethrough
                && a.overline
        );
        assert_eq!(a.underline, Underline::Single);
        assert_eq!(
            *grid.cell(1, 0).unwrap(),
            Cell {
                ch: 'B',
                ..Cell::default()
            }
        );

        grid.feed_bytes(b"\r\x1b[4:3mC\x1b[21mD\x1b[4:0mE\x1b[4:5mF");
        let underline = |col| grid.cell(col, 0).unwrap().underline;
        assert_eq!(
            [underline(0), underline(1), underline(2), underline(3)],
            [
                Underline::Curly,
                Underline::Double,
                Underline::None,
                Underline::Dashed
            ]
        );
    }

    #[test]
    fn sgr_reads_colon_and_semicolon_extended_colors() {
        let mut grid = TerminalGrid::new(10, 1);
        grid.feed_bytes(
            b"\x1b[38:2::10:20:30mA\x1b[38:2:1:2:3mB\x1b[38:5:200mC\x1b[58;5;196mD\x1b[58:2::4:5:6;59mE",
        );
        let cell = |col| *grid.cell(col, 0).unwrap();
        assert_eq!(
            cell(0).fg,
            Color::Rgb(Rgb {
                r: 10,
                g: 20,
                b: 30
            })
        );
        assert_eq!(cell(1).fg, Color::Rgb(Rgb { r: 1, g: 2, b: 3 }));
        assert_eq!(cell(2).fg, Color::Indexed(200));
        assert_eq!(cell(3).underline_color, Color::Indexed(196));
        // 58 のあとの 59 で下線の色を既定に戻す
        assert_eq!(cell(4).underline_color, Color::Default);
    }

    #[test]
    fn extracts_selected_text_across_lines() {
        let mut grid = TerminalGrid::new(10, 3);
        grid.feed_bytes(b"hello\r\nworld");
        assert_eq!(grid.extract_text((1, 0), (3, 1)), "ello\nworl");
    }

    #[test]
    fn soft_wrapped_long_line_extracts_without_newline() {
        let url = "https://example.com/a/very/long/path?query=1";
        let mut grid = TerminalGrid::new(10, 8);
        grid.feed_bytes(url.as_bytes());
        assert_eq!(grid.cursor_row, 4);
        assert_eq!(grid.extract_text((0, 0), (3, 4)), url);
        assert_eq!(grid.snapshot().extract_text((0, 0), (3, 4)), url);
        // 途中から選んでも改行は入らない
        assert_eq!(grid.extract_text((8, 0), (2, 1)), "examp");
    }

    #[test]
    fn soft_wrap_keeps_space_at_wrap_boundary() {
        // "echo hello" の直後で折り返し、行末に空白が来る
        let mut grid = TerminalGrid::new(11, 3);
        grid.feed_bytes(b"echo hello world");
        assert_eq!(grid.extract_text((0, 0), (4, 1)), "echo hello world");
        assert_eq!(
            grid.snapshot().extract_text((0, 0), (4, 1)),
            "echo hello world"
        );
    }

    #[test]
    fn explicit_newlines_and_full_width_lines_stay_separate() {
        let mut grid = TerminalGrid::new(5, 4);
        // ちょうど 5 文字のあとの CRLF は折り返しではない
        grid.feed_bytes(b"abcde\r\nfg\r\nhij");
        assert_eq!(grid.extract_text((0, 0), (2, 2)), "abcde\nfg\nhij");
        assert_eq!(
            grid.snapshot().extract_text((0, 0), (2, 2)),
            "abcde\nfg\nhij"
        );
    }

    #[test]
    fn soft_wrapped_wide_chars_extract_without_padding() {
        // 3 列目で「う」が入りきらず次の行へ。右端の空き 1 列は詰める
        let mut grid = TerminalGrid::new(5, 3);
        grid.feed_bytes("あいうえ".as_bytes());
        assert_eq!(grid.cell(0, 1).unwrap().ch, 'う');
        assert_eq!(grid.extract_text((0, 0), (3, 1)), "あいうえ");
        assert_eq!(grid.snapshot().extract_text((0, 0), (3, 1)), "あいうえ");
        // ちょうど右端まで埋まった全角の行も改行なしでつながる
        let mut grid = TerminalGrid::new(4, 3);
        grid.feed_bytes("あいう".as_bytes());
        assert_eq!(grid.extract_text((0, 0), (1, 1)), "あいう");
    }

    #[test]
    fn erase_and_reset_clear_soft_wrap() {
        let mut grid = TerminalGrid::new(5, 3);
        grid.feed_bytes(b"abcdefg");
        assert!(grid.row_wrapped[0]);
        // 行の右を消すと、その行は次の行へ続かない
        grid.feed_bytes(b"\x1b[1;3H\x1b[K");
        assert!(!grid.row_wrapped[0]);
        assert_eq!(grid.extract_text((0, 0), (1, 1)), "ab\nfg");

        // 最下行で折り返すと 1 行スクロールし、つながりも一緒に上へずれる
        grid.feed_bytes(b"\x1b[3;1Habcdefg");
        assert_eq!(grid.row_wrapped, vec![false, true, false]);
        assert_eq!(grid.extract_text((0, 1), (1, 2)), "abcdefg");
        grid.feed_bytes(b"\x1bc");
        assert!(grid.row_wrapped.iter().all(|w| !w));
    }

    #[test]
    fn soft_wrap_flag_follows_scrollback() {
        let mut grid = TerminalGrid::new(5, 2);
        grid.feed_bytes(b"abcdefghij\r\nxy");
        // CRLF で 1 行スクロールし、折り返し元の abcde は履歴へ入る
        grid.scroll_up(1);
        assert_eq!(grid.extract_text((0, 0), (4, 1)), "abcdefghij");
        assert_eq!(grid.snapshot().extract_text((0, 0), (4, 1)), "abcdefghij");
    }

    #[test]
    fn resize_reflow_keeps_soft_wrapped_line_joined() {
        let mut grid = TerminalGrid::new(10, 6);
        grid.feed_bytes(b"0123456789abcde\r\n> ");
        // 狭くすると 4 行に分かれ、つながりは保たれる
        grid.resize(4, 6);
        assert_eq!(grid.cell(0, 4).unwrap().ch, '>');
        assert_eq!(grid.extract_text((0, 0), (2, 3)), "0123456789abcde");
        // 広げると 1 行に戻る
        grid.resize(20, 6);
        assert_eq!(grid.extract_text((0, 0), (19, 0)), "0123456789abcde");
        assert_eq!(grid.cell(0, 1).unwrap().ch, '>');
        assert_eq!((grid.cursor_col, grid.cursor_row), (2, 1));
        assert!(!grid.row_wrapped[0]);

        // 全角の折り返しも詰めて並べ直す
        let mut grid = TerminalGrid::new(5, 4);
        grid.feed_bytes("あいうえ".as_bytes());
        grid.resize(3, 4);
        assert_eq!(grid.extract_text((0, 0), (1, 3)), "あいうえ");
        grid.resize(8, 4);
        assert_eq!(grid.extract_text((0, 0), (7, 0)), "あいうえ");
    }

    #[test]
    fn wide_chars_occupy_two_cells_and_dch_ich_work() {
        let mut grid = TerminalGrid::new(10, 2);
        grid.feed_bytes("あa".as_bytes());
        assert_eq!(grid.cell(0, 0).unwrap().ch, 'あ');
        assert_eq!(grid.cell(1, 0).unwrap().ch, '\0');
        assert_eq!(grid.cell(2, 0).unwrap().ch, 'a');
        assert_eq!(grid.cursor_col, 3);
        assert_eq!(grid.extract_text((0, 0), (2, 0)), "あa");

        // DCH (CSI P) deletes at cursor and shifts left
        grid.feed_bytes(b"\r\x1b[2P");
        assert_eq!(grid.cell(0, 0).unwrap().ch, 'a');
    }

    #[test]
    fn resize_clamps_extreme_dimensions_safely() {
        let mut grid = TerminalGrid::new(10, 5);
        grid.resize(usize::MAX, usize::MAX);
        assert_eq!(grid.cols, 1000);
        assert_eq!(grid.rows, 1000);
        grid.resize(0, 0);
        assert_eq!(grid.cols, 1);
        assert_eq!(grid.rows, 1);
    }

    #[test]
    fn pending_replies_is_bounded_when_unconsumed() {
        let mut grid = TerminalGrid::new(10, 5);
        for _ in 0..400 {
            grid.feed_bytes(b"\x1b[6n");
        }
        assert!(grid.pending_replies.len() <= 256);
    }

    #[test]
    fn resize_reflows_long_lines_and_keeps_cursor_aligned_with_prompt() {
        let mut grid = TerminalGrid::new(20, 6);
        grid.feed_bytes(b"0123456789abcdefghij\r\n> ");
        assert_eq!((grid.cursor_col, grid.cursor_row), (2, 1));
        assert_eq!(grid.cell(0, 1).unwrap().ch, '>');

        // SplitRight (width halved from 20 -> 10): row 0 wraps into 2 rows, so `> ` moves to row 2
        grid.resize(10, 6);
        assert_eq!(grid.cell(0, 2).unwrap().ch, '>');
        assert_eq!((grid.cursor_col, grid.cursor_row), (2, 2));

        // Typing after resize prints right next to `> ` on row 2
        grid.feed_bytes(b"ls");
        assert_eq!(grid.extract_text((0, 2), (4, 2)), "> ls");
    }

    #[test]
    fn resize_vertical_shrink_scrolls_top_rows_to_preserve_cursor_row() {
        let mut grid = TerminalGrid::new(10, 6);
        grid.feed_bytes(b"line1\r\nline2\r\nline3\r\nline4\r\n> ");
        assert_eq!((grid.cursor_col, grid.cursor_row), (2, 4));

        // SplitDown (height halved from 6 -> 3): top rows scroll into scrollback and `> ` stays on bottom row 2
        grid.resize(10, 3);
        assert_eq!(grid.scrollback.len(), 2);
        assert_eq!(grid.cell(0, 2).unwrap().ch, '>');
        assert_eq!((grid.cursor_col, grid.cursor_row), (2, 2));
    }

    #[test]
    fn reverse_index_and_scroll_commands_keep_cursor_aligned() {
        let mut grid = TerminalGrid::new(10, 4);
        grid.feed_bytes(b"\r\n> \r\nstatus\x1bM\r\x1b[2Cok");
        assert_eq!(grid.extract_text((0, 1), (4, 1)), "> ok");
    }

    #[test]
    fn snapshot_extract_text_matches_grid_and_alt_screen_resets_scroll() {
        let mut grid = TerminalGrid::new(10, 3);
        grid.feed_bytes(b"line1\r\nline2\r\nline3\r\nline4");
        assert_eq!(grid.scrollback.len(), 1);
        grid.scroll_up(1);
        assert_eq!(grid.scroll_offset, 1);

        let snap = grid.snapshot();
        assert_eq!(snap.extract_text((0, 0), (4, 1)), "line1\nline2");
        assert_eq!(snap.extract_text((4, 1), (0, 0)), "line1\nline2");

        // 代替画面へ入ると scroll_offset が 0 に戻り、代替画面中は scroll_up が無効
        grid.feed_bytes(b"\x1b[?1049h");
        assert_eq!(grid.scroll_offset, 0);
        grid.scroll_up(1);
        assert_eq!(grid.scroll_offset, 0);
    }

    #[test]
    fn preserves_emoji_variation_selector_zwj_and_flags() {
        let mut grid = TerminalGrid::new(20, 2);
        grid.feed_bytes("⚙️👨\u{200d}💻🇯🇵A".as_bytes());
        let snap = grid.snapshot();
        assert_eq!(snap.cell_grapheme(&snap.cells[0]), Some("⚙️"));
        assert_eq!(snap.cells[1].ch, '\0');
        assert_eq!(snap.cell_grapheme(&snap.cells[2]), Some("👨\u{200d}💻"));
        assert_eq!(snap.cells[3].ch, '\0');
        assert_eq!(snap.cell_grapheme(&snap.cells[4]), Some("🇯🇵"));
        assert_eq!(snap.cells[5].ch, '\0');
        assert_eq!(snap.cells[6].ch, 'A');
        assert_eq!(snap.extract_text((0, 0), (6, 0)), "⚙️👨\u{200d}💻🇯🇵A");
    }
}
