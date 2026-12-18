//! WSL2（Linux 側 `/proc`）プロセスツリーの純粋関数アダプタ。
//! Windows 側の `wsl.exe` 配下プロセスを `CONDUCTTY_PANE_ID` で紐付けて `ProcessInfo` に合成する
use std::collections::HashMap;

use serde::Deserialize;

use crate::layout::PaneId;

use super::ProcessInfo;

/// Windows 側の PID と衝突しないように WSL 側 PID へ立てる上位ビット
pub const WSL_PID_OFFSET: u32 = 0x8000_0000;

/// WSL 側で `/usr/bin/python3 -u -c` に渡す常駐プローブスクリプト。
/// stdin から 1 行読むたびに `CONDUCTTY_PANE_ID` を持つプロセスとその子孫を 1 行 JSON で返す
pub const WSL_PROBE_SCRIPT: &str = r#"
import json, os, sys
from collections import deque

def scan():
    procs = {}
    children = {}
    pane_by_pid = {}
    inst_by_pid = {}
    for name in os.listdir('/proc'):
        if not name.isdigit():
            continue
        pid = int(name)
        try:
            with open('/proc/' + name + '/stat', 'r', errors='replace') as f:
                stat = f.read()
            op = stat.find('(')
            cl = stat.rfind(')')
            if op < 0 or cl <= op:
                continue
            comm = stat[op + 1:cl]
            rest = stat[cl + 1:].split()
            if len(rest) < 2:
                continue
            ppid = int(rest[1])
            procs[pid] = (ppid, comm)
            children.setdefault(ppid, []).append(pid)
        except OSError:
            continue
        try:
            with open('/proc/' + name + '/environ', 'rb') as f:
                mux_val = None
                ipc_val = None
                for item in f.read().split(b'\0'):
                    if item.startswith(b'CONDUCTTY_PANE_ID='):
                        val = item[18:].decode('ascii', 'ignore').strip()
                        if val.isdigit():
                            pane_by_pid[pid] = int(val)
                    elif item.startswith(b'CONDUCTTY_MUX_ADDR='):
                        mux_val = item[19:].decode('utf-8', 'ignore').strip()
                    elif item.startswith(b'CONDUCTTY_IPC_ADDR='):
                        ipc_val = item[19:].decode('utf-8', 'ignore').strip()
                inst = mux_val or ipc_val
                if inst:
                    inst_by_pid[pid] = inst
        except OSError:
            pass
    keep = {}
    q = deque()
    for pid, pane_id in pane_by_pid.items():
        keep[pid] = (pane_id, inst_by_pid.get(pid))
        q.append(pid)
    while q:
        cur = q.popleft()
        pane_id, inst = keep[cur]
        for ch in children.get(cur, ()):
            if ch not in keep:
                keep[ch] = (pane_id, inst_by_pid.get(ch) or inst)
                q.append(ch)
    out = []
    for pid, (pane_id, inst) in keep.items():
        info = procs.get(pid)
        if info is None:
            continue
        ppid, comm = info
        cmdline = []
        try:
            with open('/proc/' + str(pid) + '/cmdline', 'rb') as f:
                cmdline = [x.decode('utf-8', 'replace') for x in f.read().split(b'\0') if x]
        except OSError:
            pass
        out.append({'pid': pid, 'ppid': ppid, 'name': comm, 'cmdline': cmdline, 'pane_id': pane_id, 'instance_id': inst})
    return json.dumps(out, separators=(',', ':'))

for _ in sys.stdin:
    sys.stdout.write(scan() + '\n')
    sys.stdout.flush()
"#;

/// WSL 常駐プローブが返す 1 プロセス分のレコード
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct WslProcessInfo {
    pub pid: u32,
    pub ppid: u32,
    pub name: String,
    #[serde(default)]
    pub cmdline: Vec<String>,
    #[serde(default)]
    pub pane_id: Option<PaneId>,
    #[serde(default)]
    pub instance_id: Option<String>,
}

/// 実行ファイル名が `wsl.exe` / `wsl` か判定する
pub fn is_wsl_exe(name: &str) -> bool {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    base.eq_ignore_ascii_case("wsl.exe") || base.eq_ignore_ascii_case("wsl")
}

/// `(pane_id, win_shell_pid)` のうち、`procs` 内で `wsl.exe` として動いているペインだけを返す
pub fn wsl_pane_roots(procs: &[ProcessInfo], panes: &[(PaneId, u32)]) -> Vec<(PaneId, u32)> {
    panes
        .iter()
        .copied()
        .filter(|&(_, win_pid)| {
            procs
                .iter()
                .any(|p| p.pid == win_pid && is_wsl_exe(&p.name))
        })
        .collect()
}

