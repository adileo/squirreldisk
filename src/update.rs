//! Self-update from GitHub releases.
//!
//! Release assets are expected to be named `squirreldisk-<target-triple>` (plus
//! `.exe` on Windows), as produced by `.github/workflows/release.yml`.
//!
//! On macOS the app inside `SquirrelDisk.app` installs [`MAC_APP_ASSET`]
//! instead: the whole signed and notarized bundle, because replacing only the
//! executable would break the bundle's signature. If that fails for any
//! reason it falls back to the executable, as every version before 2.7.0 does
//! (so those raw binaries must stay in every release).

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

pub use crate::GITHUB_REPO;

/// The zipped, signed and notarized `SquirrelDisk.app` of a release.
pub const MAC_APP_ASSET: &str = "SquirrelDisk-macOS-app.zip";
/// The Apple Developer ID team that signs SquirrelDisk: a downloaded app signed
/// by anyone else is never installed.
#[cfg(target_os = "macos")]
pub const MAC_TEAM_ID: &str = "36V573BD55";
/// The bundle identifier, also the signing identifier of the raw macOS binaries.
#[cfg(target_os = "macos")]
pub const MAC_BUNDLE_ID: &str = "com.squirreldisk.app";

pub fn current_target() -> &'static str {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "aarch64-apple-darwin"
    } else if cfg!(target_os = "macos") {
        "x86_64-apple-darwin"
    } else if cfg!(all(windows, target_arch = "aarch64")) {
        "aarch64-pc-windows-msvc"
    } else if cfg!(windows) {
        "x86_64-pc-windows-msvc"
    } else if cfg!(target_arch = "aarch64") {
        "aarch64-unknown-linux-gnu"
    } else {
        "x86_64-unknown-linux-gnu"
    }
}

#[derive(Clone, Debug)]
pub struct Release {
    pub version: String,
    /// The release's description on GitHub, as Markdown.
    pub notes: String,
    /// The executable for this platform (the AppImage when running from one).
    pub asset_url: Option<String>,
    /// macOS, running from `SquirrelDisk.app`: the zipped signed bundle.
    pub app_url: Option<String>,
}

impl Release {
    /// Whether this release has something this copy of the app can install.
    pub fn installable(&self) -> bool {
        self.asset_url.is_some() || self.app_url.is_some()
    }
}

#[derive(Clone, Debug)]
pub enum State {
    Idle,
    Checking,
    UpToDate,
    Available(Release),
    Downloading,
    Ready(String),
    Failed(String),
}

pub struct Updater {
    pub state: Arc<Mutex<State>>,
    pub downloaded: Arc<AtomicU64>,
    pub total: Arc<AtomicU64>,
    /// The newer release last found, kept while it downloads and installs.
    pub latest: Arc<Mutex<Option<Release>>>,
}

/// A line of release notes, ready to show.
#[derive(Debug, PartialEq)]
pub enum Note {
    Heading(String),
    /// A list item: its opening words in bold, if any, and the rest.
    Bullet(String, String),
    Text(String),
}

/// Release notes as plain lines: what is new, without the Markdown marks and
/// without the sections on how to download and first open the app.
pub fn notes(markdown: &str) -> Vec<Note> {
    // `[text](url)` becomes text; emphasis and code marks go
    fn plain(s: &str) -> String {
        let mut out = String::new();
        let mut rest = s;
        while let Some(open) = rest.find('[') {
            let link = rest[open..].find("](").and_then(|mid| rest[open + mid..].find(')').map(|end| (open + mid, open + mid + end)));
            match link {
                Some((mid, end)) => {
                    out.push_str(&rest[..open]);
                    out.push_str(&rest[open + 1..mid]);
                    rest = &rest[end + 1..];
                }
                None => break,
            }
        }
        out.push_str(rest);
        // (the bundled fonts have no arrow)
        out.replace("**", "").replace("__", "").replace('`', "").replace('→', ">").trim().to_string()
    }
    let mut lines = Vec::new();
    for line in markdown.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("```") || line.starts_with("![") || line.starts_with("<!--") {
            continue;
        }
        if let Some(h) = line.strip_prefix('#') {
            let h = plain(h.trim_start_matches('#'));
            if matches!(h.to_lowercase().as_str(), "downloads" | "download" | "first launch" | "install" | "installation") {
                break;
            }
            lines.push(Note::Heading(h));
        } else if let Some(item) = ["- ", "* ", "+ "].iter().find_map(|m| line.strip_prefix(m)) {
            let lead = item.strip_prefix("**").and_then(|r| r.split_once("**"));
            lines.push(match lead {
                Some((lead, rest)) => Note::Bullet(plain(lead), plain(rest)),
                None => Note::Bullet(String::new(), plain(item)),
            });
        } else if !line.to_lowercase().contains("full changelog") {
            lines.push(Note::Text(plain(line)));
        }
    }
    lines
}

