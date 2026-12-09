//! Deletion jobs with progress, optional backup and safety re-checks.

use crate::safety::{Os, Rules, Verdict};
use crate::scan::remote::{run_ssh, sh_quote};
use crate::tree::Source;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug, PartialEq)]
pub enum Mode {
    Trash,
    Permanent,
    /// Permanent delete after overwriting every file (DoD 5220.22-M, 3 passes).
    SecureErase,
    BackupFolder(PathBuf),
    BackupRclone(String),
}

impl Mode {
    pub fn has_backup(&self) -> bool {
        matches!(self, Mode::BackupFolder(_) | Mode::BackupRclone(_))
    }
}

/// What to do with files that share their data (hard links) with files
/// outside the selection, when securely erasing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SharedChoice {
    /// Remove the selected names; the data stays for the other names.
    HereOnly,
    /// Overwrite the data: every other name loses its content too.
    Everywhere,
    /// Leave these files where they are.
    Keep,
}

/// A selected file whose data also has names outside the selection.
#[derive(Clone, Debug)]
pub struct SharedFile {
    pub path: String,
    pub size: u64,
    /// The other names of the file, as full paths. Empty where the system
    /// can't list them (Linux, macOS).
    pub others: Vec<String>,
    /// Never erased everywhere, only removed here: another name is in a
    /// protected place, or the other names aren't known.
    pub here_only: bool,
}

/// What happened to a [`SharedFile`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Pending,
    /// Removed here; the data was not overwritten.
    Unlinked,
    /// Overwritten, so emptied under every name, and removed here.
    Erased,
    Kept,
    Failed,
}

#[derive(Clone, Debug)]
pub struct Item {
    pub node: u32,
    pub path: String,
    pub size: u64,
}

#[derive(Default)]
pub struct DeleteProgress {
    pub total_bytes: AtomicU64,
    pub done_bytes: AtomicU64,
    pub total_items: AtomicU64,
    pub done_items: AtomicU64,
    pub freed: AtomicU64,
    pub phase: Mutex<String>,
    pub current: Mutex<String>,
    pub errors: Mutex<Vec<String>>,
    /// The removal sound was played (once per job, not per item).
    pub sounded: AtomicBool,
    /// Node ids whose deletion succeeded; drained by the UI.
    pub completed: Mutex<Vec<u32>>,
    pub finished: AtomicBool,
    pub cancel: AtomicBool,
    pub backup_location: Mutex<Option<String>>,
    /// Secure erase: how many files had their data overwritten.
    pub overwritten: AtomicU64,
    /// Secure erase: the selected files that share their data with files
    /// outside the selection, and what happened to each (same order).
    pub shared: Mutex<Arc<Vec<SharedFile>>>,
    pub outcomes: Mutex<Vec<Outcome>>,
    /// The job waits for `answer`: what to do with the `shared` files.
    pub asking: AtomicBool,
    pub answer: Mutex<Option<SharedChoice>>,
    /// Shared files removed here only (not overwritten), erased everywhere, kept.
    pub unlinked: AtomicU64,
    pub erased_everywhere: AtomicU64,
    pub kept: AtomicU64,
}

impl DeleteProgress {
    pub fn fraction(&self) -> f32 {
        let t = self.total_bytes.load(Ordering::Relaxed).max(1);
        (self.done_bytes.load(Ordering::Relaxed) as f64 / t as f64).clamp(0.0, 1.0) as f32
    }
    fn err(&self, s: String) {
        self.errors.lock().unwrap().push(s);
    }
    fn set_phase(&self, s: &str) {
        *self.phase.lock().unwrap() = s.to_string();
    }
    fn set_current(&self, s: &str) {
        *self.current.lock().unwrap() = s.to_string();
    }
}

pub fn start(items: Vec<Item>, mode: Mode, source: Source, root_path: String) -> Arc<DeleteProgress> {
    let p = Arc::new(DeleteProgress::default());
    let total: u64 = items.iter().map(|i| i.size).sum();
    let factor = if mode.has_backup() { 2 } else { 1 };
    p.total_bytes.store(total * factor, Ordering::Relaxed);
    p.total_items.store(items.len() as u64, Ordering::Relaxed);
    let pc = p.clone();
    std::thread::Builder::new()
        .name("delete".into())
        .spawn(move || {
            run(&items, &mode, &source, &root_path, &pc);
            pc.set_current("");
            pc.finished.store(true, Ordering::Relaxed);
        })
        .expect("spawn delete thread");
    p
}

/// Moves a file or folder to the Trash, silently. On macOS the Finder way
/// (the crate's default) plays the trash sound for every single item and
/// may ask for permission to control Finder; the system call does neither.
pub fn to_trash(path: &str) -> Result<(), String> {
    #[allow(unused_mut)]
    let mut ctx = trash::TrashContext::default();
    #[cfg(target_os = "macos")]
    {
        use trash::macos::{DeleteMethod, TrashContextExtMacos};
        ctx.set_delete_method(DeleteMethod::NsFileManager);
    }
    ctx.delete(path).map_err(|e| e.to_string())
}

fn timestamp() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) as i64;
    let days = secs.div_euclid(86400);
    let tod = secs.rem_euclid(86400);
    // civil-from-days (Howard Hinnant)
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02} {:02}{:02}{:02}", tod / 3600, (tod / 60) % 60, tod % 60)
}

/// Path of `path` relative to the scanned root, safe to append under a backup dir.
fn relative_for_backup(path: &str, root: &str) -> PathBuf {
    let rel = path.strip_prefix(root).unwrap_or(path);
    let mut out = PathBuf::new();
    for comp in rel.split(['/', '\\']).filter(|c| !c.is_empty() && *c != ".." && *c != ".") {
        out.push(comp.trim_end_matches(':'));
    }
    if out.as_os_str().is_empty() {
        out.push("root");
    }
    out
}

