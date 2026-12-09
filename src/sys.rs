//! Which file to run for the system programs the app starts: explorer and
//! cmd on Windows, ssh and scp everywhere.

use std::path::PathBuf;

/// The program to start for `name` (`explorer`, `cmd`, `ssh` or `scp`).
///
/// For now the bare name, as the app has always started them: the tests
/// below say why that is wrong on Windows, and fail until it is fixed.
#[cfg_attr(not(test), allow(dead_code))]
pub fn program(name: &str) -> PathBuf {
    PathBuf::from(name)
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
