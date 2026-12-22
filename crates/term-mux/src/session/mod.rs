//! conductty-server が動いているログインセッションの健全性チェック（OS ごとに実装を分ける）。

#[cfg(target_os = "macos")]
mod macos;

#[cfg(target_os = "linux")]
mod linux;

#[cfg(target_os = "windows")]
mod windows;

#[cfg(target_os = "macos")]
pub use macos::is_session_healthy;

#[cfg(target_os = "linux")]
pub use linux::is_session_healthy;

#[cfg(target_os = "windows")]
pub use windows::is_session_healthy;
