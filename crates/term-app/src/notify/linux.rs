use std::process::Command;

pub fn send(title: &str, body: &str) {
    let _ = Command::new("notify-send")
        .args(["--", title, body])
        .spawn();
}