#[derive(serde::Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(serde::Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
}

/// When running from an AppImage, the path of the .AppImage file (set by the
/// AppImage runtime). The executable itself lives on a read-only mount, so
/// updates replace this file instead.
pub fn appimage_path() -> Option<std::path::PathBuf> {
    std::env::var_os("APPIMAGE").map(std::path::PathBuf::from).filter(|p| p.is_file())
}

fn appimage_asset() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "SquirrelDisk-aarch64.AppImage"
    } else {
        "SquirrelDisk-x86_64.AppImage"
    }
}

/// Compares dotted versions numerically ("2.10.0" > "2.9.3").
pub fn is_newer(candidate: &str, current: &str) -> bool {
    let parse = |s: &str| -> Vec<u64> {
        s.trim_start_matches('v').split(['.', '-']).map(|p| p.parse().unwrap_or(0)).collect()
    };
    let (a, b) = (parse(candidate), parse(current));
    for i in 0..a.len().max(b.len()) {
        let (x, y) = (a.get(i).copied().unwrap_or(0), b.get(i).copied().unwrap_or(0));
        if x != y {
            return x > y;
        }
    }
    false
}

impl Updater {
    pub fn new() -> Self {
        Updater {
            state: Arc::new(Mutex::new(State::Idle)),
            downloaded: Arc::new(AtomicU64::new(0)),
            total: Arc::new(AtomicU64::new(0)),
            latest: Arc::new(Mutex::new(None)),
        }
    }

    pub fn state(&self) -> State {
        self.state.lock().unwrap().clone()
    }

    pub fn check(&self, ctx: eframe::egui::Context) {
        let (st, latest) = (self.state.clone(), self.latest.clone());
        *st.lock().unwrap() = State::Checking;
        std::thread::spawn(move || {
            let r = (|| -> Result<State, String> {
                let url = format!("https://api.github.com/repos/{GITHUB_REPO}/releases/latest");
                let mut resp = ureq::get(&url)
                    .header("User-Agent", concat!("SquirrelDisk/", env!("CARGO_PKG_VERSION")))
                    .header("Accept", "application/vnd.github+json")
                    .call()
                    .map_err(|e| e.to_string())?;
                let rel: GhRelease = resp.body_mut().read_json().map_err(|e| e.to_string())?;
                if rel.draft || rel.prerelease || !is_newer(&rel.tag_name, env!("CARGO_PKG_VERSION")) {
                    return Ok(State::UpToDate);
                }
                let want = format!("squirreldisk-{}", current_target());
                let asset = rel
                    .assets
                    .iter()
                    .find(|a| {
                        if appimage_path().is_some() {
                            a.name == appimage_asset()
                        } else {
                            a.name == want || a.name == format!("{want}.exe")
                        }
                    })
                    .map(|a| a.browser_download_url.clone());
                let app = running_bundle()
                    .and_then(|_| rel.assets.iter().find(|a| a.name == MAC_APP_ASSET))
                    .map(|a| a.browser_download_url.clone());
                Ok(State::Available(Release {
                    version: rel.tag_name.trim_start_matches('v').to_string(),
                    notes: rel.body,
                    asset_url: asset,
                    app_url: app,
                }))
            })();
            if let Ok(State::Available(release)) = &r {
                *latest.lock().unwrap() = Some(release.clone());
            }
            *st.lock().unwrap() = r.unwrap_or_else(State::Failed);
            ctx.request_repaint();
        });
    }

