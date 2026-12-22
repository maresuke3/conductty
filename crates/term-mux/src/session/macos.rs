use std::process::{Command, Stdio};

/// ログアウト等で Mach bootstrap が失効したプロセスでは `launchctl managername` が失敗する
/// （その配下では DNS 解決などが一切できなくなる）
pub fn is_session_healthy() -> bool {
    Command::new("/bin/launchctl")
        .arg("managername")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}
