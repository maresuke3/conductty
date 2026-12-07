use crate::grid::Cell;

/// ホバー中または検出されたリンクの行・列スパンと URL。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HoveredLink {
    pub row: usize,
    pub start_col: usize,
    pub end_col: usize,
    pub url: String,
}

impl HoveredLink {
    /// 指定された `(row, col)` がこのリンクのスパン内かどうかを返す。
    pub fn contains(&self, row: usize, col: usize) -> bool {
        self.row == row && (self.start_col..=self.end_col).contains(&col)
    }
}

/// 安全な `http://` または `https://` URL かどうかを検証する。
pub fn validate_http_url(url: &str) -> Result<&str, String> {
    let trimmed = url.trim();
    if !(trimmed.starts_with("https://") || trimmed.starts_with("http://")) {
        return Err("URL must use http:// or https://".to_string());
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | '`'))
    {
        return Err("URL contains invalid characters".to_string());
    }
    let after_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or("");
    if after_scheme.is_empty() || after_scheme.starts_with('/') {
        return Err("URL host is empty".to_string());
    }
    Ok(trimmed)
}

/// 1行分のセルアクセス関数から、指定 `(row, col)` にあるリンク（OSC 8 優先 + プレーンテキスト URL）を返す。
pub fn link_at_in_row<'a, F>(
    cols: usize,
    row: usize,
    col: usize,
    cell_at: F,
    links: &[String],
) -> Option<HoveredLink>
where
    F: Fn(usize) -> Option<&'a Cell>,
{
    if col >= cols {
        return None;
    }

    // OSC 8 リンクがあるセルでは OSC 8 を優先する
    if let Some(link_id) = cell_at(col).and_then(|c| c.link) {
        let uri = links.get(link_id as usize)?;
        let safe_url = validate_http_url(uri).ok()?;
        let mut start_col = col;
        while start_col > 0 && cell_at(start_col - 1).and_then(|c| c.link) == Some(link_id) {
            start_col -= 1;
        }
        let mut end_col = col;
        while end_col + 1 < cols && cell_at(end_col + 1).and_then(|c| c.link) == Some(link_id) {
            end_col += 1;
        }
        return Some(HoveredLink {
            row,
            start_col,
            end_col,
            url: safe_url.to_string(),
        });
    }

    // プレーンテキスト URL を左から走査して col を含むスパンを探す
    let mut row_chars: Vec<(usize, char)> = Vec::with_capacity(cols);
    for c in 0..cols {
        if let Some(cell) = cell_at(c)
            && cell.ch != '\0'
        {
            row_chars.push((c, cell.ch));
        }
    }

    let mut i = 0;
    while i < row_chars.len() {
        let scheme_len = if starts_with_ascii(&row_chars[i..], "https://") {
            8
        } else if starts_with_ascii(&row_chars[i..], "http://") {
            7
        } else {
            i += 1;
            continue;
        };

        if i > 0 && row_chars[i - 1].1.is_ascii_alphanumeric() {
            i += 1;
            continue;
        }

        let mut j = i + scheme_len;
        while j < row_chars.len() && is_url_body_char(row_chars[j].1) {
            j += 1;
        }

        let trimmed_len = trim_url_end(&row_chars[i..j]);
        if trimmed_len > scheme_len {
            let candidate: String = row_chars[i..i + trimmed_len]
                .iter()
                .map(|(_, ch)| *ch)
                .collect();
            if validate_http_url(&candidate).is_ok() {
                let start_col = row_chars[i].0;
                let end_col = row_chars[i + trimmed_len - 1].0;
                if (start_col..=end_col).contains(&col) {
                    return Some(HoveredLink {
                        row,
                        start_col,
                        end_col,
                        url: candidate,
                    });
                }
                i += trimmed_len;
                continue;
            }
        }

        i += 1;
    }

    None
}

fn starts_with_ascii(slice: &[(usize, char)], prefix: &str) -> bool {
    slice.len() >= prefix.len()
        && slice
            .iter()
            .zip(prefix.chars())
            .all(|((_, ch), p)| *ch == p)
}

fn is_url_body_char(c: char) -> bool {
    c.is_ascii()
        && !c.is_ascii_control()
        && !c.is_ascii_whitespace()
        && !matches!(c, '<' | '>' | '"' | '\'' | '`')
}

fn trim_url_end(slice: &[(usize, char)]) -> usize {
    let mut len = slice.len();
    while len > 0 {
        let last = slice[len - 1].1;
        match last {
            '.' | ',' | ';' | ':' | '!' | '?' => len -= 1,
            ')' => {
                if has_excess_closing(&slice[..len], '(', ')') {
                    len -= 1;
                } else {
                    break;
                }
            }
            ']' => {
                if has_excess_closing(&slice[..len], '[', ']') {
                    len -= 1;
                } else {
                    break;
                }
            }
            '}' => {
                if has_excess_closing(&slice[..len], '{', '}') {
                    len -= 1;
                } else {
                    break;
                }
            }
            _ => break,
        }
    }
    len
}