fn run(items: &[Item], mode: &Mode, source: &Source, root: &str, p: &DeleteProgress) {
    let rules = match source {
        Source::Local => Rules::current(),
        Source::Ssh { host } => {
            let home = run_ssh(host, "echo $HOME").ok().map(|h| h.trim().to_string());
            Rules::for_os(Os::Linux, home.as_deref())
        }
        Source::Rclone { .. } | Source::Demo => Rules::for_os(Os::Linux, None),
    };
    if *source == Source::Demo {
        return simulate(items, mode, p);
    }
    if *source == Source::Local && *mode == Mode::SecureErase {
        return run_secure(items, &rules, p);
    }
    let backup_root = match mode {
        Mode::BackupFolder(dest) => {
            let d = dest.join(format!("SquirrelDisk Backup {}", timestamp()));
            *p.backup_location.lock().unwrap() = Some(d.to_string_lossy().into_owned());
            Some(d)
        }
        _ => None,
    };
    for item in items {
        if p.cancel.load(Ordering::Relaxed) {
            p.err("cancelled by user".into());
            break;
        }
        p.set_current(&item.path);
        // Re-check right before acting: the rules are the last line of defence.
        if !matches!(source, Source::Rclone { .. }) {
            if let Verdict::Forbidden(why) = rules.check(&item.path) {
                p.err(format!("{}: refused, {why}", item.path));
                continue;
            }
        }
        let before = p.done_bytes.load(Ordering::Relaxed);
        let result: Result<(), String> = (|| {
            // 1) backup
            match mode {
                Mode::BackupFolder(_) => {
                    let dest = backup_root.as_ref().unwrap().join(relative_for_backup(&item.path, root));
                    if source.is_local() && Path::new(&dest).starts_with(&item.path) {
                        return Err("backup destination is inside the item being deleted".into());
                    }
                    p.set_phase("Backing up");
                    backup_to_folder(source, &item.path, &dest, p)?;
                }
                Mode::BackupRclone(remote) => {
                    p.set_phase("Uploading backup");
                    let rel = relative_for_backup(&item.path, root);
                    let dest = format!("{}/SquirrelDisk Backup {}/{}", remote.trim_end_matches('/'), timestamp_day(), rel.to_string_lossy().replace('\\', "/"));
                    *p.backup_location.lock().unwrap() = Some(dest.clone());
                    backup_rclone(source, &item.path, &dest)?;
                    p.done_bytes.fetch_add(item.size, Ordering::Relaxed);
                }
                _ => {}
            }
            // 2) delete
            let base = p.done_bytes.load(Ordering::Relaxed);
            match (source, mode) {
                (Source::Local, Mode::Trash) => {
                    p.set_phase("Moving to Trash");
                    to_trash(&item.path)?;
                }
                (Source::Local, Mode::SecureErase) => unreachable!("secure erase has its own job: run_secure"),
                (Source::Local, _) => {
                    p.set_phase("Deleting");
                    remove_all(Path::new(&item.path), p)?;
                }
                (Source::Ssh { host }, _) => {
                    p.set_phase("Deleting on server");
                    let out = run_ssh(host, &format!("rm -rf -- {} && echo SQD_OK", sh_quote(&item.path)))?;
                    if !out.contains("SQD_OK") {
                        return Err("remote rm failed".into());
                    }
                }
                (Source::Rclone { .. }, _) => {
                    p.set_phase("Deleting from cloud");
                    rclone_delete(&item.path)?;
                }
                (Source::Demo, _) => unreachable!("demo deletions are simulated"),
            }
            // normalise the progress to the item size
            p.done_bytes.store(base + item.size, Ordering::Relaxed);
            Ok(())
        })();
        match result {
            Ok(()) => {
                p.freed.fetch_add(item.size, Ordering::Relaxed);
                p.completed.lock().unwrap().push(item.node);
            }
            Err(e) => {
                p.err(format!("{}: {e}", item.path));
                let factor = if mode.has_backup() { 2 } else { 1 };
                p.done_bytes.store(before + item.size * factor, Ordering::Relaxed);
            }
        }
        p.done_items.fetch_add(1, Ordering::Relaxed);
    }
}

/// `MARKETING_DEMO`: pretend to delete, touching nothing.
fn simulate(items: &[Item], mode: &Mode, p: &DeleteProgress) {
    p.set_phase(match mode {
        Mode::Trash => "Moving to Trash",
        Mode::SecureErase => "Securely erasing",
        _ => "Deleting",
    });
    for item in items {
        p.set_current(&item.path);
        let base = p.done_bytes.load(Ordering::Relaxed);
        for k in 1..=12u64 {
            std::thread::sleep(std::time::Duration::from_millis(45));
            p.done_bytes.store(base + item.size * k / 12, Ordering::Relaxed);
        }
        p.freed.fetch_add(item.size, Ordering::Relaxed);
        p.completed.lock().unwrap().push(item.node);
        p.done_items.fetch_add(1, Ordering::Relaxed);
    }
}

fn timestamp_day() -> String {
    timestamp()
}

