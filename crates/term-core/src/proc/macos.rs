use std::ffi::{CStr, c_int, c_void};
use std::sync::OnceLock;

use super::ProcessInfo;

pub(super) fn hostname() -> Option<String> {
    let mut buf = [0u8; 256];
    // SAFETY: buf の長さを渡し、gethostname は NUL 終端で書く（溢れたときに備えて最後の 1 バイトは使わない）
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len() - 1) };
    if rc != 0 {
        return None;
    }
    let host = CStr::from_bytes_until_nul(&buf).ok()?;
    Some(host.to_string_lossy().into_owned())
}

/// 全プロセスの PID / PPID / 名前を libproc で列挙する（argv は空のまま）
pub(super) fn list_processes() -> Vec<ProcessInfo> {
    // SAFETY: NULL バッファで呼ぶと必要な PID 数を返すだけ
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    if count <= 0 {
        return Vec::new();
    }
    // 呼び出しの間に増えた分の余裕
    let mut pids = vec![0 as libc::pid_t; count as usize + 64];
    let bytes = (pids.len() * std::mem::size_of::<libc::pid_t>()) as c_int;
    // SAFETY: pids は bytes バイトの書き込み可能な領域
    let n = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast::<c_void>(), bytes) };
    if n <= 0 {
        return Vec::new();
    }
    pids.truncate(n as usize);
    pids.into_iter().filter_map(bsd_info).collect()
}

fn bsd_info(pid: libc::pid_t) -> Option<ProcessInfo> {
    if pid <= 0 {
        return None;
    }
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as c_int;
    // SAFETY: proc_bsdinfo は全フィールドが整数/配列でゼロ初期化が妥当
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    // SAFETY: info は size バイトの書き込み可能な領域。他ユーザーのプロセス等は 0 以下が返る
    let n = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast::<c_void>(),
            size,
        )
    };
    if n != size {
        return None;
    }
    let name = if info.pbi_name[0] != 0 {
        &info.pbi_name[..]
    } else {
        &info.pbi_comm[..]
    };
    // 固定長配列。末尾まで NUL が無ければ壊れた情報として捨てる
    let bytes: Vec<u8> = name.iter().map(|&c| c as u8).collect();
    let name = CStr::from_bytes_until_nul(&bytes).ok()?;
    Some(ProcessInfo {
        pid: info.pbi_pid,
        ppid: info.pbi_ppid,
        name: name.to_string_lossy().into_owned(),
        cmdline: Vec::new(),
    })
}

fn arg_max() -> usize {
    static ARG_MAX: OnceLock<usize> = OnceLock::new();
    *ARG_MAX.get_or_init(|| {
        let mut mib = [libc::CTL_KERN, libc::KERN_ARGMAX];
        let mut value: c_int = 0;
        let mut len = std::mem::size_of::<c_int>();
        // SAFETY: value / len は sysctl が書き込む領域
        let ok = unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                2,
                (&mut value as *mut c_int).cast::<c_void>(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        } == 0;
        if ok && value > 0 {
            value as usize
        } else {
            256 * 1024
        }
    })
}

/// KERN_PROCARGS2 から argv を読む（読めなければ空）
pub(super) fn cmdline(pid: u32) -> Vec<String> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid as c_int];
    let mut buf: Vec<u8> = Vec::with_capacity(arg_max());
    let mut len = buf.capacity();
    // SAFETY: buf は len バイトの書き込み可能な領域。書かれた長さだけ set_len する
    let ok = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            buf.as_mut_ptr().cast::<c_void>(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    } == 0;
    if !ok {
        return Vec::new();
    }
    // SAFETY: sysctl が先頭 len バイトを書き込んだ
    unsafe { buf.set_len(len.min(buf.capacity())) };
    parse_procargs2(&buf)
}

/// `argc (i32) | exec_path\0 | \0 詰め | argv[0]\0 ... argv[argc-1]\0 | env...`
fn parse_procargs2(buf: &[u8]) -> Vec<String> {
    let Some(argc) = buf
        .get(..4)
        .map(|b| i32::from_ne_bytes([b[0], b[1], b[2], b[3]]))
    else {
        return Vec::new();
    };
    let rest = &buf[4..];
    let Some(exec_end) = rest.iter().position(|&b| b == 0) else {
        return Vec::new();
    };
    rest[exec_end..]
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .take(argc.max(0) as usize)
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_procargs2_layout_and_drops_environment() {
        let mut buf = 2i32.to_ne_bytes().to_vec();
        buf.extend_from_slice(b"/usr/local/bin/node\0\0\0node\0/opt/bin/claude\0HOME=/x\0");
        assert_eq!(
            parse_procargs2(&buf),
            vec!["node".to_string(), "/opt/bin/claude".to_string()]
        );
        assert!(parse_procargs2(&[1, 0]).is_empty());
    }
}
