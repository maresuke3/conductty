//! Drawer 本文プレビュー用の Markdown → HTML 変換（`pulldown-cmark` 使用・```mermaid ブロックは Mermaid.js で描画）。
//! （一方向依存: `main.rs` -> `markdown_html`。親モジュールを逆参照しない。）

use pulldown_cmark::{CodeBlockKind, CowStr, Event, Options, Parser, Tag, TagEnd, html};
use term_core::config::ResolvedTheme;

const MERMAID_JS: &str = "https://cdn.jsdelivr.net/npm/mermaid@11/dist/mermaid.min.js";

const STYLE: &str = r#"
body { background: var(--bg); color: var(--fg); margin: 0; padding: 16px 20px 40px;
  font: 14px/1.6 -apple-system, BlinkMacSystemFont, "Segoe UI", "Hiragino Sans", "Noto Sans JP", sans-serif; }
.doc-title { color: var(--accent); font-size: 12px; margin-bottom: 8px; }
h1, h2, h3, h4, h5, h6 { margin: 1.2em 0 0.5em; line-height: 1.3; }
h1, h2 { border-bottom: 1px solid var(--border); padding-bottom: 0.25em; }
a { color: var(--accent); }
img { max-width: 100%; height: auto; border-radius: 6px; }
code { background: var(--card); border-radius: 4px; padding: 0.1em 0.35em;
  font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; font-size: 0.92em; }
pre { background: var(--card); border: 1px solid var(--border); border-radius: 6px;
  padding: 10px 12px; overflow-x: auto; }
pre code { background: none; padding: 0; }
pre.frontmatter { background: var(--drawer); color: var(--fg); opacity: 0.85; font-size: 12px; }
pre.mermaid { text-align: center; white-space: pre; }
blockquote { margin: 0.5em 0; padding: 0 1em; border-left: 3px solid var(--accent); opacity: 0.85; }
table { border-collapse: collapse; margin: 0.8em 0; display: block; overflow-x: auto; }
th, td { border: 1px solid var(--border); padding: 4px 10px; text-align: left; }
th { background: var(--drawer); }
tr:nth-child(even) td { background: var(--card); }
hr { border: none; border-top: 1px solid var(--border); }
input[type="checkbox"] { margin-right: 0.45em; }
.footnote-definition { font-size: 0.9em; opacity: 0.9; margin-top: 0.6em; }
"#;

pub fn escape_html(s: &str) -> String {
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

fn is_mermaid_info(info: &str) -> bool {
    info.split_whitespace()
        .next()
        .is_some_and(|lang| lang.eq_ignore_ascii_case("mermaid"))
}

pub fn markdown_contains_mermaid(md: &str) -> bool {
    let (_, rest) = split_frontmatter(md);
    Parser::new_ext(rest, markdown_options()).any(|ev| match ev {
        Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info))) => is_mermaid_info(&info),
        _ => false,
    })
}

fn markdown_options() -> Options {
    Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_HEADING_ATTRIBUTES
}

/// 先頭の YAML フロントマター（`---` 〜 `---` / `...`）を本文と分離する
fn split_frontmatter(md: &str) -> (Option<String>, &str) {
    let mut offset = 0;
    let mut lines = md.split_inclusive('\n');
    let Some(first) = lines.next() else {
        return (None, md);
    };
    if first.trim_end_matches(['\r', '\n']).trim_end() != "---" {
        return (None, md);
    }
    offset += first.len();
    let content_start = offset;
    for line in lines {
        let stripped = line.trim_end_matches(['\r', '\n']).trim_end();
        if matches!(stripped, "---" | "...") {
            let fm = md[content_start..offset]
                .trim_end_matches(['\r', '\n'])
                .to_string();
            return (Some(fm), &md[offset + line.len()..]);
        }
        offset += line.len();
    }
    (None, md)
}

/// リンク URL の安全性検証（`http(s):` / `mailto:` / `#anchor` のみ許可し、`javascript:` 等を弾く）
fn sanitize_link_url(url: &str) -> Option<String> {
    let t = url.trim();
    if t.is_empty() || t.chars().any(char::is_control) {
        return None;
    }
    if t.starts_with('#') {
        return Some(t.to_string());
    }
    let lower = t.to_ascii_lowercase();
    if lower.starts_with("https://") || lower.starts_with("http://") || lower.starts_with("mailto:")
    {
        return Some(t.to_string());
    }
    None
}

