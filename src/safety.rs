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

/// Normalises a path for comparisons: forward slashes, no trailing slash,
/// lower-case and without the `\\?\` prefix on Windows.
fn norm(p: &str, os: Os) -> String {
    let mut s = p.replace('\\', "/");
    if os == Os::Windows {
        // `\\?\C:\…` and `\\.\C:\…` are `C:\…`; `\\?\UNC\server\share` is `\\server\share`
        if let Some(rest) = s.strip_prefix("//?/").or_else(|| s.strip_prefix("//./")) {
            s = match rest.get(..4).filter(|u| u.eq_ignore_ascii_case("unc/")) {
                Some(_) => format!("//{}", &rest[4..]),
                None => rest.to_string(),
            };
        }
    }
    while s.len() > 1 && s.ends_with('/') && !(os == Os::Windows && s.len() == 3) {
        s.pop();
    }
    if os == Os::Windows {
        s = s.to_lowercase();
        if s.len() == 2 && s.ends_with(':') {
            s.push('/');
        }
    }
    s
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
    /// The rules of this computer ([`Rules::current`]): paths can be looked
    /// up on its disks, to resolve short (8.3) names on Windows.
    #[cfg_attr(not(windows), allow(dead_code))]
    local: bool,
}

/// At the root of every Windows drive: the recycle bin, restore points and
/// the page files.
const WINDOWS_ANY_DRIVE: [&str; 5] = ["$recycle.bin", "system volume information", "pagefile.sys", "hiberfil.sys", "swapfile.sys"];

/// `path` with short (8.3) names such as `PROGRA~1` replaced by the real
/// ones, as far as the path exists; unchanged otherwise.
#[cfg(windows)]
fn long_path(path: &str) -> String {
    if !path.contains('~') {
        return path.to_string();
    }
    let mut head = path.replace('/', "\\");
    let mut tail: Vec<String> = Vec::new();
    loop {
        if let Some(mut long) = long_name(&head) {
            for part in tail.iter().rev() {
                if !long.ends_with('\\') {
                    long.push('\\');
                }
                long.push_str(part);
            }
            return long;
        }
        // the last part doesn't exist: resolve what comes before it
        match head.rfind('\\') {
            Some(i) if i > 2 => {
                tail.push(head[i + 1..].to_string());
                head.truncate(i);
            }
            _ => return path.to_string(),
        }
    }
}