/// Removes a file or directory tree without following symlinks, reporting progress.
pub fn remove_all(path: &Path, p: &DeleteProgress) -> Result<(), String> {
    let md = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if md.is_dir() {
        let rd = std::fs::read_dir(path).map_err(|e| format!("{}: {e}", path.display()))?;
        for e in rd.flatten() {
            if p.cancel.load(Ordering::Relaxed) {
                return Err("cancelled".into());
            }
            remove_all(&e.path(), p)?;
        }
        std::fs::remove_dir(path).map_err(|e| format!("{}: {e}", path.display()))
    } else {
        let size = crate::scan::platform::info(&md, path).alloc;
        if let Err(e) = std::fs::remove_file(path) {
            // Windows refuses to delete read-only files.
            #[allow(clippy::permissions_set_readonly_false)]
            {
                let mut perm = md.permissions();
                if perm.readonly() {
                    perm.set_readonly(false);
                    let _ = std::fs::set_permissions(path, perm);
                    std::fs::remove_file(path).map_err(|e| format!("{}: {e}", path.display()))?;
                } else {
                    return Err(format!("{}: {e}", path.display()));
                }
            }
        }
        p.done_bytes.fetch_add(size, Ordering::Relaxed);
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Secure erase
//
// Each regular file is overwritten in place following DoD 5220.22-M (ECE):
// pass 1 zeros, pass 2 ones, pass 3 random data, each flushed to disk with
// fsync. The file is then renamed to a random name (so the original name
// doesn't linger in the directory), truncated to zero and removed. Files
// with several names (hard links) are a case apart: see `run_secure`.
//
// Caveat, surfaced in the UI: on SSDs (wear levelling) and copy-on-write file
// systems (APFS, Btrfs, ZFS) the drive may write the new data elsewhere and
// keep the old blocks until they are trimmed. Full-disk encryption
// (FileVault, BitLocker, LUKS) is what really protects data on those.

const OVERWRITE_PASSES: usize = 3;

/// Fast PRNG (xoshiro256**) for the random pass, seeded from the OS.
struct Xoshiro([u64; 4]);

impl Xoshiro {
    fn from_os() -> Self {
        let mut seed = [0u8; 32];
        let from_os = std::fs::File::open("/dev/urandom").and_then(|mut f| std::io::Read::read_exact(&mut f, &mut seed));
        if from_os.is_err() {
            // Windows (or no /dev/urandom): mix time, pid and addresses.
            let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
            let mix = [t as u64, (t >> 64) as u64 ^ std::process::id() as u64, &seed as *const _ as u64, 0x9E37_79B9_7F4A_7C15];
            for (i, m) in mix.iter().enumerate() {
                seed[i * 8..i * 8 + 8].copy_from_slice(&m.to_le_bytes());
            }
        }
        let mut s = [0u64; 4];
        for (i, v) in s.iter_mut().enumerate() {
            *v = u64::from_le_bytes(seed[i * 8..i * 8 + 8].try_into().unwrap()) | 1;
        }
        Xoshiro(s)
    }
    fn next(&mut self) -> u64 {
        let r = (self.0[1].wrapping_mul(5)).rotate_left(7).wrapping_mul(9);
        let t = self.0[1] << 17;
        self.0[2] ^= self.0[0];
        self.0[3] ^= self.0[1];
        self.0[1] ^= self.0[2];
        self.0[0] ^= self.0[3];
        self.0[2] ^= t;
        self.0[3] = self.0[3].rotate_left(45);
        r
    }
    fn fill(&mut self, buf: &mut [u8]) {
        for chunk in buf.chunks_mut(8) {
            let v = self.next().to_le_bytes();
            chunk.copy_from_slice(&v[..chunk.len()]);
        }
    }
}

/// Overwrites the whole content of `path` with the DoD passes.
/// `on_pass` is called after each pass has been flushed to disk.
fn overwrite_file(path: &Path, len: u64, cancel: &AtomicBool, mut on_pass: impl FnMut()) -> Result<(), String> {
    use std::io::{Seek, SeekFrom, Write};
    let open = || std::fs::OpenOptions::new().write(true).open(path);
    let mut f = match open() {
        Ok(f) => f,
        Err(_) => {
            // read-only files (Windows attribute / unix mode): allow writing first
            if let Ok(md) = std::fs::metadata(path) {
                let mut perm = md.permissions();
                #[allow(clippy::permissions_set_readonly_false)]
                perm.set_readonly(false);
                let _ = std::fs::set_permissions(path, perm);
            }
            open().map_err(|e| format!("{}: {e}", path.display()))?
        }
    };
    let mut buf = vec![0u8; 1 << 20];
    let mut rng = Xoshiro::from_os();
    for pass in 0..OVERWRITE_PASSES {
        f.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
        match pass {
            0 => buf.fill(0x00),
            1 => buf.fill(0xFF),
            _ => {}
        }
        let mut left = len;
        while left > 0 {
            if cancel.load(Ordering::Relaxed) {
                return Err("cancelled".into());
            }
            if pass == 2 {
                rng.fill(&mut buf);
            }
            let n = left.min(buf.len() as u64) as usize;
            f.write_all(&buf[..n]).map_err(|e| format!("{}: {e}", path.display()))?;
            left -= n as u64;
        }
        f.sync_all().map_err(|e| format!("{}: {e}", path.display()))?;
        on_pass();
    }
    Ok(())
}

// A file can have several names (hard links), all showing the same data:
// overwriting or truncating it through one name destroys it under all of
// them. So data is only overwritten when every one of its names is in the
// selection. Files with a name outside it are left for last: the job then
// asks what to do (`DeleteProgress::asking`), saying where the other names
// are. Where the system can't tell (Linux, macOS) or another name is in a
// protected place, the selected name is removed and the data left alone.

/// Which file a name belongs to: the same for every name of that file.
type FileKey = (u64, u128);

/// How many names (hard links) the file at `path` has, and which file it is.
#[cfg(unix)]
fn identity(_path: &Path, md: &std::fs::Metadata) -> std::io::Result<(u64, FileKey)> {
    use std::os::unix::fs::MetadataExt;
    Ok((md.nlink(), (md.dev(), md.ino() as u128)))
}

/// How many names (hard links) the file at `path` has, and which file it is.
#[cfg(windows)]
fn identity(path: &Path, _md: &std::fs::Metadata) -> std::io::Result<(u64, FileKey)> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FileIdInfo, GetFileInformationByHandle, GetFileInformationByHandleEx, BY_HANDLE_FILE_INFORMATION, FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO, FILE_READ_ATTRIBUTES,
    };
    // only to ask about the file (no read or write access), and the file
    // itself, not what a link put in its place meanwhile points to
    let f = std::fs::OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(path)?;
    // SAFETY: a handle that stays open during the call, and a struct of
    // plain numbers for the answer.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(f.as_raw_handle() as _, &mut info) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let links = info.nNumberOfLinks as u64;
    if links <= 1 {
        return Ok((links, (0, 0)));
    }
    // The long (128 bit) id: the short one isn't always unique on ReFS, and
    // two files taken for one would be overwritten as if nothing else used them.
    // SAFETY: as above, with the size of the struct given.
    let mut id: FILE_ID_INFO = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandleEx(f.as_raw_handle() as _, FileIdInfo, &mut id as *mut _ as *mut _, std::mem::size_of::<FILE_ID_INFO>() as u32) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok((links, (id.VolumeSerialNumber, u128::from_le_bytes(id.FileId.Identifier))))
}

