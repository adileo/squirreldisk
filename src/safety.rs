//! Guard rails against deleting things that would break the system.
//!
//! Three verdicts:
//! * `Forbidden` – never deleted, whatever the user says.
//! * `Caution`   – allowed only after an explicit extra confirmation.
//! * `Ok`.

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Ok,
    Caution(String),
    Forbidden(String),
}

impl Verdict {
    pub fn is_forbidden(&self) -> bool {
        matches!(self, Verdict::Forbidden(_))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Os {
    Mac,
    Linux,
    Windows,
}

impl Os {
    pub fn current() -> Os {
        if cfg!(target_os = "macos") {
            Os::Mac
        } else if cfg!(windows) {
            Os::Windows
        } else {
            Os::Linux
        }
    }
}

/// Normalises a path for comparisons: forward slashes, no `.`, `..`, doubled
/// or trailing slashes; on Windows lower-case and without the `\\?\` and
/// `\\.\` prefixes, so every spelling of a place compares equal.
fn norm(p: &str, os: Os) -> String {
    let mut s = p.replace('\\', "/");
    let mut keep = 0; // leading parts `..` can't climb above: a drive, or a UNC server and share
    let mut verbatim = false;
    if os == Os::Windows {
        s = s.to_lowercase();
        if let Some(rest) = s.strip_prefix("//?/unc/") {
            s = format!("//{rest}");
            verbatim = true;
        } else if let Some(rest) = s.strip_prefix("//?/") {
            s = rest.to_string();
            verbatim = true;
        } else if let Some(rest) = s.strip_prefix("//./") {
            s = rest.to_string();
        }
        keep = if s.starts_with("//") { 2 } else { usize::from(s.as_bytes().get(1) == Some(&b':')) };
    }
    let prefix = if keep == 2 { "//" } else if s.starts_with('/') { "/" } else { "" };
    let mut parts: Vec<&str> = Vec::new();
    for seg in s.split('/') {
        match seg {
            "" | "." => {}
            ".." if parts.len() > keep => {
                parts.pop();
            }
            ".." if prefix.is_empty() && keep == 0 => parts.push(seg), // relative: leave it
            ".." => {}
            // Windows drops trailing dots and spaces from names ("C:\\Windows." is
            // "C:\\Windows"), except in a \\?\ path
            _ if os == Os::Windows && !verbatim => {
                let t = seg.trim_end_matches(['.', ' ']);
                if !t.is_empty() {
                    parts.push(t);
                }
            }
            _ => parts.push(seg),
        }
    }
    let mut out = format!("{prefix}{}", parts.join("/"));
    if keep == 1 && parts.len() == 1 {
        out.push('/'); // "c:" is "c:/"
    }
    out
}

fn is_under(path: &str, base: &str) -> bool {
    path == base || (path.starts_with(base) && (base.ends_with('/') || path[base.len()..].starts_with('/')))
}

/// `path` is `base` itself or one of its ancestors.
fn contains(path: &str, base: &str) -> bool {
    is_under(base, path)
}

pub struct Rules {
    /// Deleting these, anything inside them, or any ancestor is forbidden.
    forbidden_trees: Vec<String>,
    /// Deleting these or an ancestor is forbidden; their *content* is fine (with caution).
    forbidden_exact: Vec<String>,
    /// Content of these requires caution.
    caution_trees: Vec<String>,
    os: Os,
}

impl Rules {
    pub fn for_os(os: Os, home: Option<&str>) -> Rules {
        let h = home.map(|h| norm(h, os));
        let mut r = Rules { forbidden_trees: vec![], forbidden_exact: vec![], caution_trees: vec![], os };
        let t = |v: &mut Vec<String>, items: &[&str]| v.extend(items.iter().map(|s| norm(s, os)));
        // a folder in the home folder, normalised like the paths it is compared with
        let under = |sub: &str| norm(&format!("{}/{sub}", h.as_deref().unwrap_or_default()), os);
        match os {
            Os::Mac | Os::Linux => {
                t(
                    &mut r.forbidden_trees,
                    &[
                        "/System", "/bin", "/sbin", "/etc", "/boot", "/dev", "/proc", "/sys", "/lib", "/lib32", "/lib64",
                        "/libx32", "/private/etc", "/private/var/db", "/private/var/vm", "/private/var/root",
                        "/usr/bin", "/usr/sbin", "/usr/lib", "/usr/libexec", "/usr/share", "/usr/include",
                        "/Library/Apple", "/var/lib", "/var/db", "/var/vm", "/run", "/srv", "/root", "/efi",
                        "/Library/Keychains", "/Library/Preferences/SystemConfiguration",
                    ],
                );
                t(
                    &mut r.forbidden_exact,
                    &[
                        "/", "/usr", "/usr/local", "/var", "/private", "/private/var", "/private/tmp", "/tmp",
                        "/Applications", "/Library", "/Users", "/home", "/opt", "/Volumes", "/mnt", "/media",
                        "/cores", "/snap", "/var/log", "/var/cache", "/nix",
                    ],
                );
                t(
                    &mut r.caution_trees,
                    &["/Applications", "/Library", "/usr/local", "/opt", "/var", "/private", "/snap", "/nix"],
                );
                if let Some(h) = &h {
                    r.forbidden_exact.push(h.clone());
                    for sub in ["Library", "Documents", "Desktop", "Pictures", "Music", "Movies", "Downloads", ".config", ".local", "Applications"] {
                        r.forbidden_exact.push(under(sub));
                    }
                    for sub in [".ssh", ".gnupg", "Library/Keychains", ".password-store", "Library/Mobile Documents"] {
                        r.forbidden_trees.push(under(sub));
                    }
                    for sub in ["Library", ".config", ".local/share"] {
                        r.caution_trees.push(under(sub));
                    }
                }
            }
            Os::Windows => {
                t(
                    &mut r.forbidden_trees,
                    &[
                        "C:/Windows", "C:/Program Files/WindowsApps", "C:/System Volume Information", "C:/Recovery",
                        "C:/Boot", "C:/pagefile.sys", "C:/hiberfil.sys", "C:/swapfile.sys", "C:/bootmgr",
                        "C:/$Recycle.Bin", "C:/ProgramData/Microsoft",
                    ],
                );
                t(
                    &mut r.forbidden_exact,
                    &["C:/", "C:/Program Files", "C:/Program Files (x86)", "C:/ProgramData", "C:/Users", "C:/Users/Public"],
                );
                t(&mut r.caution_trees, &["C:/Program Files", "C:/Program Files (x86)", "C:/ProgramData"]);
                if let Some(h) = &h {
                    r.forbidden_exact.push(h.clone());
                    for sub in ["AppData", "AppData/Local", "AppData/Roaming", "AppData/LocalLow", "Documents", "Desktop", "Downloads", "Pictures"] {
                        r.forbidden_exact.push(under(sub));
                    }
                    r.forbidden_trees.push(under("NTUSER.DAT"));
                    r.caution_trees.push(under("AppData"));
                }
            }
        }
        r
    }

    pub fn current() -> Rules {
        let home = crate::settings::home_dir().map(|h| h.to_string_lossy().into_owned());
        let mut r = Rules::for_os(Os::current(), home.as_deref());
        if r.os == Os::Windows {
            r.add_windows_folders(|k| std::env::var(k).ok());
        }
        // Never delete ourselves.
        if let Ok(exe) = std::env::current_exe() {
            r.forbidden_trees.push(norm(&exe.to_string_lossy(), r.os));
        }
        r
    }

    /// Protects Windows' own folders where they really are (the system may not
    /// be on C:), as given by the environment variables read by `var`.
    fn add_windows_folders(&mut self, var: impl Fn(&str) -> Option<String>) {
        let os = self.os;
        let get = |k: &str| var(k).filter(|v| v.len() > 3).map(|v| norm(&v, os));
        if let Some(w) = get("SystemRoot") {
            self.forbidden_trees.push(w);
        }
        for k in ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432", "ProgramData"] {
            if let Some(f) = get(k) {
                self.forbidden_exact.push(f.clone());
                self.caution_trees.push(f);
            }
        }
        if let Some(d) = var("SystemDrive").map(|v| norm(&v, os)).filter(|d| d.len() == 3 && d != "c:/") {
            for f in ["Users", "Users/Public", "Recovery", "Boot", "System Volume Information", "$Recycle.Bin", "pagefile.sys", "hiberfil.sys", "swapfile.sys", "bootmgr"] {
                let p = norm(&format!("{d}{f}"), os);
                if f.starts_with("Users") {
                    self.forbidden_exact.push(p);
                } else {
                    self.forbidden_trees.push(p);
                }
            }
        }
    }

    pub fn check(&self, path: &str) -> Verdict {
        let p = norm(path, self.os);
        if p.is_empty() {
            return Verdict::Forbidden("empty path".into());
        }
        // Volume roots: "/", "C:/", "/Volumes/X", "/mnt/x", "/media/u/x".
        let depth = p.trim_matches('/').split('/').filter(|s| !s.is_empty()).count();
        if depth == 0 || (self.os == Os::Windows && p.len() <= 3) {
            return Verdict::Forbidden("this is the root of a disk".into());
        }
        if self.os != Os::Windows {
            if (p.starts_with("/Volumes/") && depth == 2) || (p.starts_with("/mnt/") && depth == 2) || (p.starts_with("/media/") && depth <= 3) {
                return Verdict::Forbidden("this is a mounted volume".into());
            }
        }
        for f in &self.forbidden_trees {
            if is_under(&p, f) || contains(&p, f) {
                return Verdict::Forbidden(format!("protected system location ({f})"));
            }
        }
        for f in &self.forbidden_exact {
            if contains(&p, f) {
                return Verdict::Forbidden(format!("essential folder ({f})"));
            }
        }
        for c in &self.caution_trees {
            if is_under(&p, c) {
                return Verdict::Caution(format!("inside {c}: apps or system components may stop working"));
            }
        }
        let name = p.rsplit('/').next().unwrap_or("");
        if name.starts_with('.') && depth <= 3 {
            return Verdict::Caution("hidden configuration folder".into());
        }
        Verdict::Ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unix_rules() {
        let r = Rules::for_os(Os::Mac, Some("/Users/me"));
        assert!(r.check("/").is_forbidden());
        assert!(r.check("/System/Library/x").is_forbidden());
        assert!(r.check("/Users").is_forbidden());
        assert!(r.check("/Users/me").is_forbidden());
        assert!(r.check("/Users/me/").is_forbidden());
        assert!(r.check("/Users/me/.ssh/id_rsa").is_forbidden());
        assert!(r.check("/private").is_forbidden()); // ancestor of /private/etc
        assert!(r.check("/Volumes/Backup").is_forbidden());
        assert!(r.check("/usr").is_forbidden());
        assert!(matches!(r.check("/Applications/Foo.app"), Verdict::Caution(_)));
        assert!(matches!(r.check("/Users/me/Library/Caches/foo"), Verdict::Caution(_)));
        assert_eq!(r.check("/Users/me/Downloads/big.iso"), Verdict::Ok);
        assert_eq!(r.check("/Users/me/projects/node_modules"), Verdict::Ok);
        assert_eq!(r.check("/Users/me/Downloads/big.iso"), Verdict::Ok);
        assert!(r.check("/Users/me/Downloads").is_forbidden());
    }

    #[test]
    fn windows_rules() {
        let r = Rules::for_os(Os::Windows, Some("C:\\Users\\Me"));
        assert!(r.check("C:\\").is_forbidden());
        assert!(r.check("c:\\windows\\system32").is_forbidden());
        assert!(r.check("C:\\Users\\Me").is_forbidden());
        assert!(r.check("C:\\pagefile.sys").is_forbidden());
        assert!(matches!(r.check("C:\\Program Files\\Foo"), Verdict::Caution(_)));
        assert_eq!(r.check("C:\\Users\\Me\\Videos\\x.mp4"), Verdict::Ok);
        assert_eq!(r.check("D:\\stuff"), Verdict::Ok);
        // folders in the home folder, whatever the case
        for p in ["C:\\Users\\Me\\Documents", "c:\\users\\me\\DESKTOP\\", "C:\\Users\\Me\\AppData\\Local", "C:\\Users\\Me\\NTUSER.DAT"] {
            assert!(r.check(p).is_forbidden(), "{p}");
        }
        assert!(matches!(r.check("C:\\Users\\Me\\AppData\\Local\\Temp\\x"), Verdict::Caution(_)));
        assert_eq!(r.check("C:\\Users\\Me\\Downloads\\setup.exe"), Verdict::Ok);
        // other spellings of the same places
        for p in [
            "\\\\?\\C:\\Windows\\System32",
            "\\\\.\\C:\\Windows",
            "\\\\?\\C:\\",
            "C:\\Temp\\..\\Windows\\System32",
            "C:\\..\\..\\Windows",
            "C:\\\\Windows\\.\\System32",
            "\\\\?\\c:\\users\\me\\documents",
        ] {
            assert!(r.check(p).is_forbidden(), "{p}");
        }
        assert_eq!(r.check("\\\\?\\D:\\stuff\\old"), Verdict::Ok);
        assert_eq!(norm("\\\\?\\UNC\\Server\\Share\\x\\..\\..\\..", Os::Windows), "//server/share");
        assert_eq!(r.check("\\\\server\\share\\folder"), Verdict::Ok);
        // Windows ignores trailing dots and spaces, except in \\?\ paths
        assert!(r.check("C:\\Windows.\\System32").is_forbidden());
        assert!(r.check("C:\\Users\\Me\\Documents. . ").is_forbidden());
        assert_eq!(r.check("\\\\?\\C:\\Users\\Me\\Documents."), Verdict::Ok);
    }

    #[test]
    fn windows_on_another_drive() {
        let mut r = Rules::for_os(Os::Windows, Some("D:\\Users\\Me"));
        let env = |k: &str| match k {
            "SystemRoot" => Some("D:\\WINDOWS".to_string()),
            "ProgramFiles" => Some("D:\\Program Files".to_string()),
            "ProgramData" => Some("D:\\ProgramData".to_string()),
            "SystemDrive" => Some("D:".to_string()),
            _ => None,
        };
        r.add_windows_folders(env);
        assert!(r.check("D:\\Windows\\System32\\drivers").is_forbidden());
        assert!(r.check("D:\\Program Files").is_forbidden());
        assert!(matches!(r.check("D:\\Program Files\\App"), Verdict::Caution(_)));
        assert!(r.check("D:\\Users").is_forbidden());
        assert!(r.check("D:\\pagefile.sys").is_forbidden());
        assert!(r.check("D:\\Users\\Me\\Documents").is_forbidden());
        assert_eq!(r.check("D:\\Users\\Me\\Videos\\x.mp4"), Verdict::Ok);
        assert!(r.check("C:\\Windows").is_forbidden()); // the defaults stay
    }

    #[test]
    fn unix_spellings() {
        let r = Rules::for_os(Os::Linux, Some("/home/me/"));
        assert!(r.check("/home/me/Documents").is_forbidden());
        assert!(r.check("/tmp/../etc/passwd").is_forbidden());
        assert!(r.check("//usr//bin/./ls").is_forbidden());
        assert!(r.check("/home/me/x/../.ssh/id_ed25519").is_forbidden());
        assert!(r.check("/../..").is_forbidden());
        assert_eq!(r.check("/home/me/Videos/../Downloads/big.iso"), Verdict::Ok);
        assert_eq!(norm("a/../../b", Os::Linux), "../b");
    }
}
