//! PTY 配下のプロセスツリー取得。OS 依存の列挙は OS 別ファイル、ツリー操作は純粋関数
use std::collections::HashSet;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as os;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as os;
#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
use windows as os;
pub mod wsl;

/// このマシンのホスト名（OSC 7 のホストが自分かを確かめる）。初めの 1 回だけ OS に問い合わせる
pub fn local_hostname() -> Option<&'static str> {
    static HOST: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    HOST.get_or_init(|| os::hostname().filter(|h| !h.is_empty()))
        .as_deref()
}

/// OS 非依存のプロセス情報。`name` は実行ファイル名（`comm`）、`cmdline` は argv
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProcessInfo {
    pub pid: u32,
    pub ppid: u32,
    pub name: String,
    pub cmdline: Vec<String>,
}

/// `(pane_id, shell_pid)` の配列を受け取り、配下プロセスを収集する。
/// Windows で `wsl.exe` を動かすペインがある場合は、WSL 側のプロセスツリーも合成する
pub fn scan_pane_descendants(
    panes: &[(crate::layout::PaneId, u32)],
    instance_id: Option<&str>,
) -> Vec<ProcessInfo> {
    let roots: Vec<u32> = panes.iter().map(|&(_, pid)| pid).collect();
    #[cfg_attr(not(target_os = "windows"), allow(unused_mut))]
    let mut procs = scan_descendants(&roots);
    #[cfg(target_os = "windows")]
    {
        let wsl_panes = wsl::wsl_pane_roots(&procs, panes);
        if !wsl_panes.is_empty() {
            let wsl_procs = os::scan_wsl_processes();
            wsl::merge_wsl_processes(&mut procs, &wsl_panes, &wsl_procs, instance_id);
        }
    }
    #[cfg(not(target_os = "windows"))]
    let _ = instance_id;
    procs
}

/// `roots`（各ペインのシェル PID）とその子孫だけを返す。全ペイン共通で 1 回だけ呼ぶ想定。
/// argv の取得は 1 プロセスずつシステムコールが要るので、絞り込んだ後の子孫にだけ行う
pub fn scan_descendants(roots: &[u32]) -> Vec<ProcessInfo> {
    if roots.is_empty() {
        return Vec::new();
    }
    let mut procs = os::list_processes();
    retain_descendants(&mut procs, roots);
    for p in &mut procs {
        if p.cmdline.is_empty() {
            p.cmdline = os::cmdline(p.pid);
        }
    }
    procs
}

/// `roots` 自身とその子孫だけを残す（純粋関数）
pub fn retain_descendants(procs: &mut Vec<ProcessInfo>, roots: &[u32]) {
    let mut keep: HashSet<u32> = roots.iter().copied().collect();
    // 親子の並び順は OS 次第なので、増えなくなるまで広げる（ペイン配下は数十程度なので十分速い）
    loop {
        let before = keep.len();
        for p in procs.iter() {
            if p.pid != p.ppid && keep.contains(&p.ppid) {
                keep.insert(p.pid);
            }
        }
        if keep.len() == before {
            break;
        }
    }
    procs.retain(|p| keep.contains(&p.pid));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(pid: u32, ppid: u32, name: &str) -> ProcessInfo {
        ProcessInfo {
            pid,
            ppid,
            name: name.to_string(),
            cmdline: Vec::new(),
        }
    }

    #[test]
    fn retain_descendants_keeps_roots_and_their_subtrees_regardless_of_order() {
        let mut procs = vec![
            p(30, 20, "cargo"),
            p(1, 0, "launchd"),
            p(20, 10, "claude"),
            p(10, 1, "zsh"),
            p(11, 1, "other-zsh"),
            p(40, 11, "vim"),
            p(50, 30, "rustc"),
        ];
        retain_descendants(&mut procs, &[10]);
        let mut pids: Vec<u32> = procs.iter().map(|p| p.pid).collect();
        pids.sort();
        assert_eq!(pids, vec![10, 20, 30, 50]);
    }

    #[test]
    fn scan_descendants_finds_spawned_child_of_current_process() {
        assert!(scan_descendants(&[]).is_empty());
        let mut child = std::process::Command::new(if cfg!(windows) { "ping" } else { "sleep" })
            .args(if cfg!(windows) {
                &["-n", "5", "127.0.0.1"][..]
            } else {
                &["5"][..]
            })
            .spawn()
            .unwrap();
        let procs = scan_descendants(&[std::process::id()]);
        let _ = child.kill();
        let _ = child.wait();
        let found = procs
            .iter()
            .find(|p| p.pid == child.id())
            .expect("child must be listed");
        assert_eq!(found.ppid, std::process::id());
        let expected = if cfg!(windows) { "ping" } else { "sleep" };
        assert!(found.name.to_lowercase().starts_with(expected), "{found:?}");
        if !cfg!(windows) {
            assert_eq!(found.cmdline, vec!["sleep".to_string(), "5".to_string()]);
        }
    }
}