/// Every name of the file at `path`, as full paths. Only reads names.
#[cfg(windows)]
fn all_names(path: &Path) -> std::io::Result<Vec<String>> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_HANDLE_EOF, ERROR_MORE_DATA, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{FindClose, FindFirstFileNameW, FindNextFileNameW, GetVolumePathNameW};
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // the names come without the drive: `\folder\file`
    let mut root = vec![0u16; wide.len() + 8];
    // SAFETY: a null-terminated input and an output buffer of the size given
    // (the volume path is never longer than the path itself).
    if unsafe { GetVolumePathNameW(wide.as_ptr(), root.as_mut_ptr(), root.len() as u32) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let end = root.iter().position(|c| *c == 0).unwrap_or(root.len());
    let root = String::from_utf16_lossy(&root[..end]);
    let root = root.trim_end_matches('\\');
    let mut names = Vec::new();
    let mut buf = vec![0u16; 1024];
    let mut h = INVALID_HANDLE_VALUE;
    let result = loop {
        let mut len = buf.len() as u32;
        // SAFETY: null-terminated input, a handle that is still open, and
        // `len` says how long `buf` is; when it is too short the call fails
        // with the length needed in `len`.
        let found = if h == INVALID_HANDLE_VALUE {
            h = unsafe { FindFirstFileNameW(wide.as_ptr(), 0, &mut len, buf.as_mut_ptr()) };
            h != INVALID_HANDLE_VALUE
        } else {
            unsafe { FindNextFileNameW(h, &mut len, buf.as_mut_ptr()) != 0 }
        };
        if found {
            let end = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
            names.push(format!("{root}{}", String::from_utf16_lossy(&buf[..end])));
            continue;
        }
        // SAFETY: reads the error of the call right above.
        match unsafe { GetLastError() } {
            // a longer name: the same call again, with room for it
            ERROR_MORE_DATA if len as usize > buf.len() => buf.resize(len as usize, 0),
            ERROR_HANDLE_EOF if h != INVALID_HANDLE_VALUE => break Ok(names),
            e => break Err(std::io::Error::from_raw_os_error(e as i32)),
        }
    };
    if h != INVALID_HANDLE_VALUE {
        // SAFETY: the handle from above, closed once.
        unsafe { FindClose(h) };
    }
    result
}