/// WSL プローブが出力した 1 行 JSON 配列をパースする（不正 JSON は空 `Vec`）
pub fn parse_wsl_probe_output(line: &str) -> Vec<WslProcessInfo> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    serde_json::from_str(trimmed).unwrap_or_default()
}

/// WSL 側のプロセス一覧を `wsl_panes` (`(pane_id, win_shell_pid)`) 配下の子孫として `procs` に合成する。
/// `instance_id` が指定されている場合は一致するインスタンスのプロセスだけを対象にし、複数ウィンドウ間の衝突を防ぐ
pub fn merge_wsl_processes(
    procs: &mut Vec<ProcessInfo>,
    wsl_panes: &[(PaneId, u32)],
    wsl_procs: &[WslProcessInfo],
    instance_id: Option<&str>,
) {
    if wsl_panes.is_empty() || wsl_procs.is_empty() {
        return;
    }
    let pane_to_win: HashMap<PaneId, u32> = wsl_panes.iter().copied().collect();
    let mut pid_to_pane: HashMap<u32, PaneId> = HashMap::new();
    for wp in wsl_procs {
        let instance_ok = match instance_id {
            Some(expected) => wp.instance_id.as_deref() == Some(expected),
            None => true,
        };
        if instance_ok
            && let Some(pane_id) = wp.pane_id
            && pane_to_win.contains_key(&pane_id)
        {
            pid_to_pane.insert(wp.pid, pane_id);
        }
    }
    // 子に pane_id が未付与でも親から引き継げるよう伝播する
    loop {
        let before = pid_to_pane.len();
        for wp in wsl_procs {
            let instance_ok = wp
                .instance_id
                .as_deref()
                .is_none_or(|id| instance_id.is_none_or(|exp| id == exp));
            if instance_ok
                && !pid_to_pane.contains_key(&wp.pid)
                && wp.pid != wp.ppid
                && let Some(&pane_id) = pid_to_pane.get(&wp.ppid)
            {
                pid_to_pane.insert(wp.pid, pane_id);
            }
        }
        if pid_to_pane.len() == before {
            break;
        }
    }

    for wp in wsl_procs {
        let Some(&pane_id) = pid_to_pane.get(&wp.pid) else {
            continue;
        };
        let Some(&win_pid) = pane_to_win.get(&pane_id) else {
            continue;
        };
        let ppid = if wp.pid != wp.ppid && pid_to_pane.get(&wp.ppid) == Some(&pane_id) {
            WSL_PID_OFFSET | wp.ppid
        } else {
            win_pid
        };
        procs.push(ProcessInfo {
            pid: WSL_PID_OFFSET | wp.pid,
            ppid,
            name: wp.name.clone(),
            cmdline: wp.cmdline.clone(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::{AgentKind, detect_agent_from_processes};

    #[test]
    fn parses_valid_and_invalid_wsl_probe_json() {
        let raw = r#"[{"pid":120,"ppid":1,"name":"zsh","cmdline":["-zsh"],"pane_id":5},{"pid":200,"ppid":120,"name":"agy","cmdline":["/home/u/.local/bin/agy"]}]"#;
        let parsed = parse_wsl_probe_output(raw);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].pid, 120);
        assert_eq!(parsed[0].pane_id, Some(5));
        assert_eq!(parsed[1].pane_id, None);

        assert!(parse_wsl_probe_output("").is_empty());
        assert!(parse_wsl_probe_output("not json").is_empty());
    }

    #[test]
    fn filters_only_wsl_pane_roots() {
        let procs = vec![
            ProcessInfo {
                pid: 500,
                ppid: 1,
                name: "wsl.exe".into(),
                cmdline: vec![],
            },
            ProcessInfo {
                pid: 600,
                ppid: 1,
                name: "powershell.exe".into(),
                cmdline: vec![],
            },
        ];
        assert_eq!(
            wsl_pane_roots(&procs, &[(2, 500), (3, 600)]),
            vec![(2, 500)]
        );
    }

    #[test]
    fn merges_wsl_processes_under_windows_roots_and_detects_agents_per_pane() {
        let mut procs = vec![
            ProcessInfo {
                pid: 500,
                ppid: 100,
                name: "wsl.exe".into(),
                cmdline: vec![],
            },
            ProcessInfo {
                pid: 501,
                ppid: 100,
                name: "wsl.exe".into(),
                cmdline: vec![],
            },
        ];
        let wsl_panes = wsl_pane_roots(&procs, &[(2, 500), (5, 501)]);
        let wsl_procs = vec![
            WslProcessInfo {
                pid: 7375,
                ppid: 7370, // WSL 側 init/relay
                name: "zsh".into(),
                cmdline: vec!["-zsh".into()],
                pane_id: Some(2),
                instance_id: Some("127.0.0.1:47321".into()),
            },
            WslProcessInfo {
                pid: 8152,
                ppid: 7375,
                name: "agy".into(),
                cmdline: vec!["/home/u/.local/bin/agy".into()],
                pane_id: Some(2),
                instance_id: Some("127.0.0.1:47321".into()),
            },
            WslProcessInfo {
                pid: 8275,
                ppid: 8152,
                name: "serena".into(),
                cmdline: vec!["python".into(), "serena".into(), "start-mcp-server".into()],
                pane_id: None, // 親 (8152) から伝播されること
                instance_id: None,
            },
            WslProcessInfo {
                pid: 9000,
                ppid: 8999,
                name: "zsh".into(),
                cmdline: vec!["-zsh".into()],
                pane_id: Some(5),
                instance_id: Some("127.0.0.1:47321".into()),
            },
            WslProcessInfo {
                pid: 9100,
                ppid: 9000,
                name: "claude".into(),
                cmdline: vec!["claude".into()],
                pane_id: Some(5),
                instance_id: Some("127.0.0.1:47321".into()),
            },
            WslProcessInfo {
                pid: 9200,
                ppid: 9100,
                name: "cargo".into(),
                cmdline: vec!["cargo".into(), "test".into()],
                pane_id: Some(5),
                instance_id: Some("127.0.0.1:47321".into()),
            },
            // 管理外ペインのプロセスは混入しない
            WslProcessInfo {
                pid: 9999,
                ppid: 1,
                name: "codex".into(),
                cmdline: vec!["codex".into()],
                pane_id: Some(99),
                instance_id: Some("127.0.0.1:47321".into()),
            },
        ];

        merge_wsl_processes(&mut procs, &wsl_panes, &wsl_procs, Some("127.0.0.1:47321"));

        // pane 2: agy + 常駐 MCP サーバーのみ → busy = false (WAIT)
        let p2 = detect_agent_from_processes(&procs, 500).expect("pane 2 must detect agy");
        assert_eq!(p2.kind, AgentKind::Antigravity);
        assert!(!p2.busy);

        // pane 5: claude + cargo test → busy = true (RUN)
        let p5 = detect_agent_from_processes(&procs, 501).expect("pane 5 must detect claude");
        assert_eq!(p5.kind, AgentKind::ClaudeCode);
        assert!(p5.busy);

        // 別ペインのプロセス (codex) は含まれない
        assert!(!procs.iter().any(|p| p.name == "codex"));
    }

    #[test]
    fn is_wsl_exe_handles_case_and_paths() {
        assert!(is_wsl_exe("wsl.exe"));
        assert!(is_wsl_exe("WSL.EXE"));
        assert!(is_wsl_exe(r"C:\Windows\System32\wsl.exe"));
        assert!(is_wsl_exe("/mnt/c/Windows/System32/wsl"));
        assert!(!is_wsl_exe("powershell.exe"));
        assert!(!is_wsl_exe("wslhost.exe"));
    }

    #[test]
    fn merge_wsl_processes_handles_empty_self_parent_and_unknown_panes() {
        let mut procs = vec![ProcessInfo {
            pid: 500,
            ppid: 1,
            name: "wsl.exe".into(),
            cmdline: vec![],
        }];
        // 空入力はそのまま
        merge_wsl_processes(&mut procs, &[], &[], None);
        merge_wsl_processes(&mut procs, &[(2, 500)], &[], None);
        assert_eq!(procs.len(), 1);

        // pid == ppid の自己親と未知 pane_id があっても無限ループしない
        let wsl_procs = vec![
            WslProcessInfo {
                pid: 10,
                ppid: 10,
                name: "zsh".into(),
                cmdline: vec!["-zsh".into()],
                pane_id: Some(2),
                instance_id: Some("inst-a".into()),
            },
            WslProcessInfo {
                pid: 20,
                ppid: 10,
                name: "agy".into(),
                cmdline: vec!["agy".into()],
                pane_id: None,
                instance_id: None,
            },
            WslProcessInfo {
                pid: 30,
                ppid: 1,
                name: "claude".into(),
                cmdline: vec!["claude".into()],
                pane_id: Some(999),
                instance_id: Some("inst-a".into()),
            },
            // 同じ pane_id=2 でも別インスタンスのプロセスは混入しない
            WslProcessInfo {
                pid: 40,
                ppid: 1,
                name: "codex".into(),
                cmdline: vec!["codex".into()],
                pane_id: Some(2),
                instance_id: Some("inst-other".into()),
            },
        ];
        merge_wsl_processes(&mut procs, &[(2, 500)], &wsl_procs, Some("inst-a"));
        let agy = detect_agent_from_processes(&procs, 500).expect("pane 2 agy");
        assert_eq!(agy.kind, AgentKind::Antigravity);
        assert!(!procs.iter().any(|p| p.name == "claude"));
        assert!(!procs.iter().any(|p| p.name == "codex"));
    }
}
