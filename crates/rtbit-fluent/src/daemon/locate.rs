//! Finding the `rtbit` binary the app manages.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// The daemon's file name on this platform.
pub const RTBIT_BINARY: &str = if cfg!(windows) { "rtbit.exe" } else { "rtbit" };

/// Where distribution packages install the daemon on Linux.
#[cfg(not(windows))]
const SYSTEM_DIRS: &[&str] = &["/usr/lib/rusttorrent"];
#[cfg(windows)]
const SYSTEM_DIRS: &[&str] = &[];

/// Find `rtbit` for this process. Windows: beside the app's executable only. Linux: beside the
/// executable, then `/usr/lib/rusttorrent/rtbit`, then `PATH`.
pub fn locate_rtbit() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok();
    let path = std::env::var_os("PATH");
    let system: Vec<&Path> = SYSTEM_DIRS.iter().map(Path::new).collect();
    locate_rtbit_in(exe.as_deref(), path.as_deref(), &system, cfg!(not(windows)))
}

/// The lookup behind [`locate_rtbit`], with its inputs passed in: the app's executable, the
/// `PATH` value, the system directories to try, and whether `PATH` is searched at all.
pub fn locate_rtbit_in(
    current_exe: Option<&Path>,
    path_var: Option<&OsStr>,
    system_dirs: &[&Path],
    search_path: bool,
) -> Option<PathBuf> {
    let sibling = current_exe
        .and_then(Path::parent)
        .map(|dir| dir.join(RTBIT_BINARY));
    let system = system_dirs.iter().map(|dir| dir.join(RTBIT_BINARY));
    let on_path = path_var
        .filter(|_| search_path)
        .map(|value| {
            std::env::split_paths(value)
                .map(|dir| dir.join(RTBIT_BINARY))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    sibling
        .into_iter()
        .chain(system)
        .chain(on_path)
        .find(|candidate| candidate.is_file())
}

#[cfg(test)]
mod tests {
    use super::{RTBIT_BINARY, locate_rtbit_in};
    use std::path::Path;

    fn touch(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"").unwrap();
    }

    #[test]
    fn sibling_wins_then_system_then_path() {
        let root = tempfile::tempdir().unwrap();
        let app = root.path().join("app");
        let system = root.path().join("usr-lib");
        let on_path = root.path().join("bin");
        let exe = app.join("rtbit-fluent");
        let path_var = std::env::join_paths([&on_path]).unwrap();
        let find = || locate_rtbit_in(Some(&exe), Some(&path_var), &[system.as_path()], true);

        assert_eq!(find(), None, "nothing installed");
        touch(&on_path.join(RTBIT_BINARY));
        assert_eq!(find(), Some(on_path.join(RTBIT_BINARY)));
        touch(&system.join(RTBIT_BINARY));
        assert_eq!(find(), Some(system.join(RTBIT_BINARY)));
        touch(&app.join(RTBIT_BINARY));
        assert_eq!(find(), Some(app.join(RTBIT_BINARY)));
    }

    #[test]
    fn path_is_ignored_when_not_searched() {
        let root = tempfile::tempdir().unwrap();
        let on_path = root.path().join("bin");
        touch(&on_path.join(RTBIT_BINARY));
        let path_var = std::env::join_paths([&on_path]).unwrap();
        let exe = root.path().join("app").join("rtbit-fluent");
        assert_eq!(
            locate_rtbit_in(Some(&exe), Some(&path_var), &[], false),
            None
        );
    }

    #[test]
    fn a_directory_named_rtbit_is_not_the_binary() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join(RTBIT_BINARY)).unwrap();
        let exe = root.path().join("rtbit-fluent");
        assert_eq!(locate_rtbit_in(Some(&exe), None, &[], true), None);
    }
}