fn css_hex(c: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

/// Markdown をテーマ配色の HTML に変換する（ローカル画像解決なし）
pub fn render_markdown_to_html(title: &str, markdown: &str, theme: &ResolvedTheme) -> String {
    render_markdown_to_html_with_images(title, markdown, theme, |_| None)
}

/// Markdown をテーマ配色の HTML に変換する。
/// `resolve_image` は画像 `src` を安全なカスタムプロトコル URL 等へ差し替えるために使う（`None` なら外部 http(s) のみ許可）。
pub fn render_markdown_to_html_with_images<F>(
    title: &str,
    markdown: &str,
    theme: &ResolvedTheme,
    mut resolve_image: F,
) -> String
where
    F: FnMut(&str) -> Option<String>,
{
    let (frontmatter, content) = split_frontmatter(markdown);
    let mut body = String::new();
    if let Some(fm) = frontmatter {
        body.push_str(&format!(
            "<pre class=\"frontmatter\">{}</pre>\n",
            escape_html(&fm)
        ));
    }

    let mut events: Vec<Event<'_>> = Vec::new();
    let mut in_mermaid = false;
    let mut mermaid_buf = String::new();

    for ev in Parser::new_ext(content, markdown_options()) {
        if in_mermaid {
            match ev {
                Event::End(TagEnd::CodeBlock) => {
                    in_mermaid = false;
                    let escaped = escape_html(mermaid_buf.trim_end_matches('\n'));
                    mermaid_buf.clear();
                    events.push(Event::Html(CowStr::from(format!(
                        "<pre class=\"mermaid\">{escaped}</pre>\n"
                    ))));
                }
                Event::Text(t) | Event::Code(t) => mermaid_buf.push_str(&t),
                Event::SoftBreak | Event::HardBreak => mermaid_buf.push('\n'),
                _ => {}
            }
            continue;
        }
        match ev {
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info))) if is_mermaid_info(&info) => {
                in_mermaid = true;
                mermaid_buf.clear();
            }
            // 生 HTML は XSS 防止のためエスケープしてテキストとして表示する
            Event::Html(raw) | Event::InlineHtml(raw) => {
                events.push(Event::Text(raw));
            }
            Event::Start(Tag::Link {
                link_type,
                dest_url,
                title,
                id,
            }) => {
                let safe_dest = sanitize_link_url(&dest_url).unwrap_or_default();
                events.push(Event::Start(Tag::Link {
                    link_type,
                    dest_url: CowStr::from(safe_dest),
                    title,
                    id,
                }));
            }
            Event::Start(Tag::Image {
                link_type,
                dest_url,
                title,
                id,
            }) => {
                let resolved = resolve_image(&dest_url).or_else(|| {
                    let lower = dest_url.trim().to_ascii_lowercase();
                    (lower.starts_with("https://") || lower.starts_with("http://"))
                        .then(|| dest_url.trim().to_string())
                });
                events.push(Event::Start(Tag::Image {
                    link_type,
                    dest_url: CowStr::from(resolved.unwrap_or_default()),
                    title,
                    id,
                }));
            }
            other => events.push(other),
        }
    }

    if in_mermaid && !mermaid_buf.is_empty() {
        let escaped = escape_html(mermaid_buf.trim_end_matches('\n'));
        events.push(Event::Html(CowStr::from(format!(
            "<pre class=\"mermaid\">{escaped}</pre>\n"
        ))));
    }

    html::push_html(&mut body, events.into_iter());

    let mermaid_theme = if theme.is_light() { "default" } else { "dark" };
    let border = format!(
        "rgba({}, {}, {}, 0.22)",
        theme.fg[0], theme.fg[1], theme.fg[2]
    );
    let title = escape_html(title);
    format!(
        r#"<!DOCTYPE html>
<html>
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{title}</title>
<style>
:root {{ --bg: {bg}; --fg: {fg}; --accent: {accent}; --card: {card}; --drawer: {drawer}; --border: {border}; color-scheme: {scheme}; }}
{STYLE}</style>
</head>
<body>
<div class="doc-title">{title}</div>
{body}<script src="{MERMAID_JS}"></script>
<script>if (window.mermaid) {{ mermaid.initialize({{ startOnLoad: true, theme: '{mermaid_theme}' }}); }}</script>
</body>
</html>
"#,
        bg = css_hex(theme.bg),
        fg = css_hex(theme.fg),
        accent = css_hex(theme.accent),
        card = css_hex(theme.card_bg),
        drawer = css_hex(theme.drawer_bg),
        scheme = if mermaid_theme == "dark" {
            "dark"
        } else {
            "light"
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn theme(bg: [u8; 3], fg: [u8; 3]) -> ResolvedTheme {
        ResolvedTheme {
            bg,
            fg,
            accent: [0x12, 0x34, 0x56],
            drawer_bg: [1, 2, 3],
            card_bg: [4, 5, 6],
            cursor: fg,
            ..ResolvedTheme::default()
        }
    }

    fn dark() -> ResolvedTheme {
        theme([0x10, 0x10, 0x10], [0xee, 0xee, 0xee])
    }

    #[test]
    fn detects_mermaid_fences() {
        assert!(markdown_contains_mermaid(
            "# t\n\n```mermaid\ngraph TD\n```\n"
        ));
        assert!(markdown_contains_mermaid("  ~~~ Mermaid\nA-->B\n~~~"));
        assert!(!markdown_contains_mermaid("```rust\nfn main() {}\n```"));
        assert!(!markdown_contains_mermaid(
            "mermaid in prose, `mermaid` inline"
        ));
        assert!(!markdown_contains_mermaid(""));
    }

    #[test]
    fn escapes_html() {
        assert_eq!(
            escape_html(r#"<a href="x">&'</a>"#),
            "&lt;a href=&quot;x&quot;&gt;&amp;&#39;&lt;/a&gt;"
        );
    }

    #[test]
    fn mermaid_block_is_escaped_pre() {
        let md = "```mermaid\ngraph TD\n  A-->B[\"<b>x</b>\"]\n```\n";
        let html = render_markdown_to_html("T", md, &dark());
        assert!(html.contains(
            "<pre class=\"mermaid\">graph TD\n  A--&gt;B[&quot;&lt;b&gt;x&lt;/b&gt;&quot;]</pre>"
        ));
        assert!(html.contains(MERMAID_JS));
        assert!(html.contains("theme: 'dark'"));
        assert!(!html.contains("<b>x</b>"));
    }

    #[test]
    fn mermaid_theme_follows_light_dark() {
        let light = theme([0xfa, 0xfa, 0xfa], [0x20, 0x20, 0x20]);
        let html = render_markdown_to_html("T", "x", &light);
        assert!(html.contains("theme: 'default'"));
        assert!(html.contains("--bg: #fafafa"));
        assert!(html.contains("--card: #040506"));
    }

    #[test]
    fn renders_gfm_features_and_escapes_raw_html() {
        let md = "---\ntitle: <Doc>\n---\n# Head\n## Sub `c`\n### Third\n\n\
                  - one\n  - nested\n- [x] **done** *em* ~~old~~\n\n\
                  [safe](https://example.com) [bad](javascript:alert(1))\n\n\
                  ![diag](./arch.png)\n\n\
                  | A | B |\n|---|:-:|\n| 1 | <2> |\n\n\
                  ```rust\nlet x = a < b;\n```\n\
                  text <script>alert(1)</script>\n\n\
                  note[^1]\n\n[^1]: foot\n";
        let html = render_markdown_to_html_with_images("T", md, &dark(), |src| {
            (src == "./arch.png").then(|| "conductty-preview://localhost/f1".to_string())
        });
        assert!(html.contains("<pre class=\"frontmatter\">title: &lt;Doc&gt;</pre>"));
        assert!(html.contains("<h1>Head</h1>"));
        assert!(html.contains("<h2>Sub <code>c</code></h2>"));
        assert!(html.contains("<h3>Third</h3>"));
        assert!(html.contains("<ul>\n<li>one\n<ul>\n<li>nested</li>\n</ul>\n</li>"));
        assert!(html.contains("type=\"checkbox\" checked=\"\""));
        assert!(html.contains("<strong>done</strong>"));
        assert!(html.contains("<em>em</em>"));
        assert!(html.contains("<del>old</del>"));
        assert!(html.contains("<a href=\"https://example.com\">safe</a>"));
        assert!(!html.contains("javascript:alert"));
        assert!(html.contains("<img src=\"conductty-preview://localhost/f1\" alt=\"diag\" />"));
        assert!(
            html.contains(
                "<thead><tr><th>A</th><th style=\"text-align: center\">B</th></tr></thead>"
            )
        );
        assert!(html.contains("<td style=\"text-align: center\">&lt;2&gt;</td>"));
        assert!(
            html.contains("<pre><code class=\"language-rust\">let x = a &lt; b;\n</code></pre>")
        );
        assert!(!html.contains("<script>alert"));
        assert!(html.contains("footnote-definition"));
    }
}
