// SPDX-License-Identifier: GPL-3.0-or-later

//! Reads the desktop's light/dark theme on Linux, where winit does not report it.

use std::process::Command;

use eframe::egui::Theme;

/// Returns the desktop theme, or `None` if the settings portal does not respond.
pub fn desktop() -> Option<Theme> {
    let output = Command::new("dbus-send")
        .args([
            "--reply-timeout=100",
            "--print-reply=literal",
            "--dest=org.freedesktop.portal.Desktop",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.Settings.Read",
            "string:org.freedesktop.appearance",
            "string:color-scheme",
        ])
        .output()
        .ok()?;
    parse(&String::from_utf8(output.stdout).ok()?)
}

/// Parses a reply like `variant       variant          uint32 1`.
fn parse(reply: &str) -> Option<Theme> {
    let (_, value) = reply.trim().rsplit_once("uint32 ")?;
    // 2 means light; 0 means no preference (which GNOME reports for its light style).
    Some(match value {
        "1" => Theme::Dark,
        _ => Theme::Light,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_portal_replies() {
        let reply = |value| format!("   variant       variant          uint32 {value}\n");
        assert_eq!(parse(&reply(0)), Some(Theme::Light));
        assert_eq!(parse(&reply(1)), Some(Theme::Dark));
        assert_eq!(parse(&reply(2)), Some(Theme::Light));
        assert_eq!(parse(""), None);
    }
}
