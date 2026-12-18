//! セル・色・カーソル形状など、grid / config / url が共有する基本型（葉モジュール。crate 内の他モジュールに依存しない）

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

/// セルの色。番号と既定色は描画のときにテーマで RGB に決めるため、テーマを変えると表示済みの文字の色も変わる
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Color {
    /// テーマの前景色・背景色（背景は塗らない）
    #[default]
    Default,
    /// パレットの番号（0〜255）
    Indexed(u8),
    Rgb(Rgb),
}

/// 下線の種類 (SGR 4 / 4:N / 21)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Underline {
    #[default]
    None,
    Single,
    Double,
    Curly,
    Dotted,
    Dashed,
}

fn is_default<T: Default + PartialEq>(v: &T) -> bool {
    *v == T::default()
}

// NOTE: server からは毎回全セルを JSON で送るため、既定値の項目は書き出さずに小さくする
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cell {
    pub ch: char,
    #[serde(default, skip_serializing_if = "is_default")]
    pub fg: Color,
    #[serde(default, skip_serializing_if = "is_default")]
    pub bg: Color,
    #[serde(default, skip_serializing_if = "is_default")]
    pub bold: bool,
    /// 薄字 (SGR 2)
    #[serde(default, skip_serializing_if = "is_default")]
    pub dim: bool,
    #[serde(default, skip_serializing_if = "is_default")]
    pub italic: bool,
    #[serde(default, skip_serializing_if = "is_default")]
    pub underline: Underline,
    /// 下線の色 (SGR 58)。既定色なら文字色で引く
    #[serde(default, skip_serializing_if = "is_default")]
    pub underline_color: Color,
    /// 反転表示 (SGR 7)。前景と背景は描画のときに入れ替える
    #[serde(default, skip_serializing_if = "is_default")]
    pub reverse: bool,
    /// 非表示 (SGR 8)。文字を描かない
    #[serde(default, skip_serializing_if = "is_default")]
    pub invisible: bool,
    #[serde(default, skip_serializing_if = "is_default")]
    pub strikethrough: bool,
    /// 上線 (SGR 53)
    #[serde(default, skip_serializing_if = "is_default")]
    pub overline: bool,
    /// OSC 8 のリンク。grid では grid.links、GridSnapshot では snapshot.links の番号
    #[serde(default, skip_serializing_if = "is_default")]
    pub link: Option<u32>,
    /// シェル連携 (OSC 133) で知らされた、プロンプト・入力・出力のどれか
    /// NOTE: プロンプト間の移動は grid の中で済むので、server からアプリへは送らない
    #[serde(skip)]
    pub semantic: Semantic,
    /// 結合文字・異体字セレクタ・ZWJ 等を含むセルの拡張文字列番号 (1 始まり、0 は単一 ch のみ)
    #[serde(default, skip_serializing_if = "is_default")]
    pub grapheme_id: u32,
}

/// シェル連携 (OSC 133) でのセルの役割
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Semantic {
    /// コマンドの出力（印の無いところも含む）
    #[default]
    Output,
    Prompt,
    /// プロンプトのあとに打ったコマンド
    Input,
}

impl Default for Cell {
    fn default() -> Self {
        Self {
            ch: ' ',
            fg: Color::Default,
            bg: Color::Default,
            bold: false,
            dim: false,
            italic: false,
            underline: Underline::None,
            underline_color: Color::Default,
            reverse: false,
            invisible: false,
            strikethrough: false,
            overline: false,
            link: None,
            semantic: Semantic::Output,
            grapheme_id: 0,
        }
    }
}

/// カーソルの形（Ghostty の cursor-style と同じ値）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CursorStyle {
    #[default]
    Block,
    Bar,
    Underline,
    /// 塗りつぶさない枠だけのブロック
    BlockHollow,
}

/// OSC 4 / 10 / 11 / 12 で変えた色。テーマの色より優先し、OSC 104 / 110 / 111 / 112 で戻す
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColorOverrides {
    pub palette: BTreeMap<u8, [u8; 3]>,
    pub fg: Option<[u8; 3]>,
    pub bg: Option<[u8; 3]>,
    pub cursor: Option<[u8; 3]>,
}

/// 既定の256色。0〜15 は TokyoNight Moon、16〜231 は 6x6x6 の色の立方体、232〜255 はグレー（xterm と同じ計算）
pub const DEFAULT_PALETTE: [[u8; 3]; 256] = {
    const BASE: [[u8; 3]; 16] = [
        [0x1b, 0x1d, 0x2b], // Black
        [0xff, 0x75, 0x7f], // Red
        [0xc3, 0xe8, 0x8d], // Green
        [0xff, 0xc7, 0x77], // Yellow
        [0x82, 0xaa, 0xff], // Blue
        [0xc0, 0x99, 0xff], // Magenta
        [0x86, 0xe1, 0xfc], // Cyan
        [0x82, 0x8b, 0xb8], // White
        [0x44, 0x4a, 0x73], // Bright Black
        [0xff, 0x8d, 0x94], // Bright Red
        [0xc7, 0xfb, 0x6d], // Bright Green
        [0xff, 0xd8, 0xab], // Bright Yellow
        [0x9a, 0xb8, 0xff], // Bright Blue
        [0xca, 0xab, 0xff], // Bright Magenta
        [0xb2, 0xeb, 0xff], // Bright Cyan
        [0xc8, 0xd3, 0xf5], // Bright White
    ];
    const fn cube(v: usize) -> u8 {
        if v == 0 { 0 } else { (55 + v * 40) as u8 }
    }
    let mut p = [[0u8; 3]; 256];
    let mut i = 0;
    while i < 16 {
        p[i] = BASE[i];
        i += 1;
    }
    let mut n = 0;
    while n < 216 {
        p[16 + n] = [cube(n / 36), cube((n % 36) / 6), cube(n % 6)];
        n += 1;
    }
    let mut g = 0;
    while g < 24 {
        let v = (8 + g * 10) as u8;
        p[232 + g] = [v, v, v];
        g += 1;
    }
    p
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_cell_serializes_only_its_char() {
        // server は毎回全セルを送るので、既定値の項目は JSON に出さない
        assert_eq!(
            serde_json::to_string(&Cell::default()).unwrap(),
            r#"{"ch":" "}"#
        );
        let cell = Cell {
            fg: Color::Indexed(3),
            ..Cell::default()
        };
        let back: Cell = serde_json::from_str(&serde_json::to_string(&cell).unwrap()).unwrap();
        assert_eq!(back, cell);
    }

    #[test]
    fn default_palette_matches_xterm_cube_and_grays() {
        assert_eq!(DEFAULT_PALETTE[16], [0, 0, 0]);
        assert_eq!(DEFAULT_PALETTE[231], [255, 255, 255]);
        assert_eq!(DEFAULT_PALETTE[232], [8, 8, 8]);
        assert_eq!(DEFAULT_PALETTE[255], [238, 238, 238]);
    }
}
