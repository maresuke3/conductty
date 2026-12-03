//! `conductty theme` の TUI テーマピッカー（依存クレートなし、stty + ANSI エスケープのみ）

use std::io::{self, Read, Write};
use std::process::{Command, Stdio};

use term_core::config::{ResolvedTheme, THEME_PRESETS, resolve_theme_preset};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PickerKey {
    Next,
    Prev,
    Accept,
    Cancel,
    Other,
}

/// 1 回の read で届いたバイト列をキー列に分解する（キーリピートで複数キーがまとめて届くため）
// shortcut: ESC シーケンスが read 境界で分割されると Esc 扱いになる。SSH 越しで問題になれば待ち合わせを入れる
fn parse_keys(mut buf: &[u8]) -> Vec<PickerKey> {
    let mut keys = Vec::new();
    while let Some(&b) = buf.first() {
        let (key, len) = match buf {
            [0x1b, b'[' | b'O', b'A', ..] => (PickerKey::Prev, 3),
            [0x1b, b'[' | b'O', b'B', ..] => (PickerKey::Next, 3),
            [0x1b, b'[' | b'O', _, ..] => (PickerKey::Other, 3),
            _ => {
                let key = match b {
                    b'j' | 0x0e | 0x0a => PickerKey::Next, // j / Ctrl+n / Ctrl+j
                    b'k' | 0x10 | 0x0b => PickerKey::Prev, // k / Ctrl+p / Ctrl+k
                    b'\r' => PickerKey::Accept,
                    0x1b | b'q' | 0x03 => PickerKey::Cancel, // Esc / q / Ctrl+c
                    _ => PickerKey::Other,
                };
                (key, 1)
            }
        };
        keys.push(key);
        buf = &buf[len..];
    }
    keys
}

fn color_chips(t: &ResolvedTheme) -> String {
    let mut s: String = [t.bg, t.fg, t.accent, t.cursor]
        .iter()
        .map(|[r, g, b]| format!("\x1b[48;2;{r};{g};{b}m  "))
        .collect();
    s.push_str("\x1b[0m");
    s
}

fn row(name: &str, cursor: bool, current: bool) -> String {
    let chips = resolve_theme_preset(name)
        .map(|(_, t)| color_chips(&t))
        .unwrap_or_default();
    let cursor = if cursor { '>' } else { ' ' };
    let mark = if current { '*' } else { ' ' };
    format!("{cursor} {mark} {name:<18} {chips}")
}

pub fn print_list(current: &str) {
    let current_canonical = resolve_theme_preset(current).map(|(n, _)| n);
    println!("Available themes (current: {current}):");
    for name in THEME_PRESETS {
        println!("{}", row(name, false, current_canonical == Some(*name)));
    }
}

fn stty(args: &[&str]) -> io::Result<()> {
    let status = Command::new("stty").args(args).status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("stty {} failed", args.join(" "))))
    }
}

/// 端末を 1 文字入力 + 代替スクリーンにし、Drop で必ず元に戻す
struct TermGuard {
    saved: String,
}

impl TermGuard {
    fn enter() -> io::Result<Self> {
        // output() は既定で stdin を継承しないため明示する（stty は stdin の端末を操作する）
        let out = Command::new("stty")
            .arg("-g")
            .stdin(Stdio::inherit())
            .output()?;
        if !out.status.success() {
            return Err(io::Error::other("stty -g failed"));
        }
        let guard = Self {
            saved: String::from_utf8_lossy(&out.stdout).trim().to_string(),
        };
        // -isig: Ctrl+c を SIGINT でなくキーとして受けて復元処理を通す / -icrnl: Enter(\r) と Ctrl+j(\n) を区別する
        stty(&[
            "-echo", "-icanon", "-isig", "-icrnl", "min", "1", "time", "0",
        ])?;
        let mut out = io::stdout();
        out.write_all(b"\x1b[?1049h\x1b[?25l")?;
        out.flush()?;
        Ok(guard)
    }
}

