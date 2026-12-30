//! macOS 向けの時刻・通知音・URL 起動。

use std::process::Command;

/// `localtime_r` によるローカルの (時, 分)
pub fn local_hour_minute() -> Option<(i32, i32)> {
    let mut tm = std::mem::MaybeUninit::<libc::tm>::uninit();
    // SAFETY: time(NULL) は現在時刻を返すだけ。localtime_r は成功時に tm を全て書き込み、失敗時は NULL を返す
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        if libc::localtime_r(&now, tm.as_mut_ptr()).is_null() {
            return None;
        }
        let tm = tm.assume_init();
        Some((tm.tm_hour, tm.tm_min))
    }
}

pub fn play_notification_sound() {
    let _ = Command::new("afplay")
        .arg("/System/Library/Sounds/Glass.aiff")
        .spawn();
}

pub fn open_url(safe_url: &str) {
    let _ = Command::new("open").args(["--", safe_url]).spawn();
}

pub fn open_local_file(path: &std::path::Path) {
    let _ = Command::new("open").arg("--").arg(path).spawn();
}