    pub fn install(&self, rel: Release, ctx: eframe::egui::Context) {
        if !rel.installable() {
            *self.state.lock().unwrap() = State::Failed("no build for this platform in the release".into());
            return;
        }
        let (st, dl, total) = (self.state.clone(), self.downloaded.clone(), self.total.clone());
        *st.lock().unwrap() = State::Downloading;
        std::thread::spawn(move || {
            let mut r = Err("no build for this platform in the release".to_string());
            if let (Some(url), Some(bundle)) = (&rel.app_url, running_bundle()) {
                r = install_bundle(url, &bundle, &rel.version, &dl, &total, &ctx);
                if let Err(e) = &r {
                    crate::launchlog::line(&format!("update: installing the app failed ({e}), trying the executable"));
                }
            }
            if r.is_err() {
                if let Some(url) = &rel.asset_url {
                    dl.store(0, Ordering::Relaxed);
                    total.store(0, Ordering::Relaxed);
                    r = install_executable(url, &dl, &total, &ctx);
                }
            }
            *st.lock().unwrap() = match r {
                Ok(()) => State::Ready(rel.version.clone()),
                Err(e) => State::Failed(e),
            };
            ctx.request_repaint();
        });
    }
}

/// Downloads `url` to `dest`, counting progress in `dl` and `total`.
fn download(url: &str, dest: &Path, dl: &AtomicU64, total: &AtomicU64, ctx: &eframe::egui::Context) -> Result<(), String> {
    let resp = ureq::get(url)
        .header("User-Agent", concat!("SquirrelDisk/", env!("CARGO_PKG_VERSION")))
        .call()
        .map_err(|e| e.to_string())?;
    total.store(resp.body().content_length().unwrap_or(0), Ordering::Relaxed);
    let mut reader = resp.into_body().into_reader();
    let mut f = std::fs::File::create(dest).map_err(|e| e.to_string())?;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        std::io::Write::write_all(&mut f, &buf[..n]).map_err(|e| e.to_string())?;
        dl.fetch_add(n as u64, Ordering::Relaxed);
        ctx.request_repaint();
    }
    drop(f);
    if std::fs::metadata(dest).map(|m| m.len()).unwrap_or(0) < 1_000_000 {
        return Err("downloaded file looks broken".into());
    }
    Ok(())
}

/// Replaces the running executable (or the AppImage) with the one at `url`.
fn install_executable(url: &str, dl: &AtomicU64, total: &AtomicU64, ctx: &eframe::egui::Context) -> Result<(), String> {
    let appimage = appimage_path();
    // Download next to the AppImage so the final rename is atomic.
    let tmp = match &appimage {
        Some(p) => p.with_file_name(format!(".squirreldisk-update-{}.AppImage", std::process::id())),
        None => std::env::temp_dir().join(format!("squirreldisk-update-{}", std::process::id())),
    };
    if let Err(e) = download(url, &tmp, dl, total, ctx) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755));
    }
    match &appimage {
        Some(target) => {
            if let Err(e) = std::fs::rename(&tmp, target) {
                let _ = std::fs::remove_file(&tmp);
                return Err(format!("can't replace {}: {e}", target.display()));
            }
        }
        None => {
            let r = self_replace::self_replace(&tmp).map_err(|e| e.to_string());
            let _ = std::fs::remove_file(&tmp);
            r?;
        }
    }
    Ok(())
}

/// The `SquirrelDisk.app` this executable runs from, if any (macOS).
pub fn running_bundle() -> Option<PathBuf> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    let contents = exe.parent().filter(|p| p.ends_with("MacOS"))?.parent().filter(|p| p.ends_with("Contents"))?;
    contents.parent().filter(|p| p.extension().is_some_and(|e| e == "app")).map(Path::to_path_buf)
}