impl Drop for TermGuard {
    fn drop(&mut self) {
        let mut out = io::stdout();
        let _ = out.write_all(b"\x1b[?25h\x1b[?1049l");
        let _ = out.flush();
        let _ = stty(&[&self.saved]);
    }
}

fn terminal_size() -> (usize, usize) {
    let Ok(out) = Command::new("stty")
        .arg("size")
        .stdin(Stdio::inherit())
        .output()
    else {
        return (80, 24);
    };
    if !out.status.success() {
        return (80, 24);
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut parts = text.split_whitespace();
    let rows = parts.next().and_then(|s| s.parse().ok()).unwrap_or(24);
    let cols = parts.next().and_then(|s| s.parse().ok()).unwrap_or(80);
    (cols.max(40), rows.max(12))
}

fn fg_rgb(c: [u8; 3]) -> String {
    format!("\x1b[38;2;{};{};{}m", c[0], c[1], c[2])
}

fn bg_rgb(c: [u8; 3]) -> String {
    format!("\x1b[48;2;{};{};{}m", c[0], c[1], c[2])
}

fn hex_str(c: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

/// 文字列を表示幅 `width` に切り詰め/スペース埋めする（ASCII + 一部記号向け）
fn pad_plain(s: &str, width: usize) -> String {
    let count = s.chars().count();
    if count >= width {
        s.chars().take(width).collect()
    } else {
        let mut out = String::with_capacity(s.len() + (width - count));
        out.push_str(s);
        for _ in 0..(width - count) {
            out.push(' ');
        }
        out
    }
}

/// `ghostty +list-themes` 風の右ペインプレビュー行を生成する
fn render_preview_lines(name: &str, t: &ResolvedTheme, width: usize) -> Vec<String> {
    let w = width.max(36);
    let bg = bg_rgb(t.bg);
    let fg = fg_rgb(t.fg);
    let p = &t.palette;

    let wrap_line = |content: &str, visible_len: usize| -> String {
        let pad = w.saturating_sub(visible_len);
        format!("{bg}{fg}{content}{bg}{}{}\x1b[0m", " ".repeat(pad), "")
    };

    let mut lines = Vec::new();
    // 1. タイトル & 色サマリー
    let title = format!(" {name}");
    lines.push(wrap_line(
        &format!("{}\x1b[1m{title}\x1b[22m", fg_rgb(t.accent)),
        title.chars().count(),
    ));
    let meta = format!(
        " bg {}  fg {}  cursor {}",
        hex_str(t.bg),
        hex_str(t.fg),
        hex_str(t.cursor)
    );
    let meta_trimmed: String = meta.chars().take(w).collect();
    lines.push(wrap_line(
        &format!("{}{meta_trimmed}", fg_rgb(p[8])),
        meta_trimmed.chars().count(),
    ));
    lines.push(wrap_line("", 0));

    // 2. 16色パレットスウォッチ (0..7 と 8..15)
    for (label, range) in [(" Normal ", 0..8), (" Bright ", 8..16)] {
        let mut row_str = format!("{}{label}", fg_rgb(p[7]));
        let mut vis = label.chars().count();
        for i in range {
            row_str.push_str(&bg_rgb(p[i]));
            row_str.push_str("   ");
            vis += 3;
            if i + 1 < 16 {
                row_str.push_str(&bg);
                row_str.push(' ');
                vis += 1;
            }
        }
        lines.push(wrap_line(&row_str, vis));
    }
    lines.push(wrap_line("", 0));

    // 3. サンプル端末出力（プロンプト・Git・コード・選択・カーソル）
    let prompt = format!(
        " {}~/work/conductty{} {}main{} {}❯{} git status -s",
        fg_rgb(p[4]),
        fg,
        fg_rgb(p[5]),
        fg,
        fg_rgb(t.accent),
        fg,
    );
    let prompt_vis = " ~/work/conductty main ❯ git status -s".chars().count();
    lines.push(wrap_line(&prompt, prompt_vis));

    let st1 = format!(
        "  {}M{}  crates/term-app/src/theme_picker.rs",
        fg_rgb(p[3]),
        fg
    );
    lines.push(wrap_line(
        &st1,
        "  M  crates/term-app/src/theme_picker.rs".chars().count(),
    ));

    let st2 = format!("  {}A{}  themes/cyberpunk.toml", fg_rgb(p[2]), fg);
    lines.push(wrap_line(
        &st2,
        "  A  themes/cyberpunk.toml".chars().count(),
    ));

    let st3 = format!("  {}D{}  old/legacy.rs", fg_rgb(p[1]), fg);
    lines.push(wrap_line(&st3, "  D  old/legacy.rs".chars().count()));
    lines.push(wrap_line("", 0));

    let code1 = format!(
        " {}fn{} {}main{}() {{ {}println!{}({}\"Hello, {name}!\"{}{}); }}",
        fg_rgb(p[5]),
        fg,
        fg_rgb(p[4]),
        fg,
        fg_rgb(p[6]),
        fg,
        fg_rgb(p[2]),
        fg,
        "",
    );
    let code1_vis = format!(" fn main() {{ println!(\"Hello, {name}!\"); }}");
    lines.push(wrap_line(&code1, code1_vis.chars().count()));

    let sel_bg = t.selection_bg.unwrap_or(p[4]);
    let sel_fg = t.selection_fg.unwrap_or(t.fg);
    let cur_fg = t.cursor_text.unwrap_or(t.bg);
    let sel_line = format!(
        " {}{} selected text {}{}  {}{}cursor{} ",
        bg_rgb(sel_bg),
        fg_rgb(sel_fg),
        bg,
        fg,
        bg_rgb(t.cursor),
        fg_rgb(cur_fg),
        bg,
    );
    lines.push(wrap_line(
        &sel_line,
        "  selected text   cursor ".chars().count(),
    ));

    lines
}

fn draw(idx: usize, current: Option<&str>) -> io::Result<()> {
    let (cols, rows) = terminal_size();
    let mut s = String::from(
        "\x1b[HSelect theme  (j/k ↑/↓: preview, Enter: save, Esc/q: cancel)\x1b[K\r\n\x1b[K\r\n",
    );

    if cols >= 72 {
        let left_w = 24usize;
        let preview_w = cols.saturating_sub(left_w + 3).max(36);
        let body_rows = rows.saturating_sub(3).max(8);
        let preview_theme = resolve_theme_preset(THEME_PRESETS[idx])
            .map(|(_, t)| t)
            .unwrap_or_default();
        let preview_lines = render_preview_lines(THEME_PRESETS[idx], &preview_theme, preview_w);

        // 左リストが画面高さを超える場合はカーソル中心にスクロール
        let total = THEME_PRESETS.len();
        let start = if total <= body_rows {
            0
        } else {
            idx.saturating_sub(body_rows / 2)
                .min(total.saturating_sub(body_rows))
        };
        let list_rows = total.min(body_rows);
        let line_count = list_rows.max(preview_lines.len()).min(body_rows);

        for row_idx in 0..line_count {
            if row_idx < list_rows {
                let i = start + row_idx;
                let name = THEME_PRESETS[i];
                let cursor = if i == idx { '>' } else { ' ' };
                let mark = if current == Some(name) { '*' } else { ' ' };
                let label = pad_plain(&format!("{cursor} {mark} {name}"), left_w);
                if i == idx {
                    s.push_str(&format!("\x1b[7m{label}\x1b[0m"));
                } else {
                    s.push_str(&label);
                }
            } else {
                s.push_str(&" ".repeat(left_w));
            }
            s.push_str(" │ ");
            if let Some(pline) = preview_lines.get(row_idx) {
                s.push_str(pline);
            }
            s.push_str("\x1b[K\r\n");
        }
    } else {
        for (i, name) in THEME_PRESETS.iter().enumerate() {
            s.push_str(&row(name, i == idx, current == Some(*name)));
            s.push_str("\x1b[K\r\n");
        }
    }

    s.push_str("\x1b[J");
    let mut out = io::stdout();
    out.write_all(s.as_bytes())?;
    out.flush()
}

/// 選択されたテーマ名を返す。キャンセル時は None（元テーマへの復元は呼び出し側で行う）
pub fn run(current: &str, preview: &dyn Fn(&str)) -> io::Result<Option<&'static str>> {
    let _guard = TermGuard::enter()?;
    let current_canonical = resolve_theme_preset(current).map(|(n, _)| n);
    let len = THEME_PRESETS.len();
    let mut idx = THEME_PRESETS
        .iter()
        .position(|n| current_canonical == Some(*n))
        .unwrap_or(0);
    let mut stdin = io::stdin().lock();
    let mut buf = [0u8; 64];
    loop {
        draw(idx, current_canonical)?;
        let n = stdin.read(&mut buf)?;
        if n == 0 {
            return Ok(None);
        }
        let before = idx;
        for key in parse_keys(&buf[..n]) {
            match key {
                PickerKey::Next => idx = (idx + 1) % len,
                PickerKey::Prev => idx = (idx + len - 1) % len,
                PickerKey::Accept => return Ok(Some(THEME_PRESETS[idx])),
                PickerKey::Cancel => return Ok(None),
                PickerKey::Other => {}
            }
        }
        if idx != before {
            preview(THEME_PRESETS[idx]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::PickerKey::*;
    use super::*;

    #[test]
    fn parse_keys_maps_navigation_accept_and_cancel() {
        assert_eq!(parse_keys(b"\x1b[A"), vec![Prev]);
        assert_eq!(parse_keys(b"\x1b[B"), vec![Next]);
        assert_eq!(parse_keys(b"\x1bOB"), vec![Next]);
        assert_eq!(parse_keys(b"j"), vec![Next]);
        assert_eq!(parse_keys(b"k"), vec![Prev]);
        assert_eq!(
            parse_keys(&[0x0e, 0x0a, 0x10, 0x0b]),
            vec![Next, Next, Prev, Prev]
        );
        assert_eq!(parse_keys(b"\r"), vec![Accept]);
        assert_eq!(parse_keys(b"\x1b"), vec![Cancel]);
        assert_eq!(parse_keys(b"q"), vec![Cancel]);
        assert_eq!(parse_keys(&[0x03]), vec![Cancel]);
    }

    #[test]
    fn parse_keys_handles_batched_and_unknown_input() {
        assert_eq!(parse_keys(b"jj\x1b[Ak"), vec![Next, Next, Prev, Prev]);
        assert_eq!(parse_keys(b"\x1b[Cx"), vec![Other, Other]);
        assert!(parse_keys(b"").is_empty());
    }

    #[test]
    fn color_chips_render_truecolor_blocks() {
        let (_, t) = resolve_theme_preset("Solarized Dark").unwrap();
        let chips = color_chips(&t);
        assert!(chips.starts_with("\x1b[48;2;0;43;54m  ")); // bg #002b36
        assert!(chips.contains("\x1b[48;2;131;148;150m  ")); // fg #839496
        assert!(chips.contains("\x1b[48;2;38;139;210m  ")); // accent #268bd2
        assert!(chips.ends_with("\x1b[0m"));
        assert_eq!(chips.matches("48;2;").count(), 4);
    }

    #[test]
    fn row_shows_cursor_and_current_marks() {
        assert!(row("Dracula", true, true).starts_with("> * Dracula "));
        assert!(row("Dracula", false, false).starts_with("    Dracula "));
        assert!(row("Dracula", false, true).contains("\x1b[48;2;"));
    }

    #[test]
    fn preview_renders_theme_bg_palette_and_sample() {
        let (_, t) = resolve_theme_preset("Cyberpunk").unwrap();
        let lines = render_preview_lines("Cyberpunk", &t, 60);
        assert!(lines.len() >= 10);
        let joined = lines.join("\n");
        // 背景色 #332a57 (51, 42, 87) とメタ情報が含まれる
        assert!(joined.contains("\x1b[48;2;51;42;87m"));
        assert!(joined.contains("#332a57"));
        assert!(joined.contains("Normal"));
        assert!(joined.contains("Bright"));
        assert!(joined.contains("git status -s"));
        assert!(joined.contains("selected text"));
    }
}