/// The names of the file at `path` that aren't among `selected`, or `None`
/// when they can't be told.
#[cfg(windows)]
fn other_names(path: &Path, selected: &[&Path]) -> Option<Vec<String>> {
    let plain = |s: &str| s.trim_start_matches(r"\\?\").replace('/', "\\").to_lowercase();
    let mine: Vec<String> = selected.iter().map(|s| plain(&s.to_string_lossy())).collect();
    let others: Vec<String> = all_names(path).ok()?.into_iter().filter(|n| !mine.contains(&plain(n))).collect();
    (!others.is_empty()).then_some(others)
}

/// Linux and macOS have no way to ask for the other names of a file.
#[cfg(not(windows))]
fn other_names(_path: &Path, _selected: &[&Path]) -> Option<Vec<String>> {
    None
}

/// Removes one name of a file. It is renamed first, so the original name
/// doesn't linger in the directory; `truncate` also cuts the data to nothing
/// (for every name of the file).
fn unlink(path: &Path, truncate: bool) -> Result<(), String> {
    let mut rng = Xoshiro::from_os();
    let scrambled = path.with_file_name(format!("{:016x}", rng.next()));
    let renamed = std::fs::rename(path, &scrambled).is_ok();
    let target = if renamed { scrambled.as_path() } else { path };
    if truncate {
        if let Ok(f) = std::fs::OpenOptions::new().write(true).open(target) {
            let _ = f.set_len(0);
            let _ = f.sync_all();
        }
    }
    if let Err(e) = std::fs::remove_file(target) {
        if renamed {
            let _ = std::fs::rename(&scrambled, path);
        }
        return Err(format!("{}: {e}", path.display()));
    }
    Ok(())
}

/// Overwrites the data of the file at `path`, crediting the progress.
fn overwrite_counted(path: &Path, len: u64, alloc: u64, p: &DeleteProgress) -> Result<u64, String> {
    let mut credited = 0u64;
    if len > 0 {
        overwrite_file(path, len, &p.cancel, || {
            let step = alloc / OVERWRITE_PASSES as u64;
            p.done_bytes.fetch_add(step, Ordering::Relaxed);
            credited += step;
        })?;
    }
    p.overwritten.fetch_add(1, Ordering::Relaxed);
    Ok(credited)
}

/// Overwrites and removes a file that has this one name only.
fn shred_file(path: &Path, md: &std::fs::Metadata, p: &DeleteProgress) -> Result<(), String> {
    let alloc = crate::scan::platform::info(md, path).alloc;
    let credited = overwrite_counted(path, md.len(), alloc, p)?;
    unlink(path, true)?;
    p.done_bytes.fetch_add(alloc.saturating_sub(credited), Ordering::Relaxed);
    Ok(())
}

/// A selected name of a file that has several names.
struct Linked {
    /// Index of the selected item it is in.
    item: usize,
    path: PathBuf,
    len: u64,
    alloc: u64,
}

/// The selected names of one file, and how many names it has in all.
struct Group {
    links: u64,
    names: Vec<Linked>,
}

/// Like [`remove_all`], but overwrites every file first. Files with several
/// names are not touched: they go to `linked`, and the folders they are in
/// stay. Returns how many were left under `path`.
fn erase_tree(path: &Path, item: usize, linked: &mut Vec<(FileKey, u64, Linked)>, p: &DeleteProgress) -> Result<usize, String> {
    let md = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if md.is_dir() {
        let rd = std::fs::read_dir(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut left = 0;
        for e in rd.flatten() {
            if p.cancel.load(Ordering::Relaxed) {
                return Err("cancelled".into());
            }
            left += erase_tree(&e.path(), item, linked, p)?;
        }
        if left == 0 {
            std::fs::remove_dir(path).map_err(|e| format!("{}: {e}", path.display()))?;
        }
        Ok(left)
    } else if md.is_file() {
        // Not knowing whether the file has other names is a reason to stop,
        // not to overwrite.
        let (links, key) = identity(path, &md).map_err(|e| format!("{}: can't tell whether the file has other names: {e}", path.display()))?;
        if links > 1 {
            let alloc = crate::scan::platform::info(&md, path).alloc;
            linked.push((key, links, Linked { item, path: path.to_path_buf(), len: md.len(), alloc }));
            Ok(1)
        } else {
            shred_file(path, &md, p)?;
            Ok(0)
        }
    } else {
        // symlinks and special files: remove the entry, never follow it
        std::fs::remove_file(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(0)
    }
}

/// Removes the folders under (and including) `path` that have become empty.
fn remove_empty_dirs(path: &Path) {
    let Ok(md) = std::fs::symlink_metadata(path) else { return };
    if !md.is_dir() {
        return;
    }
    if let Ok(rd) = std::fs::read_dir(path) {
        for e in rd.flatten() {
            remove_empty_dirs(&e.path());
        }
    }
    let _ = std::fs::remove_dir(path); // fails when something is left: fine
}

/// The secure erase job: see the note on names above.
fn run_secure(items: &[Item], rules: &Rules, p: &DeleteProgress) {
    #[derive(PartialEq)]
    enum State {
        /// Not reached (the job was stopped), refused or failed: reported already.
        Closed,
        /// Everything in it is gone.
        Erased,
        /// Some of its files have several names: to be finished at the end.
        Waiting,
    }
    p.set_phase("Securely erasing");
    let mut states: Vec<State> = items.iter().map(|_| State::Closed).collect();
    let mut linked: Vec<(FileKey, u64, Linked)> = Vec::new();
    for (k, item) in items.iter().enumerate() {
        if p.cancel.load(Ordering::Relaxed) {
            p.err("cancelled by user".into());
            break;
        }
        p.set_current(&item.path);
        // Re-check right before acting: the rules are the last line of defence.
        if let Verdict::Forbidden(why) = rules.check(&item.path) {
            p.err(format!("{}: refused, {why}", item.path));
            p.done_items.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        let before = p.done_bytes.load(Ordering::Relaxed);
        match erase_tree(Path::new(&item.path), k, &mut linked, p) {
            Ok(0) => {
                p.done_bytes.store(before + item.size, Ordering::Relaxed);
                p.freed.fetch_add(item.size, Ordering::Relaxed);
                p.completed.lock().unwrap().push(item.node);
                p.done_items.fetch_add(1, Ordering::Relaxed);
                states[k] = State::Erased;
            }
            Ok(_) => states[k] = State::Waiting,
            Err(e) => {
                p.err(format!("{}: {e}", item.path));
                p.done_bytes.store(before + item.size, Ordering::Relaxed);
                p.done_items.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    // The files with several names, one group per file.
    let mut groups: Vec<Group> = Vec::new();
    let mut index: std::collections::HashMap<FileKey, usize> = std::collections::HashMap::new();
    for (key, links, name) in linked {
        let g = *index.entry(key).or_insert_with(|| {
            groups.push(Group { links, names: Vec::new() });
            groups.len() - 1
        });
        groups[g].names.push(name);
    }
    // Bytes of each item that stay on the disk, for another name.
    let mut not_freed = vec![0u64; items.len()];
    let mut outside: Vec<(Group, bool)> = Vec::new();
    let mut shared: Vec<SharedFile> = Vec::new();
    for g in groups {
        if p.cancel.load(Ordering::Relaxed) {
            continue; // stopped: nothing more is touched
        }
        let first = &g.names[0];
        p.set_current(&first.path.to_string_lossy());
        // Every name is selected (and still is: counted again right before
        // overwriting): nothing else uses the data.
        let inside = g.names.len() as u64 == g.links && std::fs::symlink_metadata(&first.path).and_then(|md| identity(&first.path, &md)).is_ok_and(|(links, _)| links == g.links);
        if inside {
            match overwrite_counted(&first.path, first.len, first.alloc, p) {
                Ok(_) => {
                    for n in &g.names {
                        if let Err(e) = unlink(&n.path, true) {
                            p.err(e);
                        }
                    }
                }
                Err(e) => p.err(e),
            }
            continue;
        }
        let selected: Vec<&Path> = g.names.iter().map(|n| n.path.as_path()).collect();
        let others = other_names(&first.path, &selected);
        // A name in a protected place, or not knowing where the names are:
        // the data is never overwritten.
        let here_only = others.as_ref().map_or(true, |o| o.iter().any(|n| rules.check(n).is_forbidden()));
        for n in &g.names {
            shared.push(SharedFile { path: n.path.to_string_lossy().into_owned(), size: n.alloc, others: others.clone().unwrap_or_default(), here_only });
        }
        outside.push((g, here_only));
    }

    if !shared.is_empty() {
        let ask = shared.iter().any(|s| !s.here_only);
        *p.outcomes.lock().unwrap() = vec![Outcome::Pending; shared.len()];
        *p.shared.lock().unwrap() = Arc::new(shared);
        // Nothing can be erased elsewhere: nothing to choose.
        let mut choice = SharedChoice::HereOnly;
        if ask {
            p.set_current("");
            p.asking.store(true, Ordering::Relaxed);
            choice = loop {
                if p.cancel.load(Ordering::Relaxed) {
                    break SharedChoice::Keep;
                }
                if let Some(c) = p.answer.lock().unwrap().take() {
                    break c;
                }
                std::thread::sleep(std::time::Duration::from_millis(30));
            };
            p.asking.store(false, Ordering::Relaxed);
        }
        let mut row = 0;
        for (g, here_only) in &outside {
            let first = &g.names[0];
            let stopped = p.cancel.load(Ordering::Relaxed);
            let erase = choice == SharedChoice::Everywhere && !here_only && !stopped;
            let keep = choice == SharedChoice::Keep || stopped;
            if !keep {
                p.set_current(&first.path.to_string_lossy());
            }
            // "Erase everywhere": the data first, through one name.
            let overwritten = if erase { overwrite_counted(&first.path, first.len, first.alloc, p).map(|_| ()) } else { Ok(()) };
            if let Err(e) = &overwritten {
                p.err(e.clone());
            }
            if !erase && !keep {
                not_freed[first.item] += first.alloc;
            }
            for n in &g.names {
                let outcome = if keep {
                    Outcome::Kept
                } else if overwritten.is_err() {
                    Outcome::Failed
                } else {
                    match unlink(&n.path, erase) {
                        Ok(()) if erase => Outcome::Erased,
                        Ok(()) => Outcome::Unlinked,
                        Err(e) => {
                            p.err(e);
                            Outcome::Failed
                        }
                    }
                };
                let counter = match outcome {
                    Outcome::Kept => Some(&p.kept),
                    Outcome::Erased => Some(&p.erased_everywhere),
                    Outcome::Unlinked => Some(&p.unlinked),
                    Outcome::Pending | Outcome::Failed => None,
                };
                if let Some(c) = counter {
                    c.fetch_add(1, Ordering::Relaxed);
                }
                p.outcomes.lock().unwrap()[row] = outcome;
                row += 1;
            }
        }
    }

    // The items that had to wait: gone when nothing is left in them.
    for (k, item) in items.iter().enumerate() {
        if states[k] != State::Waiting {
            continue;
        }
        let path = Path::new(&item.path);
        remove_empty_dirs(path);
        if std::fs::symlink_metadata(path).is_err() {
            p.freed.fetch_add(item.size.saturating_sub(not_freed[k]), Ordering::Relaxed);
            p.completed.lock().unwrap().push(item.node);
        }
        p.done_items.fetch_add(1, Ordering::Relaxed);
    }
    if !p.cancel.load(Ordering::Relaxed) {
        p.done_bytes.store(p.total_bytes.load(Ordering::Relaxed), Ordering::Relaxed);
    }
}

fn copy_all(src: &Path, dst: &Path, p: &DeleteProgress) -> Result<(), String> {
    let md = std::fs::symlink_metadata(src).map_err(|e| e.to_string())?;
    if md.file_type().is_symlink() {
        #[cfg(unix)]
        {
            let target = std::fs::read_link(src).map_err(|e| e.to_string())?;
            std::os::unix::fs::symlink(target, dst).map_err(|e| e.to_string())?;
        }
        return Ok(());
    }
    if md.is_dir() {
        std::fs::create_dir_all(dst).map_err(|e| format!("{}: {e}", dst.display()))?;
        for e in std::fs::read_dir(src).map_err(|e| format!("{}: {e}", src.display()))?.flatten() {
            if p.cancel.load(Ordering::Relaxed) {
                return Err("cancelled".into());
            }
            copy_all(&e.path(), &dst.join(e.file_name()), p)?;
        }
        Ok(())
    } else {
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let n = std::fs::copy(src, dst).map_err(|e| format!("{}: {e}", src.display()))?;
        if n != md.len() {
            return Err(format!("{}: incomplete copy", src.display()));
        }
        p.done_bytes.fetch_add(crate::scan::platform::info(&md, src).alloc, Ordering::Relaxed);
        Ok(())
    }
}

fn backup_to_folder(source: &Source, path: &str, dest: &Path, p: &DeleteProgress) -> Result<(), String> {
    match source {
        Source::Demo => Ok(()),
        Source::Local => copy_all(Path::new(path), dest, p),
        Source::Ssh { host } => {
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            let mut c = Command::new(crate::sys::program("scp"));
            crate::scan::remote::apply_ssh_options(&mut c, host);
            let st = c
                .args(["-r", "-p", "-q"])
                .arg(format!("{host}:{}", sh_quote(path)))
                .arg(dest)
                .stdin(Stdio::null())
                .status()
                .map_err(|e| e.to_string())?;
            if st.success() { Ok(()) } else { Err("scp backup failed".into()) }
        }
        Source::Rclone { .. } => {
            let mut c = crate::rclone::command();
            let st = c.arg("copyto").arg(path).arg(dest).stdin(Stdio::null()).status().map_err(|e| e.to_string())?;
            if st.success() { Ok(()) } else { Err("rclone backup failed".into()) }
        }
    }
}

fn backup_rclone(source: &Source, path: &str, dest: &str) -> Result<(), String> {
    if !source.is_local() {
        return Err("cloud backup is only available for local files".into());
    }
    let mut c = crate::rclone::command();
    let st = c.arg("copyto").arg(path).arg(dest).stdin(Stdio::null()).status().map_err(|e| format!("cannot run rclone: {e}"))?;
    if st.success() { Ok(()) } else { Err("rclone upload failed".into()) }
}

fn rclone_delete(path: &str) -> Result<(), String> {
    let mut c = crate::rclone::command();
    // `purge` handles directories, `deletefile` single objects.
    let st = c.arg("purge").arg(path).stdin(Stdio::null()).stderr(Stdio::null()).status().map_err(|e| e.to_string())?;
    if st.success() {
        return Ok(());
    }
    let mut c = crate::rclone::command();
    let st = c.arg("deletefile").arg(path).stdin(Stdio::null()).status().map_err(|e| e.to_string())?;
    if st.success() { Ok(()) } else { Err("rclone delete failed".into()) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn fake_dir(tag: &str) -> PathBuf {
        let base = crate::testutil::dir(&format!("del-{tag}"));
        fs::create_dir_all(base.join("junk/deep")).unwrap();
        fs::write(base.join("junk/a.bin"), vec![0u8; 10_000]).unwrap();
        fs::write(base.join("junk/deep/b.bin"), vec![0u8; 20_000]).unwrap();
        fs::write(base.join("keep.txt"), b"keep me").unwrap();
        base
    }

    fn wait(p: &DeleteProgress) {
        while !p.finished.load(Ordering::Relaxed) {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    #[test]
    fn permanent_delete_only_target() {
        let base = fake_dir("perm");
        let target = base.join("junk");
        let items = vec![Item { node: 7, path: target.to_string_lossy().into(), size: 30_000 }];
        let p = start(items, Mode::Permanent, Source::Local, base.to_string_lossy().into());
        wait(&p);
        assert!(p.errors.lock().unwrap().is_empty(), "{:?}", p.errors.lock().unwrap());
        assert!(!target.exists());
        assert!(base.join("keep.txt").exists());
        assert_eq!(*p.completed.lock().unwrap(), vec![7]);
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn backup_then_delete() {
        let base = fake_dir("bak");
        let dest = crate::testutil::dir("del-bakdest");
        let target = base.join("junk");
        let items = vec![Item { node: 1, path: target.to_string_lossy().into(), size: 30_000 }];
        let p = start(items, Mode::BackupFolder(dest.clone()), Source::Local, base.to_string_lossy().into());
        wait(&p);
        assert!(p.errors.lock().unwrap().is_empty(), "{:?}", p.errors.lock().unwrap());
        assert!(!target.exists());
        let loc = PathBuf::from(p.backup_location.lock().unwrap().clone().unwrap());
        assert_eq!(fs::read(loc.join("junk/deep/b.bin")).unwrap().len(), 20_000);
        fs::remove_dir_all(&base).unwrap();
        fs::remove_dir_all(&dest).unwrap();
    }

    #[test]
    fn overwrite_replaces_every_byte() {
        let base = fake_dir("shred");
        let f = base.join("secret.txt");
        let original = b"top secret payload ".repeat(5000);
        fs::write(&f, &original).unwrap();
        let mut passes = 0;
        overwrite_file(&f, original.len() as u64, &AtomicBool::new(false), || passes += 1).unwrap();
        assert_eq!(passes, OVERWRITE_PASSES);
        let after = fs::read(&f).unwrap();
        assert_eq!(after.len(), original.len());
        assert!(!after.windows(10).any(|w| w == b"top secret"));
        // last pass is random: not all zeros / ones
        assert!(after.iter().any(|b| *b != 0x00 && *b != 0xFF));
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn secure_erase_removes_target_only() {
        let base = fake_dir("secure");
        let target = base.join("junk");
        let items = vec![Item { node: 3, path: target.to_string_lossy().into(), size: 30_000 }];
        let p = start(items, Mode::SecureErase, Source::Local, base.to_string_lossy().into());
        wait(&p);
        assert!(p.errors.lock().unwrap().is_empty(), "{:?}", p.errors.lock().unwrap());
        assert!(!target.exists());
        assert!(base.join("keep.txt").exists());
        assert_eq!(fs::read_dir(&base).unwrap().count(), 1);
        fs::remove_dir_all(&base).unwrap();
    }

    /// Waits until the job asks what to do with shared files (true) or ends (false).
    fn wait_question(p: &DeleteProgress) -> bool {
        let start = std::time::Instant::now();
        loop {
            if p.asking.load(Ordering::Relaxed) {
                return true;
            }
            if p.finished.load(Ordering::Relaxed) {
                return false;
            }
            assert!(start.elapsed().as_secs() < 60, "the job neither asked nor ended");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    #[cfg(windows)]
    fn answer(p: &DeleteProgress, choice: SharedChoice) {
        *p.answer.lock().unwrap() = Some(choice);
        wait(p);
    }

    fn no_errors(p: &DeleteProgress) {
        assert!(p.errors.lock().unwrap().is_empty(), "{:?}", p.errors.lock().unwrap());
    }

    /// `sel/plain.bin` (one name) and `sel/shared.bin`, which has a second
    /// name outside the selection: `outside/other.bin`. All of it in the
    /// build folder. Returns the folder and the content of the shared file.
    fn shared_dir(tag: &str) -> (PathBuf, Vec<u8>) {
        let base = crate::testutil::dir(&format!("del-{tag}"));
        fs::create_dir_all(base.join("sel")).unwrap();
        fs::create_dir_all(base.join("outside")).unwrap();
        fs::write(base.join("sel/plain.bin"), b"only here ".repeat(3_000)).unwrap();
        let original = b"shared data ".repeat(10_000);
        fs::write(base.join("sel/shared.bin"), &original).unwrap();
        fs::hard_link(base.join("sel/shared.bin"), base.join("outside/other.bin")).unwrap();
        (base, original)
    }

    fn erase_sel(base: &Path) -> Arc<DeleteProgress> {
        let items = vec![Item { node: 3, path: base.join("sel").to_string_lossy().into(), size: 150_000 }];
        start(items, Mode::SecureErase, Source::Local, base.to_string_lossy().into())
    }

    /// Two names of the same data, both selected (in two different items):
    /// nothing outside the selection uses it, so it is overwritten like any
    /// other file, without a question.
    #[test]
    fn secure_erase_overwrites_data_whose_names_are_all_selected() {
        let base = crate::testutil::dir("del-linked-inside");
        fs::create_dir_all(base.join("one")).unwrap();
        fs::create_dir_all(base.join("two")).unwrap();
        fs::write(base.join("one/a.bin"), b"linked ".repeat(10_000)).unwrap();
        fs::hard_link(base.join("one/a.bin"), base.join("two/b.bin")).unwrap();
        let items = vec![
            Item { node: 1, path: base.join("one").to_string_lossy().into(), size: 70_000 },
            Item { node: 2, path: base.join("two").to_string_lossy().into(), size: 0 },
        ];
        let p = start(items, Mode::SecureErase, Source::Local, base.to_string_lossy().into());
        assert!(!wait_question(&p), "nothing to ask: no name is left outside");
        no_errors(&p);
        assert!(!base.join("one").exists() && !base.join("two").exists());
        assert_eq!(*p.completed.lock().unwrap(), vec![1, 2]);
        assert!(p.shared.lock().unwrap().is_empty());
        assert_eq!(p.overwritten.load(Ordering::Relaxed), 1, "one piece of data, overwritten once");
        fs::remove_dir_all(&base).unwrap();
    }

    /// Data that also has a name outside the selection is not touched until
    /// the user has answered: everything else is erased first, then the job
    /// asks, saying where the other name is. "Remove here only" removes the
    /// selected name and leaves the data for the other one (no overwriting,
    /// and no truncating either: both reach every name).
    #[cfg(windows)]
    #[test]
    fn secure_erase_asks_before_touching_shared_data() {
        let (base, original) = shared_dir("shared-here");
        let p = erase_sel(&base);
        assert!(wait_question(&p), "the job must ask about the shared file");
        assert!(!base.join("sel/plain.bin").exists(), "everything else is erased before asking");
        assert_eq!(fs::read(base.join("sel/shared.bin")).unwrap(), original, "untouched while asking");
        assert_eq!(fs::read(base.join("outside/other.bin")).unwrap(), original, "untouched while asking");
        {
            let shared = p.shared.lock().unwrap().clone();
            assert_eq!(shared.len(), 1, "{shared:?}");
            assert!(shared[0].path.ends_with("shared.bin"), "{shared:?}");
            assert_eq!(shared[0].others.len(), 1, "{shared:?}");
            assert!(shared[0].others[0].ends_with(r"outside\other.bin"), "{shared:?}");
            assert!(Path::new(&shared[0].others[0]).is_absolute(), "{shared:?}");
            assert!(!shared[0].here_only, "{shared:?}");
        }
        answer(&p, SharedChoice::HereOnly);
        no_errors(&p);
        assert!(!base.join("sel").exists());
        let after = fs::read(base.join("outside/other.bin")).unwrap();
        if after != original {
            let how = if after.len() == original.len() { "overwritten" } else { "truncated" };
            panic!("the other name lost its data: {how} ({} of {} bytes left)", after.len(), original.len());
        }
        assert_eq!(*p.completed.lock().unwrap(), vec![3]);
        assert_eq!(p.unlinked.load(Ordering::Relaxed), 1);
        assert_eq!(p.overwritten.load(Ordering::Relaxed), 1, "only plain.bin");
        assert_eq!(*p.outcomes.lock().unwrap(), vec![Outcome::Unlinked]);
        fs::remove_dir_all(&base).unwrap();
    }

    /// "Erase everywhere": the data is overwritten and cut to nothing, so
    /// the name outside the selection is still there but empty.
    #[cfg(windows)]
    #[test]
    fn erase_everywhere_empties_the_other_name() {
        let (base, original) = shared_dir("shared-everywhere");
        let p = erase_sel(&base);
        assert!(wait_question(&p), "the job must ask about the shared file");
        answer(&p, SharedChoice::Everywhere);
        no_errors(&p);
        assert!(!base.join("sel").exists());
        let after = fs::read(base.join("outside/other.bin")).unwrap();
        assert!(after.is_empty(), "{} of {} bytes left under the other name", after.len(), original.len());
        assert_eq!(*p.completed.lock().unwrap(), vec![3]);
        assert_eq!(p.erased_everywhere.load(Ordering::Relaxed), 1);
        assert_eq!(p.overwritten.load(Ordering::Relaxed), 2, "plain.bin and the shared data");
        assert_eq!(*p.outcomes.lock().unwrap(), vec![Outcome::Erased]);
        fs::remove_dir_all(&base).unwrap();
    }

    /// "Keep them": the shared file stays, with its name and its data.
    #[cfg(windows)]
    #[test]
    fn keeping_shared_files_leaves_them_alone() {
        let (base, original) = shared_dir("shared-keep");
        let p = erase_sel(&base);
        assert!(wait_question(&p), "the job must ask about the shared file");
        answer(&p, SharedChoice::Keep);
        no_errors(&p);
        assert!(!base.join("sel/plain.bin").exists());
        assert_eq!(fs::read(base.join("sel/shared.bin")).unwrap(), original);
        assert_eq!(fs::read(base.join("outside/other.bin")).unwrap(), original);
        assert!(p.completed.lock().unwrap().is_empty(), "the folder is still there");
        assert_eq!(p.kept.load(Ordering::Relaxed), 1);
        assert_eq!(*p.outcomes.lock().unwrap(), vec![Outcome::Kept]);
        fs::remove_dir_all(&base).unwrap();
    }

    /// Stopping the job instead of answering is "keep".
    #[cfg(windows)]
    #[test]
    fn stopping_at_the_question_leaves_shared_files_alone() {
        let (base, original) = shared_dir("shared-stop");
        let p = erase_sel(&base);
        assert!(wait_question(&p), "the job must ask about the shared file");
        p.cancel.store(true, Ordering::Relaxed);
        wait(&p);
        assert_eq!(fs::read(base.join("sel/shared.bin")).unwrap(), original);
        assert_eq!(fs::read(base.join("outside/other.bin")).unwrap(), original);
        assert!(p.completed.lock().unwrap().is_empty());
        fs::remove_dir_all(&base).unwrap();
    }

    /// A file whose other name is in a protected place is only ever removed
    /// here, even after "Erase everywhere". The protected place is this test
    /// program (the rules protect the running app), which stays in the build
    /// folder; Windows also refuses to write to a program that is running.
    #[cfg(windows)]
    #[test]
    fn data_with_a_protected_name_is_never_erased() {
        let (base, _) = shared_dir("shared-protected");
        let me = std::env::current_exe().unwrap();
        let size = fs::metadata(&me).unwrap().len();
        fs::hard_link(&me, base.join("sel/app.bin")).unwrap();
        let p = erase_sel(&base);
        assert!(wait_question(&p), "shared.bin can be erased everywhere, so the job asks");
        {
            let shared = p.shared.lock().unwrap().clone();
            let app = shared.iter().find(|s| s.path.ends_with("app.bin")).unwrap_or_else(|| panic!("{shared:?}"));
            assert!(app.here_only, "{app:?}");
            let other = shared.iter().find(|s| s.path.ends_with("shared.bin")).unwrap_or_else(|| panic!("{shared:?}"));
            assert!(!other.here_only, "{other:?}");
        }
        answer(&p, SharedChoice::Everywhere);
        no_errors(&p);
        assert!(!base.join("sel").exists());
        assert_eq!(fs::metadata(&me).unwrap().len(), size, "the test program lost its content");
        assert!(fs::read(base.join("outside/other.bin")).unwrap().is_empty());
        assert_eq!(p.unlinked.load(Ordering::Relaxed), 1, "app.bin");
        assert_eq!(p.erased_everywhere.load(Ordering::Relaxed), 1, "shared.bin");
        fs::remove_dir_all(&base).unwrap();
    }

    /// Linux and macOS can't say where the other names of a file are, so
    /// there is nothing to show and nothing to ask: the selected name is
    /// removed and the data left alone.
    #[cfg(unix)]
    #[test]
    fn shared_files_are_removed_here_without_a_question() {
        let (base, original) = shared_dir("shared-unix");
        let p = erase_sel(&base);
        assert!(!wait_question(&p), "nothing to show, so nothing to ask");
        no_errors(&p);
        assert!(!base.join("sel").exists());
        assert_eq!(fs::read(base.join("outside/other.bin")).unwrap(), original);
        assert_eq!(*p.completed.lock().unwrap(), vec![3]);
        assert_eq!(p.unlinked.load(Ordering::Relaxed), 1);
        assert!(p.shared.lock().unwrap()[0].here_only);
        fs::remove_dir_all(&base).unwrap();
    }

    /// The rules are the last line of defence, so this test must not rely
    /// on them to stay harmless: it used to permanently delete "/" and
    /// expect a refusal, so a broken guard would have wiped the drive. Now
    /// the target is this test program, in the build folder, which the
    /// rules protect as the running app.
    #[test]
    fn refuses_forbidden() {
        assert!(Rules::current().check("/").is_forbidden());
        let me = std::env::current_exe().unwrap();
        let folder = me.parent().unwrap().to_string_lossy().into_owned();
        let p = start(vec![Item { node: 1, path: me.to_string_lossy().into(), size: 1 }], Mode::Permanent, Source::Local, folder);
        wait(&p);
        let errors = p.errors.lock().unwrap();
        assert!(errors.len() == 1 && errors[0].contains("refused"), "{errors:?}");
        assert!(p.completed.lock().unwrap().is_empty());
        assert!(me.exists());
    }
}