/// Downloads the zipped app at `url`, checks it is SquirrelDisk `version`
/// signed by [`MAC_TEAM_ID`], and swaps it into `bundle`. On any error the
/// installed app is left as it was.
#[cfg(target_os = "macos")]
fn install_bundle(url: &str, bundle: &Path, version: &str, dl: &AtomicU64, total: &AtomicU64, ctx: &eframe::egui::Context) -> Result<(), String> {
    let work = std::env::temp_dir().join(format!("squirreldisk-update-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let r = (|| {
        let zip = work.join("app.zip");
        download(url, &zip, dl, total, ctx)?;
        let unpacked = work.join("unpacked");
        run("/usr/bin/ditto", &["-x".as_ref(), "-k".as_ref(), zip.as_os_str(), unpacked.as_os_str()])?;
        let new_app = unpacked.join("SquirrelDisk.app");
        check_app(&new_app, version)?;
        swap_contents(bundle, &new_app.join("Contents"))
    })();
    let _ = std::fs::remove_dir_all(&work);
    r
}

#[cfg(not(target_os = "macos"))]
fn install_bundle(_: &str, _: &Path, _: &str, _: &AtomicU64, _: &AtomicU64, _: &eframe::egui::Context) -> Result<(), String> {
    Err("not on macOS".into())
}

/// Runs a system tool, returning its standard error output.
#[cfg(target_os = "macos")]
fn run(tool: &str, args: &[&std::ffi::OsStr]) -> Result<String, String> {
    let out = std::process::Command::new(tool).args(args).output().map_err(|e| format!("{tool}: {e}"))?;
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    if out.status.success() {
        Ok(err)
    } else {
        Err(format!("{tool}: {}", err.trim()))
    }
}

/// Checks that `app` is a complete SquirrelDisk `version`, validly signed by
/// [`MAC_TEAM_ID`].
#[cfg(target_os = "macos")]
fn check_app(app: &Path, version: &str) -> Result<(), String> {
    if !app.join("Contents/MacOS/SquirrelDisk").is_file() {
        return Err("the downloaded app is incomplete".into());
    }
    run("/usr/bin/codesign", &["--verify".as_ref(), "--deep".as_ref(), "--strict".as_ref(), app.as_os_str()])?;
    let info = run("/usr/bin/codesign", &["-dv".as_ref(), app.as_os_str()])?;
    if !info.lines().any(|l| l == format!("TeamIdentifier={MAC_TEAM_ID}")) || !info.lines().any(|l| l == format!("Identifier={MAC_BUNDLE_ID}")) {
        return Err("the downloaded app isn't signed by SquirrelDisk".into());
    }
    let plist = app.join("Contents/Info.plist");
    let out = std::process::Command::new("/usr/bin/plutil")
        .args(["-extract", "CFBundleShortVersionString", "raw"])
        .arg(&plist)
        .output()
        .map_err(|e| e.to_string())?;
    let found = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if found != version {
        return Err(format!("the downloaded app is version {found}, not {version}"));
    }
    Ok(())
}

/// Puts `new_contents` in place of `bundle/Contents`, in one atomic step when
/// the file system allows it. Only the bundle's own folder needs to be
/// writable, as for replacing the executable.
#[cfg(target_os = "macos")]
fn swap_contents(bundle: &Path, new_contents: &Path) -> Result<(), String> {
    use std::os::unix::ffi::OsStrExt;
    let contents = bundle.join("Contents");
    // leftovers of an update that was interrupted
    if let Ok(entries) = std::fs::read_dir(bundle) {
        for e in entries.flatten() {
            if e.file_name().as_bytes().starts_with(b".Contents-") {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    }
    let staged = bundle.join(format!(".Contents-new-{}", std::process::id()));
    if std::fs::rename(new_contents, &staged).is_err() {
        // another volume: copy it next to the old one first
        if let Err(e) = run("/usr/bin/ditto", &[new_contents.as_os_str(), staged.as_os_str()]) {
            let _ = std::fs::remove_dir_all(&staged);
            return Err(e);
        }
    }
    let c = |p: &Path| std::ffi::CString::new(p.as_os_str().as_bytes()).map_err(|e| e.to_string());
    let (from, to) = (c(&staged)?, c(&contents)?);
    // SAFETY: both are valid NUL-terminated paths.
    if unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_SWAP) } == 0 {
        // `staged` now holds the old contents
        let _ = std::fs::remove_dir_all(&staged);
        return Ok(());
    }
    // no atomic swap on this file system: two renames, undone on failure
    let old = bundle.join(format!(".Contents-old-{}", std::process::id()));
    if let Err(e) = std::fs::rename(&contents, &old) {
        let _ = std::fs::remove_dir_all(&staged);
        return Err(format!("can't replace {}: {e}", contents.display()));
    }
    if let Err(e) = std::fs::rename(&staged, &contents) {
        let _ = std::fs::rename(&old, &contents);
        let _ = std::fs::remove_dir_all(&staged);
        return Err(format!("can't replace {}: {e}", contents.display()));
    }
    let _ = std::fs::remove_dir_all(&old);
    Ok(())
}

