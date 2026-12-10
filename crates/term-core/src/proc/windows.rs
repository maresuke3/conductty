use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};

use super::ProcessInfo;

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
