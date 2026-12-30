#[cfg(windows)]
use crate::branding::APP_NAME;

/// Command-line flag written into the startup entry when "start minimized" is on.
pub const MINIMIZED_ARG: &str = "--minimized";

/// Sync the OS autostart entry with the current settings.
///
/// - Windows: `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`
/// - macOS: `~/Library/LaunchAgents/com.rusticdl.app.plist`
/// - Other platforms: no-op success.
pub fn apply_launch_at_startup(enabled: bool, start_minimized: bool) -> Result<(), String> {
    #[cfg(windows)]
    {
        windows_impl::apply(enabled, start_minimized)
    }
    #[cfg(target_os = "macos")]
    {
        macos_impl::apply(enabled, start_minimized)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (enabled, start_minimized);
        Ok(())
    }
}

/// LaunchAgent bundle label used for macOS login-item persistence.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub const MACOS_LAUNCH_AGENT_LABEL: &str = "com.rusticdl.app";

/// Render the LaunchAgent XML plist for macOS login startup (pure & unit-tested).
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub fn render_macos_launch_agent_plist(exe_path: &str, start_minimized: bool) -> String {
    let escaped_exe = escape_plist_xml(exe_path);
    let min_arg = if start_minimized {
        format!("\n        <string>{MINIMIZED_ARG}</string>")
    } else {
        String::new()
    };
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{MACOS_LAUNCH_AGENT_LABEL}</string>
    <key>ProgramArguments</key>
    <array>
        <string>{escaped_exe}</string>{min_arg}
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>ProcessType</key>
    <string>Interactive</string>
</dict>
</plist>
"#
    )
}

#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn escape_plist_xml(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

/// Whether the process was launched with the minimized / tray-start flag.
pub fn launched_minimized() -> bool {
    std::env::args().any(|arg| arg == MINIMIZED_ARG)
}

#[cfg(windows)]
mod windows_impl {
    use super::{APP_NAME, MINIMIZED_ARG};
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW, HKEY_CURRENT_USER, KEY_WRITE,
        REG_SZ,
    };

    const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

    pub(super) fn apply(enabled: bool, start_minimized: bool) -> Result<(), String> {
        if enabled {
            set_run_value(start_minimized)
        } else {
            remove_run_value()
        }
    }

    fn set_run_value(start_minimized: bool) -> Result<(), String> {
        let exe =
            std::env::current_exe().map_err(|e| format!("Could not resolve exe path: {e}"))?;
        let exe_str = exe.to_string_lossy();
        let command = if start_minimized {
            format!("\"{exe_str}\" {MINIMIZED_ARG}")
        } else {
            format!("\"{exe_str}\"")
        };

        let subkey = wide_null(RUN_SUBKEY);
        let value_name = wide_null(APP_NAME);
        let data = wide_null(&command);
        // REG_SZ payload is the wide string including the terminating NUL, as bytes.
        let data_bytes: &[u8] =
            unsafe { std::slice::from_raw_parts(data.as_ptr() as *const u8, data.len() * 2) };

        unsafe {
            let mut hkey = Default::default();
            let status = RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey.as_ptr()),
                None,
                KEY_WRITE,
                &mut hkey,
            );
            if status != ERROR_SUCCESS {
                return Err(format!(
                    "Could not open Startup registry key (error {}).",
                    status.0
                ));
            }
            let set = RegSetValueExW(
                hkey,
                PCWSTR(value_name.as_ptr()),
                None,
                REG_SZ,
                Some(data_bytes),
            );
            let _ = RegCloseKey(hkey);
            if set != ERROR_SUCCESS {
                return Err(format!(
                    "Could not write Startup registry value (error {}).",
                    set.0
                ));
            }
        }
        Ok(())
    }

    fn remove_run_value() -> Result<(), String> {
        let subkey = wide_null(RUN_SUBKEY);
        let value_name = wide_null(APP_NAME);
        unsafe {
            let mut hkey = Default::default();
            let status = RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey.as_ptr()),
                None,
                KEY_WRITE,
                &mut hkey,
            );
            if status != ERROR_SUCCESS {
                return Ok(());
            }
            let _ = RegDeleteValueW(hkey, PCWSTR(value_name.as_ptr()));
            let _ = RegCloseKey(hkey);
        }
        Ok(())
    }

    fn wide_null(s: &str) -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }
}

#[cfg(target_os = "macos")]
mod macos_impl {
    use super::{render_macos_launch_agent_plist, MACOS_LAUNCH_AGENT_LABEL};
    use std::path::PathBuf;

    fn plist_path() -> Result<PathBuf, String> {
        let home = dirs::home_dir()
            .ok_or_else(|| "Could not resolve home directory for LaunchAgents.".to_string())?;
        Ok(home
            .join("Library/LaunchAgents")
            .join(format!("{MACOS_LAUNCH_AGENT_LABEL}.plist")))
    }

    pub(super) fn apply(enabled: bool, start_minimized: bool) -> Result<(), String> {
        let path = plist_path()?;
        if !enabled {
            match std::fs::remove_file(&path) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(format!("Could not remove LaunchAgent plist: {e}")),
            }
        } else {
            let exe =
                std::env::current_exe().map_err(|e| format!("Could not resolve app path: {e}"))?;
            let exe = exe.canonicalize().unwrap_or(exe);
            let exe_str = exe
                .to_str()
                .ok_or_else(|| "App executable path is not valid UTF-8.".to_string())?;
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("Could not create LaunchAgents directory: {e}"))?;
            }
            let plist = render_macos_launch_agent_plist(exe_str, start_minimized);
            std::fs::write(&path, plist)
                .map_err(|e| format!("Could not write LaunchAgent plist: {e}"))?;
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_launch_agent_plist_includes_label_exe_and_optional_minimized_flag() {
        let normal = render_macos_launch_agent_plist(
            "/Applications/RusticDL.app/Contents/MacOS/rusticdl",
            false,
        );
        assert!(normal.contains(MACOS_LAUNCH_AGENT_LABEL));
        assert!(
            normal.contains("<string>/Applications/RusticDL.app/Contents/MacOS/rusticdl</string>")
        );
        assert!(!normal.contains(MINIMIZED_ARG));
        assert!(normal.contains("<key>RunAtLoad</key>\n    <true/>"));

        let minimized = render_macos_launch_agent_plist("/Users/a&b/Rustic<DL>/rusticdl", true);
        assert!(minimized.contains("/Users/a&amp;b/Rustic&lt;DL&gt;/rusticdl"));
        assert!(minimized.contains(&format!("<string>{MINIMIZED_ARG}</string>")));
    }
}
