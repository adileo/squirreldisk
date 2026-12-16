//! A short record of the last launch, `last-launch.log` in the config folder:
//! the OpenGL driver in use, startup errors and panics. On Windows the app
//! has no console, so this is what a user can send when the window stays blank.

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

static FILE: Mutex<Option<std::fs::File>> = Mutex::new(None);

/// Starts a new log (replacing the previous launch's) and records panics in it.
pub fn start() {
    let Some(dir) = crate::settings::config_dir() else { return };
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(f) = std::fs::File::create(dir.join("last-launch.log")) {
        *FILE.lock().unwrap() = Some(f);
    }
    line(&format!("SquirrelDisk {} on {} {}", env!("CARGO_PKG_VERSION"), std::env::consts::OS, std::env::consts::ARCH));
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // try_lock: a panic while writing must not deadlock here
        if let Ok(mut f) = FILE.try_lock() {
            if let Some(f) = f.as_mut() {
                let _ = writeln!(f, "panic: {info}");
            }
        }
        previous(info);
    }));
}

pub fn line(text: &str) {
    if let Some(f) = FILE.lock().unwrap().as_mut() {
        let _ = writeln!(f, "{text}");
        let _ = f.flush();
    }
}

/// Notes the first frame drawn: a blank window without it never got that far.
pub fn first_frame() {
    static DONE: AtomicBool = AtomicBool::new(false);
    if !DONE.swap(true, Ordering::Relaxed) {
        line("first frame drawn");
    }
}
