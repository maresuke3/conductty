use std::process::Command;

pub fn send(title: &str, body: &str) {
    // Notification servers interpret a subset of HTML markup; escape so pane output can't inject it.
    let _ = Command::new("notify-send")
        .args(["--", &escape_markup(title), &escape_markup(body)])
        .spawn();
}

fn escape_markup(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_markup_escapes_html_specials() {
        assert_eq!(
            escape_markup(r#"<b>a & "b" 'c'</b>"#),
            "&lt;b&gt;a &amp; &quot;b&quot; &#39;c&#39;&lt;/b&gt;"
        );
        assert_eq!(escape_markup("plain"), "plain");
    }
}