/// The long form of an existing path. Only reads names.
#[cfg(windows)]
fn long_name(path: &str) -> Option<String> {
    use windows_sys::Win32::Storage::FileSystem::GetLongPathNameW;
    let wide: Vec<u16> = path.encode_utf16().chain([0]).collect();
    let mut buf = vec![0u16; 1024];
    loop {
        // SAFETY: a null-terminated input and an output buffer of the size given.
        let n = unsafe { GetLongPathNameW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
        if n == 0 {
            return None;
        }
        if n < buf.len() {
            return Some(String::from_utf16_lossy(&buf[..n]));
        }
        buf.resize(n + 1, 0);
    }
}

impl Rules {
    /// Protects one Windows installation: its drive, the Windows folder,
    /// the program folders and the shared data folder. Anything that isn't
    /// a full path on a drive is left out.
    fn protect_windows(&mut self, drive: &str, windows: &str, program_files: &[&str], program_data: &str) {
        let folder = |s: &str| Some(norm(s, Os::Windows)).filter(|n| n.len() > 3 && n.as_bytes()[1] == b':' && n.as_bytes()[2] == b'/');
        // "c:/"
        if let Some(d) = Some(norm(drive, Os::Windows)).filter(|n| n.len() == 3 && n.as_bytes()[1] == b':') {
            for sub in ["recovery", "boot", "bootmgr"] {
                self.forbidden_trees.push(format!("{d}{sub}"));
            }
            self.forbidden_exact.push(d.clone());
            for sub in ["users", "users/public"] {
                self.forbidden_exact.push(format!("{d}{sub}"));
            }
        }
        if let Some(w) = folder(windows) {
            self.forbidden_trees.push(w);
        }
        for pf in program_files.iter().filter_map(|p| folder(p)) {
            self.forbidden_trees.push(format!("{pf}/windowsapps"));
            self.forbidden_exact.push(pf.clone());
            self.caution_trees.push(pf);
        }
        if let Some(pd) = folder(program_data) {
            self.forbidden_trees.push(format!("{pd}/microsoft"));
            self.forbidden_exact.push(pd.clone());
            self.caution_trees.push(pd);
        }
    }

    pub fn for_os(os: Os, home: Option<&str>) -> Rules {
        let h = home.map(|h| norm(h, os));
        let mut r = Rules { forbidden_trees: vec![], forbidden_exact: vec![], caution_trees: vec![], os, local: false };
        let t = |v: &mut Vec<String>, items: &[&str]| v.extend(items.iter().map(|s| norm(s, os)));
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
                        r.forbidden_exact.push(format!("{h}/{sub}"));
                    }
                    for sub in [".ssh", ".gnupg", "Library/Keychains", ".password-store", "Library/Mobile Documents"] {
                        r.forbidden_trees.push(format!("{h}/{sub}"));
                    }
                    for sub in ["Library", ".config", ".local/share"] {
                        r.caution_trees.push(format!("{h}/{sub}"));
                    }
                }
            }
            Os::Windows => {
                // the usual places; `current` adds where this Windows really is
                r.protect_windows("C:", "C:/Windows", &["C:/Program Files", "C:/Program Files (x86)"], "C:/ProgramData");
                if let Some(h) = &h {
                    r.forbidden_exact.push(h.clone());
                    for sub in ["AppData", "AppData/Local", "AppData/Roaming", "AppData/LocalLow", "Documents", "Desktop", "Downloads", "Pictures"] {
                        r.forbidden_exact.push(format!("{h}/{sub}"));
                    }
                    r.forbidden_trees.push(format!("{h}/ntuser.dat"));
                    r.caution_trees.push(format!("{h}/AppData"));
                }
            }
        }
        r
    }

    pub fn current() -> Rules {
        let home = crate::settings::home_dir().map(|h| h.to_string_lossy().into_owned());
        #[cfg(windows)]
        let home = home.map(|h| long_path(&h));
        let mut r = Rules::for_os(Os::current(), home.as_deref());
        r.local = true;
        // Windows isn't always on C: its own environment says where it is.
        #[cfg(windows)]
        {
            let var = |k: &str| std::env::var_os(k).map(|v| v.to_string_lossy().into_owned()).filter(|v| !v.is_empty());
            let windows = var("SystemRoot").map(|w| long_path(&w)).unwrap_or_default();
            let drive = var("SystemDrive").unwrap_or_else(|| windows.chars().take(2).collect());
            let program_files: Vec<String> = ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"].iter().filter_map(|k| var(k)).map(|p| long_path(&p)).collect();
            let program_data = var("ProgramData").map(|p| long_path(&p)).unwrap_or_default();
            r.protect_windows(&drive, &windows, &program_files.iter().map(String::as_str).collect::<Vec<_>>(), &program_data);
        }
        // Never delete ourselves.
        if let Ok(exe) = std::env::current_exe() {
            r.forbidden_trees.push(norm(&exe.to_string_lossy(), r.os));
        }
        r
    }

    pub fn check(&self, path: &str) -> Verdict {
        // `C:\PROGRA~1` is `C:\Program Files`: compare the real names
        #[cfg(windows)]
        let long = if self.local && self.os == Os::Windows { long_path(path) } else { path.to_string() };
        #[cfg(windows)]
        let path = long.as_str();
        let p = norm(path, self.os);
        if p.is_empty() {
            return Verdict::Forbidden("empty path".into());
        }
        // Volume roots: "/", "C:/", "/Volumes/X", "/mnt/x", "/media/u/x".
        let depth = p.trim_matches('/').split('/').filter(|s| !s.is_empty()).count();
        if depth == 0 || (self.os == Os::Windows && p.len() <= 3) {
            return Verdict::Forbidden("this is the root of a disk".into());
        }
        if self.os == Os::Windows {
            let b = p.as_bytes();
            if b.len() > 3 && b[1] == b':' && b[2] == b'/' {
                let first = p[3..].split('/').next().unwrap_or("");
                if WINDOWS_ANY_DRIVE.contains(&first) {
                    return Verdict::Forbidden(format!("protected system location ({}{first})", &p[..3]));
                }
            }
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
    }

    /// `\\?\C:\…` is the same place as `C:\…` (Windows adds it to long
    /// paths, and `canonicalize` always does).
    #[test]
    fn windows_long_path_prefix_is_still_protected() {
        let r = Rules::for_os(Os::Windows, Some("C:\\Users\\Me"));
        assert!(r.check(r"\\?\C:\").is_forbidden());
        assert!(r.check(r"\\?\C:\Windows\System32").is_forbidden());
        assert!(r.check(r"\\?\C:\Users\Me").is_forbidden());
        assert!(matches!(r.check(r"\\?\C:\Program Files\Foo"), Verdict::Caution(_)));
        assert_eq!(r.check(r"\\?\D:\stuff"), Verdict::Ok);
    }

    /// The recycle bin, restore points and the page file can be on any
    /// drive, not only C:.
    #[test]
    fn windows_system_entries_on_any_drive() {
        let r = Rules::for_os(Os::Windows, Some("C:\\Users\\Me"));
        for p in [r"E:\$Recycle.Bin", r"E:\$Recycle.Bin\S-1-5-21\x", r"E:\System Volume Information", r"E:\pagefile.sys", r"E:\swapfile.sys", r"E:\hiberfil.sys"] {
            assert!(r.check(p).is_forbidden(), "{p}");
        }
        // only at the root of a drive
        assert_eq!(r.check(r"E:\stuff\pagefile.sys"), Verdict::Ok);
    }

    /// Windows installed on another drive. The rules must come from where
    /// this Windows really is (its environment), not a fixed C:. Runs in
    /// its own process because it changes environment variables; only asks
    /// the rules, never deletes anything. Q: is a made-up drive, so not
    /// even a real disk is looked at.
    #[cfg(windows)]
    #[test]
    fn windows_on_another_drive_is_protected() {
        const NAME: &str = "safety::tests::windows_on_another_drive_is_protected";
        if !crate::testutil::is_isolated(NAME) {
            let env: [(&str, &std::ffi::OsStr); 8] = [
                ("SystemRoot", r"Q:\Windows".as_ref()),
                ("windir", r"Q:\Windows".as_ref()),
                ("SystemDrive", "Q:".as_ref()),
                ("ProgramFiles", r"Q:\Program Files".as_ref()),
                ("ProgramW6432", r"Q:\Program Files".as_ref()),
                ("ProgramFiles(x86)", r"Q:\Program Files (x86)".as_ref()),
                ("ProgramData", r"Q:\ProgramData".as_ref()),
                ("ALLUSERSPROFILE", r"Q:\ProgramData".as_ref()),
            ];
            crate::testutil::run_isolated(NAME, &env);
            return;
        }
        let r = Rules::current();
        assert!(r.check(r"Q:\Windows").is_forbidden());
        assert!(r.check(r"Q:\Windows\System32\drivers").is_forbidden());
        assert!(r.check(r"Q:\Program Files").is_forbidden());
        assert!(r.check(r"Q:\Program Files (x86)").is_forbidden());
        assert!(matches!(r.check(r"Q:\Program Files\Foo"), Verdict::Caution(_)));
        assert!(r.check(r"Q:\ProgramData").is_forbidden());
        assert!(r.check(r"Q:\ProgramData\Microsoft\x").is_forbidden());
        assert!(r.check(r"Q:\Recovery").is_forbidden());
        assert!(r.check(r"Q:\Boot").is_forbidden());
        // the usual places stay protected too
        assert!(r.check(r"C:\Windows\System32").is_forbidden());
        assert_eq!(r.check(r"Q:\Games\old"), Verdict::Ok);
    }

    /// Short (8.3) names such as `C:\PROGRA~1` are other spellings of the
    /// same folders. Only reads names; skips when the drive has short
    /// names turned off.
    #[cfg(windows)]
    #[test]
    fn windows_short_names_are_still_protected() {
        let long = std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".into());
        let Some(short) = short_name(&long) else {
            eprintln!("SKIPPED: {long} has no short name on this machine, so the case can't happen here");
            return;
        };
        let r = Rules::current();
        assert!(r.check(&short).is_forbidden(), "{short} is {long}");
        assert!(r.check(&format!(r"{short}\WindowsApps")).is_forbidden(), "{short} is {long}");
        // a part that doesn't exist (yet) after a short name
        assert!(matches!(r.check(&format!(r"{short}\sqd-no-such-folder")), Verdict::Caution(_)), "{short} is {long}");
    }

    /// The short (8.3) name of `path`, if it has one.
    #[cfg(windows)]
    fn short_name(path: &str) -> Option<String> {
        use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;
        let wide: Vec<u16> = path.encode_utf16().chain([0]).collect();
        let mut buf = vec![0u16; 1024];
        // SAFETY: a null-terminated input and an output buffer of the size given.
        let n = unsafe { GetShortPathNameW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
        if n == 0 || n >= buf.len() {
            return None;
        }
        let short = String::from_utf16_lossy(&buf[..n]);
        (!short.eq_ignore_ascii_case(path)).then_some(short)
    }
}