/// Relaunches the (updated) executable and exits.
pub fn restart() {
    if let Some(appimage) = appimage_path() {
        let _ = std::process::Command::new(appimage).spawn();
        std::process::exit(0);
    }
    if let Ok(exe) = std::env::current_exe() {
        // Inside a macOS bundle, relaunch the .app so it keeps its Dock identity.
        let bundle = exe.ancestors().find(|p| p.extension().is_some_and(|e| e == "app")).map(|p| p.to_path_buf());
        match bundle {
            Some(app) if cfg!(target_os = "macos") => {
                let _ = std::process::Command::new("open").arg("-n").arg(app).spawn();
            }
            _ => {
                let _ = std::process::Command::new(exe).spawn();
            }
        }
    }
    std::process::exit(0);
}

#[cfg(test)]
mod tests {
    #[test]
    fn release_notes_become_plain_lines() {
        use super::{notes, Note};
        let md = "## App 2.6\n\n- **Faster scans.** Now with `--fresh`, see [the docs](https://x.y/z) → here.\n* plain item\n\nA [link](https://a.b) and **bold**.\n**Full Changelog**: https://github.com/a/b/compare/1...2\n\n### Downloads\n- **macOS:** the dmg\n";
        assert_eq!(
            notes(md),
            [
                Note::Heading("App 2.6".into()),
                Note::Bullet("Faster scans.".into(), "Now with --fresh, see the docs > here.".into()),
                Note::Bullet(String::new(), "plain item".into()),
                Note::Text("A link and bold.".into()),
            ]
        );
        assert!(notes("").is_empty());
    }

    #[test]
    fn versions() {
        assert!(super::is_newer("v2.1.0", "2.0.9"));
        assert!(super::is_newer("2.10.0", "2.9.0"));
        assert!(!super::is_newer("2.0.0", "2.0.0"));
        assert!(!super::is_newer("1.9", "2.0.0"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn swapping_contents_keeps_the_bundle_whole() {
        let dir = std::env::temp_dir().join(format!("squirreldisk-swap-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let bundle = dir.join("SquirrelDisk.app");
        std::fs::create_dir_all(bundle.join("Contents/MacOS")).unwrap();
        std::fs::write(bundle.join("Contents/MacOS/SquirrelDisk"), "old").unwrap();
        std::fs::create_dir_all(bundle.join(".Contents-new-1")).unwrap(); // leftover of an interrupted update
        let new = dir.join("unpacked/SquirrelDisk.app/Contents");
        std::fs::create_dir_all(new.join("MacOS")).unwrap();
        std::fs::write(new.join("MacOS/SquirrelDisk"), "new").unwrap();
        super::swap_contents(&bundle, &new).unwrap();
        assert_eq!(std::fs::read_to_string(bundle.join("Contents/MacOS/SquirrelDisk")).unwrap(), "new");
        let names: Vec<_> = std::fs::read_dir(&bundle).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, ["Contents"]);
        assert!(!new.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// End-to-end check against a real signed app, run by hand:
    /// SD_TEST_BUNDLE=<installed .app> SD_TEST_URL=<zip url> SD_TEST_VERSION=<x.y.z> cargo test -- --ignored install_signed_bundle
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore]
    fn install_signed_bundle() {
        let var = |k| std::env::var(k).unwrap();
        let (dl, total) = (super::AtomicU64::new(0), super::AtomicU64::new(0));
        let r = super::install_bundle(&var("SD_TEST_URL"), std::path::Path::new(&var("SD_TEST_BUNDLE")), &var("SD_TEST_VERSION"), &dl, &total, &Default::default());
        r.unwrap();
    }
}
