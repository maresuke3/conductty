//! OS ごとのデスクトップ通知ディスパッチ（一方向依存: `main.rs` -> `notify` -> 各 OS 実装）。

use term_core::layout::PaneId;

#[cfg(target_os = "macos")]
mod macos;

#[cfg(target_os = "linux")]
mod linux;

#[cfg(target_os = "windows")]
mod windows;

#[allow(unused_variables)]
pub fn init<F>(on_click: F)
where
    F: Fn(PaneId) + Send + Sync + 'static,
{
    #[cfg(target_os = "macos")]
    macos::init(on_click);
}

pub fn send(title: &str, body: &str, pane_id: Option<PaneId>) {
    #[cfg(target_os = "macos")]
    macos::send(title, body, pane_id);

    #[cfg(target_os = "linux")]
    {
        let _ = pane_id;
        linux::send(title, body);
    }

    #[cfg(target_os = "windows")]
    {
        let _ = pane_id;
        windows::send(title, body);
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    let _ = (title, body, pane_id);
}
