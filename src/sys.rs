//! Which file to run for the system programs the app starts: explorer and
//! cmd on Windows, ssh and scp everywhere.

use std::path::PathBuf;

/// The program to start for `name` (`explorer`, `cmd`, `ssh` or `scp`).
///
/// Windows looks up a program started by bare name in the app's own folder
/// before anywhere else, so a file planted next to a portable app (in
/// Downloads, say) would run instead of the real one. Hence full paths
/// there: explorer and cmd from the Windows folder, ssh and scp from the
/// `PATH` (never from the app's folder), else from Windows' own OpenSSH.
/// Elsewhere a bare name is only looked up on the `PATH`, and stays.
pub fn program(name: &str) -> PathBuf {
    #[cfg(windows)]
    {
        let root = windows_dir();
        match name {
            "explorer" => root.join("explorer.exe"),
            "cmd" => root.join("System32").join("cmd.exe"),
            _ => {
                let file = format!("{name}.exe");
                on_path(&file).unwrap_or_else(|| root.join("System32").join("OpenSSH").join(file))
            }
        }
    }
    #[cfg(not(windows))]
    {
        PathBuf::from(name)
    }
}

/// The Windows folder (`C:\Windows`).
#[cfg(windows)]
pub fn windows_dir() -> PathBuf {
    std::env::var_os("SystemRoot").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
}

/// `file` in the first folder of the `PATH` that has it, skipping the app's
/// own folder and entries that depend on the current folder.
#[cfg(windows)]
fn on_path(file: &str) -> Option<PathBuf> {
    let app = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.to_path_buf()));
    let same = |a: &std::path::Path, b: &std::path::Path| match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy()),
    };
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .filter(|d| d.is_absolute() && !app.as_deref().is_some_and(|a| same(a, d)))
        .map(|d| d.join(file))
        .find(|f| f.is_file())
}

#[cfg(all(test, windows))]
mod tests {
    use super::program;
    use std::path::PathBuf;

    fn app_folder() -> PathBuf {
        std::env::current_exe().unwrap().parent().unwrap().to_path_buf()
    }

    fn windows_folder() -> PathBuf {
        PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into()))
    }

    #[test]
    fn explorer_and_cmd_come_from_the_windows_folder() {
        assert_eq!(program("explorer"), windows_folder().join("explorer.exe"));
        assert_eq!(program("cmd"), windows_folder().join(r"System32\cmd.exe"));
    }

    #[test]
    fn ssh_and_scp_are_never_looked_up_in_the_app_folder() {
        for name in ["ssh", "scp"] {
            let p = program(name);
            assert!(p.is_absolute(), "{name} is started by bare name ({}): Windows looks in the app's folder first", p.display());
            assert_ne!(p.parent(), Some(app_folder().as_path()), "{name} comes from the app's folder");
        }
    }
}
