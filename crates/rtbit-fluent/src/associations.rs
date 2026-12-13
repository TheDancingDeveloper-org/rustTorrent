//! "Associate with .torrent files and magnet links" (WI-5542), for the signed-in user.
//!
//! Windows: the `magnet` URL protocol and the `rustTorrent.torrent` ProgID under
//! `HKCU\Software\Classes`, written with `reg.exe` like [`crate::autostart`]. Linux: a
//! `.desktop` file in `$XDG_DATA_HOME/applications` with the magnet scheme and the BitTorrent
//! MIME type, made the default with `xdg-mime`. macOS: the app bundle's `Info.plist` declares
//! both (`packaging/macos/Info.plist`), so there is nothing to do at run time.

use std::path::{Path, PathBuf};

/// The `.desktop` file name and the ProgID prefix.
pub const DESKTOP_ID: &str = "rustTorrent.desktop";
/// The MIME types the `.desktop` file handles.
pub const MIME_TYPES: [&str; 2] = ["x-scheme-handler/magnet", "application/x-bittorrent"];
/// The Windows ProgID for `.torrent` files (the same one the MSI writes).
pub const PROG_ID: &str = "rustTorrent.torrent";

/// Register or unregister the running executable.
pub fn set_enabled(enabled: bool) -> std::io::Result<()> {
    let exe = std::env::current_exe()?;
    platform::set_enabled(enabled, &exe)
}

/// The application entry that opens magnets and `.torrent` files.
#[must_use]
pub fn desktop_entry(exe: &Path) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName=rustTorrent\nComment=BitTorrent client\n\
         Exec={} %U\nIcon=rustTorrent\nTerminal=false\nCategories=Network;FileTransfer;P2P;\n\
         MimeType={};\n",
        crate::autostart::exec_arg(&exe.display().to_string()),
        MIME_TYPES.join(";")
    )
}

/// `$XDG_DATA_HOME/applications/rustTorrent.desktop`.
#[must_use]
pub fn desktop_file(data_home: &Path) -> PathBuf {
    data_home.join("applications").join(DESKTOP_ID)
}

/// The `reg.exe` argument lists that register (or remove) the per-user associations.
#[must_use]
pub fn reg_commands(enabled: bool, exe: &Path) -> Vec<Vec<String>> {
    const CLASSES: &str = r"HKCU\Software\Classes";
    let open = format!("\"{}\" \"%1\"", exe.display());
    let icon = format!("\"{}\",0", exe.display());
    let add = |key: &str, name: Option<&str>, data: &str| {
        let mut args = vec!["add".to_owned(), format!(r"{CLASSES}\{key}")];
        match name {
            Some(name) => args.extend(["/v".to_owned(), name.to_owned()]),
            None => args.push("/ve".to_owned()),
        }
        args.extend(["/t", "REG_SZ", "/d", data, "/f"].map(str::to_owned));
        args
    };
    let delete = |key: &str| {
        vec![
            "delete".to_owned(),
            format!(r"{CLASSES}\{key}"),
            "/f".to_owned(),
        ]
    };
    if enabled {
        vec![
            add("magnet", None, "URL:Magnet Protocol"),
            add("magnet", Some("URL Protocol"), ""),
            add(r"magnet\DefaultIcon", None, &icon),
            add(r"magnet\shell\open\command", None, &open),
            add(PROG_ID, None, "BitTorrent file"),
            add(&format!(r"{PROG_ID}\DefaultIcon"), None, &icon),
            add(&format!(r"{PROG_ID}\shell\open\command"), None, &open),
            add(".torrent", None, PROG_ID),
            add(".torrent", Some("Content Type"), "application/x-bittorrent"),
            add(r".torrent\OpenWithProgids", Some(PROG_ID), ""),
        ]
    } else {
        vec![
            delete("magnet"),
            delete(PROG_ID),
            vec![
                "delete".to_owned(),
                format!(r"{CLASSES}\.torrent\OpenWithProgids"),
                "/v".to_owned(),
                PROG_ID.to_owned(),
                "/f".to_owned(),
            ],
        ]
    }
}

#[cfg(windows)]
mod platform {
    use std::os::windows::process::CommandExt;
    use std::path::Path;
    use std::process::{Command, Stdio};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    pub fn set_enabled(enabled: bool, exe: &Path) -> std::io::Result<()> {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        let reg = Path::new(&root).join("System32").join("reg.exe");
        for args in super::reg_commands(enabled, exe) {
            let status = Command::new(&reg)
                .args(&args)
                .creation_flags(CREATE_NO_WINDOW)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()?;
            // Deleting a key that is not there fails; that is already "off".
            if !status.success() && enabled {
                return Err(std::io::Error::other(format!("reg.exe failed ({status})")));
            }
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use std::path::Path;
    use std::process::{Command, Stdio};

    pub fn set_enabled(enabled: bool, exe: &Path) -> std::io::Result<()> {
        let data_home = directories::BaseDirs::new()
            .map(|dirs| dirs.data_dir().to_path_buf())
            .ok_or_else(|| std::io::Error::other("no home directory"))?;
        let file = super::desktop_file(&data_home);
        if !enabled {
            return match std::fs::remove_file(&file) {
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                other => other,
            };
        }
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&file, super::desktop_entry(exe))?;
        let status = Command::new("xdg-mime")
            .arg("default")
            .arg(super::DESKTOP_ID)
            .args(super::MIME_TYPES)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|err| std::io::Error::other(format!("xdg-mime: {err}")))?;
        if status.success() {
            Ok(())
        } else {
            Err(std::io::Error::other(format!("xdg-mime failed ({status})")))
        }
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod platform {
    pub fn set_enabled(_enabled: bool, _exe: &std::path::Path) -> std::io::Result<()> {
        // macOS: declared in the bundle's Info.plist.
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_entry_handles_magnets_and_torrents_with_the_quoted_exe() {
        let entry = desktop_entry(Path::new("/opt/rust torrent/rtbit-fluent"));
        assert!(entry.contains("Exec=\"/opt/rust torrent/rtbit-fluent\" %U\n"));
        assert!(entry.contains("MimeType=x-scheme-handler/magnet;application/x-bittorrent;\n"));
        assert_eq!(
            desktop_file(Path::new("/home/u/.local/share")),
            Path::new("/home/u/.local/share/applications/rustTorrent.desktop")
        );
    }

    #[test]
    fn registry_commands_set_the_protocol_and_progid_under_hkcu() {
        let on = reg_commands(true, Path::new(r"C:\Apps\rtbit-fluent.exe"));
        let command = on
            .iter()
            .find(|a| a[1] == r"HKCU\Software\Classes\magnet\shell\open\command")
            .unwrap();
        assert_eq!(command[6], r#""C:\Apps\rtbit-fluent.exe" "%1""#);
        assert!(
            on.iter().any(|a| a[1] == r"HKCU\Software\Classes\magnet"
                && a.contains(&"URL Protocol".to_owned()))
        );
        assert!(
            on.iter()
                .any(|a| a[1] == r"HKCU\Software\Classes\.torrent"
                    && a.contains(&PROG_ID.to_owned()))
        );
        assert!(on.iter().all(|a| a[0] == "add" && a[1].starts_with("HKCU")));
        let off = reg_commands(false, Path::new("x"));
        assert!(off.iter().all(|a| a[0] == "delete"));
    }
}
