use std::os::windows::process::CommandExt;
use std::process::Command;

pub fn send(title: &str, body: &str) {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let script = r#"
[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] > $null
[Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom.XmlDocument, ContentType = WindowsRuntime] > $null
$t = [System.Security.SecurityElement]::Escape($env:CONDUCTTY_NOTIFY_TITLE)
$b = [System.Security.SecurityElement]::Escape($env:CONDUCTTY_NOTIFY_BODY)
$xml = New-Object Windows.Data.Xml.Dom.XmlDocument
$xml.LoadXml("<toast><visual><binding template='ToastGeneric'><text>$t</text><text>$b</text></binding></visual></toast>")
$toast = [Windows.UI.Notifications.ToastNotification]::new($xml)
[Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier('{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\WindowsPowerShell\v1.0\powershell.exe').Show($toast)
"#;
    let _ = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            script,
        ])
        .env("CONDUCTTY_NOTIFY_TITLE", title)
        .env("CONDUCTTY_NOTIFY_BODY", body)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}
