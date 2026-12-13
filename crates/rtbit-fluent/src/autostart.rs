//! "Start rustTorrent when I sign in" (WI-5412), off by default.
//!
//! Windows: a value under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, written with
//! `reg.exe` so no registry bindings are needed. Linux: an XDG autostart `.desktop` file.
//! Both start the app with [`MINIMIZED_ARG`], so it opens in the tray.

use std::path::{Path, PathBuf};

/// Start straight into the tray, without a window.
pub const MINIMIZED_ARG: &str = "--minimized";

/// The Run value name and the `.desktop` file stem.
const ENTRY: &str = "rustTorrent";

/// Turn start-at-login on or off for the running executable.
pub fn set_enabled(enabled: bool) -> std::io::Result<()> {
    let exe = std::env::current_exe()?;
    platform::set_enabled(enabled, &exe)
}

/// The XDG autostart entry for `exe`.
#[must_use]
pub fn desktop_entry(exe: &Path) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName=rustTorrent\nExec={} {MINIMIZED_ARG}\n\
         X-GNOME-Autostart-enabled=true\nNoDisplay=false\nTerminal=false\n",
        exec_arg(&exe.display().to_string())
    )
}

/// Quote one `Exec` argument per the Desktop Entry spec: inside double quotes, `"`, `` ` ``,
/// `$` and `\` are escaped with a backslash. The key's value is a string, so each backslash
/// is then escaped once more for the string type; `%` becomes `%%` (field codes).
#[must_use]
pub(crate) fn exec_arg(arg: &str) -> String {
    let mut quoted = String::from("\"");
    for ch in arg.chars() {
        match ch {
            '"' | '`' | '$' | '\\' => {
                quoted.push('\\');
                quoted.push(ch);
            }
            '%' => quoted.push_str("%%"),
            _ => quoted.push(ch),
        }
    }
    quoted.push('"');
    // The general string escaping of the value: `\` → `\\`.
    quoted.replace('\\', "\\\\")
}

/// `$XDG_CONFIG_HOME/autostart/rustTorrent.desktop`.
#[must_use]
pub fn desktop_file(config_home: &Path) -> PathBuf {
    config_home
        .join("autostart")
        .join(format!("{ENTRY}.desktop"))
}

#[cfg(windows)]
mod platform {
    use std::os::windows::process::CommandExt;
    use std::path::Path;
    use std::process::{Command, Stdio};

    const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    pub fn set_enabled(enabled: bool, exe: &Path) -> std::io::Result<()> {
        // The absolute path, so a `reg.exe` beside the app or on PATH is never run.
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        let mut cmd = Command::new(Path::new(&root).join("System32").join("reg.exe"));
        cmd.creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if enabled {
            let data = format!("\"{}\" {}", exe.display(), super::MINIMIZED_ARG);
            cmd.args(["add", RUN_KEY, "/v", super::ENTRY, "/t", "REG_SZ", "/d"])
                .arg(data)
                .arg("/f");
        } else {
            cmd.args(["delete", RUN_KEY, "/v", super::ENTRY, "/f"]);
        }
        let status = cmd.status()?;
        // Deleting a value that is not there fails; that is already "off".
        if status.success() || !enabled {
            Ok(())
        } else {
            Err(std::io::Error::other(format!("reg.exe failed ({status})")))
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use std::path::Path;

    pub fn set_enabled(enabled: bool, exe: &Path) -> std::io::Result<()> {
        let config_home = directories::BaseDirs::new()
            .map(|dirs| dirs.config_dir().to_path_buf())
            .ok_or_else(|| std::io::Error::other("no home directory"))?;
        let file = super::desktop_file(&config_home);
        if enabled {
            if let Some(dir) = file.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(&file, super::desktop_entry(exe))
        } else {
            match std::fs::remove_file(&file) {
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                other => other,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_entry_starts_minimized_from_the_quoted_exe() {
        let entry = desktop_entry(Path::new("/opt/rust torrent/rtbit-fluent"));
        assert!(entry.contains("Exec=\"/opt/rust torrent/rtbit-fluent\" --minimized\n"));
        assert!(entry.starts_with("[Desktop Entry]\n"));
        assert_eq!(
            desktop_file(Path::new("/home/u/.config")),
            Path::new("/home/u/.config/autostart/rustTorrent.desktop")
        );
    }

    #[test]
    fn exec_arg_escapes_reserved_characters() {
        assert_eq!(exec_arg("/opt/a b/app"), r#""/opt/a b/app""#);
        // `"` `` ` `` `$` get one backslash, which the string escaping then doubles;
        // a literal backslash becomes `\\\\` (escaped twice).
        assert_eq!(
            exec_arg(r#"/o"p`t$x\y/100%"#),
            r#""/o\\"p\\`t\\$x\\\\y/100%%""#
        );
    }
}
