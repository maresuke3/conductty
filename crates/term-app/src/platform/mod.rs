//! OS ごとの副作用（ローカル時刻・通知音・URL 起動・コンソール接続・保存先）のディスパッチ
//! （一方向依存: `main.rs` / `cli` -> `platform` -> 各 OS 実装。各 OS 実装は親を参照しない）。

use std::path::PathBuf;

use term_core::url::validate_http_url;

#[cfg(target_os = "macos")]
mod macos;

#[cfg(target_os = "linux")]
mod linux;

#[cfg(target_os = "windows")]
mod windows;

/// ローカル時刻の 0 時からの分（0〜1440）。取れなければ None
pub fn current_local_minutes() -> Option<u16> {
    #[cfg(target_os = "macos")]
    let hm = macos::local_hour_minute();
    #[cfg(target_os = "linux")]
    let hm = linux::local_hour_minute();
    #[cfg(target_os = "windows")]
    let hm = windows::local_hour_minute();
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    let hm: Option<(i32, i32)> = None;
    let (h, m) = hm?;
    minutes_of_day(h, m)
}

/// 時・分を 0 時からの分にする（負の値は None、上限は 1440）
fn minutes_of_day(hour: i32, minute: i32) -> Option<u16> {
    let h = u16::try_from(hour).ok()?;
    let m = u16::try_from(minute).ok()?;
    Some(h.saturating_mul(60).saturating_add(m).min(1440))
}

pub fn play_notification_sound() {
    #[cfg(target_os = "macos")]
    macos::play_notification_sound();

    #[cfg(target_os = "linux")]
    linux::play_notification_sound();

    #[cfg(target_os = "windows")]
    windows::play_wav_async(build_chime_wav());
}

/// http(s) の URL だけを OS の既定ブラウザで開く
pub fn open_url(url: &str) {
    let Ok(safe_url) = validate_http_url(url) else {
        return;
    };

    #[cfg(target_os = "macos")]
    macos::open_url(safe_url);

    #[cfg(target_os = "linux")]
    linux::open_url(safe_url);

    #[cfg(target_os = "windows")]
    windows::open_url(safe_url);

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    let _ = safe_url;
}

/// ローカルファイルを OS の既定アプリで開く（制御文字を含むパスは拒否）
pub fn open_local_file(path: &std::path::Path) {
    let raw = path.to_string_lossy();
    if raw.is_empty() || raw.chars().any(char::is_control) || !path.exists() {
        return;
    }

    #[cfg(target_os = "macos")]
    macos::open_local_file(path);

    #[cfg(target_os = "linux")]
    linux::open_local_file(path);

    #[cfg(target_os = "windows")]
    windows::open_local_file(path);

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    let _ = path;
}

/// CLI サブコマンドのときだけ、GUI サブシステムの exe でも親のコンソールへ出力できるようにする（Windows 以外は何もしない）
pub fn attach_parent_console_for_cli(args: &[String]) {
    #[cfg(target_os = "windows")]
    if args.get(1).is_some_and(|s| s != "--mux") {
        windows::attach_parent_console();
    }

    #[cfg(not(target_os = "windows"))]
    let _ = args;
}

pub fn session_file_path() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    if let Ok(appdata) = std::env::var("APPDATA") {
        return Some(
            PathBuf::from(appdata)
                .join("conductty")
                .join("session.json"),
        );
    }
    std::env::var("HOME")
        .ok()
        .map(|h| PathBuf::from(h).join(".config/conductty/session.json"))
}

/// 通知音の WAV（16bit モノラル PCM、880Hz → 1174.66Hz の 2 音）。Windows の PlaySoundW にメモリから渡す
#[cfg(any(target_os = "windows", test))]
fn build_chime_wav() -> Vec<u8> {
    const SAMPLE_RATE: u32 = 22_050;
    const DURATION_MS: u32 = 220;
    let total_samples = (SAMPLE_RATE * DURATION_MS / 1000) as usize;
    let data_bytes = (total_samples * 2) as u32;
    let mut buf = Vec::with_capacity(44 + data_bytes as usize);
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    buf.extend_from_slice(b"WAVEfmt ");
    buf.extend_from_slice(&16u32.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes()); // PCM
    buf.extend_from_slice(&1u16.to_le_bytes()); // Mono
    buf.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    buf.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes());
    buf.extend_from_slice(&2u16.to_le_bytes());
    buf.extend_from_slice(&16u16.to_le_bytes());
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_bytes.to_le_bytes());
    let half = total_samples / 2;
    for i in 0..total_samples {
        let t = i as f32 / SAMPLE_RATE as f32;
        let freq = if i < half { 880.0 } else { 1174.66 };
        let local_t = (i % half) as f32 / half as f32;
        let env = (local_t * 12.0).min(1.0) * (1.0 - local_t).powf(1.5);
        let sample = ((2.0 * std::f32::consts::PI * freq * t).sin() * env * 9000.0) as i16;
        buf.extend_from_slice(&sample.to_le_bytes());
    }
    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minutes_of_day_converts_and_rejects_negative() {
        assert_eq!(minutes_of_day(0, 0), Some(0));
        assert_eq!(minutes_of_day(13, 45), Some(13 * 60 + 45));
        assert_eq!(minutes_of_day(24, 30), Some(1440));
        assert_eq!(minutes_of_day(-1, 0), None);
        assert_eq!(minutes_of_day(1, -5), None);
    }

    #[test]
    fn current_local_minutes_is_within_a_day() {
        if let Some(m) = current_local_minutes() {
            assert!(m <= 1440);
        }
    }

    #[test]
    fn chime_wav_has_consistent_riff_header() {
        let wav = build_chime_wav();
        let u32_at = |i: usize| u32::from_le_bytes(wav[i..i + 4].try_into().unwrap());
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..16], b"WAVEfmt ");
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(u32_at(4) as usize, wav.len() - 8);
        assert_eq!(u32_at(40) as usize, wav.len() - 44);
        assert_eq!(u32_at(24), 22_050);
        // 22050Hz * 220ms = 4851 サンプル × 2 バイト
        assert_eq!(wav.len(), 44 + 4851 * 2);
    }
}
