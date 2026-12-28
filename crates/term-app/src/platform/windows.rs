//! Windows 向けの時刻・通知音・URL 起動・親コンソールへの接続。

use std::os::windows::process::CommandExt;
use std::process::Command;

use windows_sys::Win32::Foundation::SYSTEMTIME;
use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_MEMORY, SND_NODEFAULT, SND_SYNC};
use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
use windows_sys::Win32::System::SystemInformation::GetLocalTime;

/// CREATE_NO_WINDOW: 子プロセスにコンソール窓を出さない
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// `GetLocalTime` によるローカルの (時, 分)
pub fn local_hour_minute() -> Option<(i32, i32)> {
    let mut st = std::mem::MaybeUninit::<SYSTEMTIME>::uninit();
    // SAFETY: GetLocalTime は渡した SYSTEMTIME を必ず全て書き込む
    let st = unsafe {
        GetLocalTime(st.as_mut_ptr());
        st.assume_init()
    };
    Some((i32::from(st.wHour), i32::from(st.wMinute)))
}

/// メモリ上の WAV を別スレッドで鳴らす（呼び出し側を止めない）
pub fn play_wav_async(wav: Vec<u8>) {
    std::thread::spawn(move || {
        // SAFETY: SND_MEMORY では pszsound は WAV の先頭を指す。SND_SYNC なので再生が終わるまで wav は生きている
        unsafe {
            let _ = PlaySoundW(
                wav.as_ptr().cast(),
                std::ptr::null_mut(),
                SND_SYNC | SND_NODEFAULT | SND_MEMORY,
            );
        }
    });
}

pub fn open_url(safe_url: &str) {
    let _ = Command::new("rundll32.exe")
        .args(["url.dll,FileProtocolHandler", safe_url])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

pub fn open_local_file(path: &std::path::Path) {
    let _ = Command::new("rundll32.exe")
        .arg("url.dll,FileProtocolHandler")
        .arg(path)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

pub fn attach_parent_console() {
    // SAFETY: 親プロセスのコンソールへの接続を試すだけ。失敗（親にコンソールが無い）は無視してよい
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}