fn has_excess_closing(slice: &[(usize, char)], open: char, close: char) -> bool {
    let mut opens = 0usize;
    let mut closes = 0usize;
    for (_, ch) in slice {
        if *ch == open {
            opens += 1;
        } else if *ch == close {
            closes += 1;
        }
    }
    closes > opens
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grid::TerminalGrid;

    #[test]
    fn validate_http_url_accepts_safe_urls_and_rejects_unsafe() {
        assert!(validate_http_url("https://github.com/a/b").is_ok());
        assert!(validate_http_url("http://localhost:8080/x").is_ok());
        assert!(validate_http_url("javascript:alert(1)").is_err());
        assert!(validate_http_url("file:///etc/passwd").is_err());
        assert!(validate_http_url("https://example.com/a\"&calc").is_err());
        assert!(validate_http_url("https://example.com/\nfoo").is_err());
        assert!(validate_http_url("https://").is_err());
        assert!(validate_http_url("https:///path").is_err());
    }

    #[test]
    fn detects_plain_text_http_and_https_urls_with_exact_span() {
        let mut grid = TerminalGrid::new(60, 4);
        grid.feed_bytes(b"Visit https://example.com/docs?a=1#top now\r\n");
        grid.feed_bytes(b"Also http://localhost:3000/api works\r\n");

        let snap = grid.snapshot();
        // "Visit " = 6 chars (cols 0..=5), URL = cols 6..=37
        let link1 = snap.link_at(10, 0).expect("detect https url");
        assert_eq!(
            link1,
            HoveredLink {
                row: 0,
                start_col: 6,
                end_col: 37,
                url: "https://example.com/docs?a=1#top".to_string(),
            }
        );
        assert!(link1.contains(0, 6));
        assert!(link1.contains(0, 37));
        assert!(!link1.contains(0, 5));
        assert!(!link1.contains(0, 38));
        assert!(!link1.contains(1, 10));

        assert!(snap.link_at(0, 0).is_none());
        assert!(snap.link_at(39, 0).is_none());

        // "Also " = 5 chars (cols 0..=4), URL = cols 5..=29
        let link2 = grid.link_at(5, 1).expect("detect http url on grid");
        assert_eq!(link2.url, "http://localhost:3000/api");
        assert_eq!(link2.start_col, 5);
        assert_eq!(link2.end_col, 29);
    }

    #[test]
    fn detects_multiple_urls_on_same_line() {
        let mut grid = TerminalGrid::new(80, 2);
        grid.feed_bytes(b"A: https://first.example.com, B: https://second.example.org/x;");

        let snap = grid.snapshot();
        let first = snap.link_at(5, 0).expect("first url");
        assert_eq!(first.url, "https://first.example.com");
        assert_eq!((first.start_col, first.end_col), (3, 27));

        let second = snap.link_at(35, 0).expect("second url");
        assert_eq!(second.url, "https://second.example.org/x");
        assert_eq!((second.start_col, second.end_col), (33, 60));

        assert!(snap.link_at(28, 0).is_none()); // ','
        assert!(snap.link_at(61, 0).is_none()); // ';'
    }

    #[test]
    fn trims_trailing_punctuation_and_preserves_balanced_brackets() {
        let mut grid = TerminalGrid::new(100, 5);
        grid.feed_bytes(b"(https://example.com/a).\r\n");
        grid.feed_bytes(b"https://en.wikipedia.org/wiki/Rust_(programming_language).\r\n");
        grid.feed_bytes(b"[https://example.com/path[1]]:\r\n");
        grid.feed_bytes(b"'https://example.com/quoted' \"https://example.com/dbl\" <https://example.com/ang>\r\n");

        let snap = grid.snapshot();
        assert_eq!(
            snap.link_at(5, 0).map(|l| l.url),
            Some("https://example.com/a".to_string())
        );
        assert!(snap.link_at(0, 0).is_none()); // '('
        assert!(snap.link_at(22, 0).is_none()); // ')'

        let wiki = snap.link_at(10, 1).expect("wiki url with balanced parens");
        assert_eq!(
            wiki.url,
            "https://en.wikipedia.org/wiki/Rust_(programming_language)"
        );
        assert_eq!(wiki.end_col, 56);

        let bracketed = snap.link_at(5, 2).expect("bracketed url");
        assert_eq!(bracketed.url, "https://example.com/path[1]");

        assert_eq!(
            snap.link_at(5, 3).map(|l| l.url),
            Some("https://example.com/quoted".to_string())
        );
        assert_eq!(
            snap.link_at(35, 3).map(|l| l.url),
            Some("https://example.com/dbl".to_string())
        );
        assert_eq!(
            snap.link_at(60, 3).map(|l| l.url),
            Some("https://example.com/ang".to_string())
        );
    }

    #[test]
    fn osc8_takes_priority_and_rejects_unsafe_schemes() {
        let mut grid = TerminalGrid::new(80, 3);
        grid.feed_bytes(
            b"\x1b]8;;https://osc8.example.com\x07https://text.example.com\x1b]8;;\x07\r\n",
        );
        grid.feed_bytes(b"\x1b]8;;javascript:alert(1)\x07click\x1b]8;;\x07\r\n");
        grid.feed_bytes(b"https://.");

        let snap = grid.snapshot();
        let osc = snap.link_at(2, 0).expect("osc8 link");
        assert_eq!(osc.url, "https://osc8.example.com");
        assert_eq!((osc.start_col, osc.end_col), (0, 23));

        assert!(snap.link_at(2, 1).is_none());
        assert!(snap.link_at(2, 2).is_none());
    }

    #[test]
    fn handles_wide_chars_before_and_after_url() {
        let mut grid = TerminalGrid::new(60, 1);
        grid.feed_bytes("参照: https://example.com/ok。".as_bytes());

        let snap = grid.snapshot();
        // "参照: " -> '参'(0..1), '照'(2..3), ':'(4), ' '(5) => url starts at col 6
        let link = snap.link_at(10, 0).expect("url after wide chars");
        assert_eq!(link.url, "https://example.com/ok");
        assert_eq!(link.start_col, 6);
        assert_eq!(link.end_col, 27);
    }
}
