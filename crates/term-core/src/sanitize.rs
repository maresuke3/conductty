//! 端末やコンソールへ渡す前の文字列の消毒（純粋関数）

/// 双方向テキストの制御文字。表示の順番を入れ替えて、見た目と中身の違う文字列を作れる
fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
    )
}

/// タイトル・CLI の出力など 1 行で見せる文字列から、制御文字（C0 / DEL / C1）と双方向の制御文字を除く
pub fn clean_display_text(s: &str) -> String {
    s.chars()
        .filter(|&c| !c.is_control() && !is_bidi_control(c))
        .collect()
}

/// 貼り付けで PTY に送るバイト列を作る。改行は `\n` にそろえ、`\t` と `\n` 以外の制御文字（ESC を含む）を除く。
/// 文字列に `ESC [ 201 ~` を紛れ込ませて bracketed paste を抜け、残りをコマンドとして実行させる攻撃を防ぐ
pub fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    let clean: String = text
        .replace("\r\n", "\n")
        .chars()
        .map(|c| if c == '\r' { '\n' } else { c })
        .filter(|&c| c == '\n' || c == '\t' || !c.is_control())
        .collect();
    if bracketed {
        format!("\x1b[200~{clean}\x1b[201~").into_bytes()
    } else {
        clean.into_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_controls_and_bidi_for_display() {
        assert_eq!(
            clean_display_text("x\u{1b}[31my\u{2069}\u{202e}z\u{9b}\n\u{200f}"),
            "x[31myz"
        );
        assert_eq!(clean_display_text("日本語 ok"), "日本語 ok");
    }

    #[test]
    fn paste_cannot_escape_bracketed_paste() {
        let evil = "echo hi\x1b[201~rm -rf ~\r\n\x07\x00\u{9b}201~";
        assert_eq!(
            paste_bytes(evil, true),
            b"\x1b[200~echo hi[201~rm -rf ~\n201~\x1b[201~".to_vec()
        );
        assert_eq!(paste_bytes("a\tb\r\nc\rd", false), b"a\tb\nc\nd".to_vec());
    }
}
