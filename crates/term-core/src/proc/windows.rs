use std::io::{BufRead, BufReader, Write};
use std::os::windows::process::CommandExt;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};

use super::ProcessInfo;
use super::wsl::{WSL_PROBE_SCRIPT, WslProcessInfo, parse_wsl_probe_output};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const WSL_PROBE_COOLDOWN: Duration = Duration::from_secs(5);

struct RunningWslProbe {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

pub(super) fn hostname() -> Option<String> {
    std::env::var("COMPUTERNAME").ok()
}

#[derive(Default)]
struct WslProbe {
    running: Option<RunningWslProbe>,
    last_failure: Option<Instant>,
}

impl WslProbe {
    fn reset(&mut self) {
        if let Some(mut r) = self.running.take() {
            let _ = r.child.kill();
            let _ = r.child.wait();
        }
        self.last_failure = Some(Instant::now());
    }

    fn ensure_started(&mut self) -> Option<&mut RunningWslProbe> {
        if self.running.is_some() {
            return self.running.as_mut();
        }
        if self
            .last_failure
            .is_some_and(|t| t.elapsed() < WSL_PROBE_COOLDOWN)
        {
            return None;
        }
        let mut cmd = Command::new("wsl.exe");
        cmd.args(["--exec", "/usr/bin/python3", "-u", "-c", WSL_PROBE_SCRIPT])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(_) => {
                self.last_failure = Some(Instant::now());
                return None;
            }
        };
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = child.kill();
            let _ = child.wait();
            self.last_failure = Some(Instant::now());
            return None;
        };
        self.last_failure = None;
        self.running = Some(RunningWslProbe {
            child,
            stdin,
            stdout: BufReader::new(stdout),
        });
        self.running.as_mut()
    }

    fn scan(&mut self) -> Vec<WslProcessInfo> {
        let Some(probe) = self.ensure_started() else {
            return Vec::new();
        };
        if probe.stdin.write_all(b"scan\n").is_err() || probe.stdin.flush().is_err() {
            self.reset();
            return Vec::new();
        }
        let mut line = String::new();
        match probe.stdout.read_line(&mut line) {
            Ok(n) if n > 0 => parse_wsl_probe_output(&line),
            _ => {
                self.reset();
                Vec::new()
            }
        }
    }
}

static WSL_PROBE: OnceLock<Mutex<WslProbe>> = OnceLock::new();

/// 常駐 WSL プローブ経由で WSL2（Linux 側 `/proc`）のペイン配下プロセスを取得する
pub(super) fn scan_wsl_processes() -> Vec<WslProcessInfo> {
    let lock = WSL_PROBE.get_or_init(|| Mutex::new(WslProbe::default()));
    let Ok(mut probe) = lock.lock() else {
        return Vec::new();
    };
    probe.scan()
}

/// Toolhelp スナップショットで全プロセスの PID / PPID / 実行ファイル名を列挙する
pub(super) fn list_processes() -> Vec<ProcessInfo> {
    let mut out = Vec::new();
    // SAFETY: 戻り値のハンドルは下で必ず閉じる
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap == INVALID_HANDLE_VALUE {
        return out;
    }
    // SAFETY: PROCESSENTRY32W は整数と配列だけなのでゼロ初期化が妥当。dwSize は API の要求
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
    // SAFETY: snap は有効なスナップショット、entry は dwSize を設定済み
    let mut ok = unsafe { Process32FirstW(snap, &mut entry) } != 0;
    while ok {
        let len = entry
            .szExeFile
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(entry.szExeFile.len());
        out.push(ProcessInfo {
            pid: entry.th32ProcessID,
            ppid: entry.th32ParentProcessID,
            name: String::from_utf16_lossy(&entry.szExeFile[..len]),
            cmdline: Vec::new(),
        });
        // SAFETY: 同上
        ok = unsafe { Process32NextW(snap, &mut entry) } != 0;
    }
    // SAFETY: CreateToolhelp32Snapshot が返した有効なハンドル
    unsafe { CloseHandle(snap) };
    out
}

/// shortcut: 他プロセスの argv は PEB 読み出しが要るので取らない（名前だけで判定）。
/// `node.exe` 経由で動く Agent も識別したくなったら NtQueryInformationProcess で実装する
pub(super) fn cmdline(_pid: u32) -> Vec<String> {
    Vec::new()
}
