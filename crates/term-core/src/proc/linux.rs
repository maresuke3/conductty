use super::ProcessInfo;

pub(super) fn hostname() -> Option<String> {
    let host = std::fs::read_to_string("/proc/sys/kernel/hostname").ok()?;
    Some(host.trim().to_string())
}

/// `/proc/<pid>/stat` から全プロセスの PID / PPID / 名前を列挙する（argv は空のまま）
pub(super) fn list_processes() -> Vec<ProcessInfo> {
    let Ok(dir) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    dir.flatten()
        .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok())
        .filter_map(|pid| {
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
            parse_stat(pid, &stat)
        })
        .collect()
}

/// `pid (comm) state ppid ...`。comm は空白や `)` を含みうるので最後の `)` で切る
fn parse_stat(pid: u32, stat: &str) -> Option<ProcessInfo> {
    let open = stat.find('(')?;
    let close = stat.rfind(')')?;
    let name = stat.get(open + 1..close)?.to_string();
    let ppid = stat
        .get(close + 1..)?
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()?;
    Some(ProcessInfo {
        pid,
        ppid,
        name,
        cmdline: Vec::new(),
    })
}

/// `/proc/<pid>/cmdline`（NUL 区切り）から argv を読む（読めなければ空）
pub(super) fn cmdline(pid: u32) -> Vec<String> {
    std::fs::read(format!("/proc/{pid}/cmdline"))
        .map(|raw| {
            raw.split(|&b| b == 0)
                .filter(|s| !s.is_empty())
                .map(|s| String::from_utf8_lossy(s).into_owned())
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_stat_with_spaces_and_parens_in_comm() {
        let p = parse_stat(42, "42 (tmux: (server)) S 7 42 42 0 -1").unwrap();
        assert_eq!(p.name, "tmux: (server)");
        assert_eq!(p.ppid, 7);
        assert!(parse_stat(1, "garbage").is_none());
    }
}
