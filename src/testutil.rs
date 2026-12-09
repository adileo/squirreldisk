//! Helpers for tests.
//!
//! Everything a test writes stays in the build folder
//! (`target/<profile>/test-files`), never in the system's temp folder.

use std::ffi::OsStr;
use std::path::PathBuf;

/// `target/<profile>`: the build folder these tests belong to.
pub fn build_folder() -> PathBuf {
    let exe = std::env::current_exe().expect("path of the test program");
    let deps = exe.parent().expect("folder of the test program");
    // refuse to guess: a test must never write outside the build folder
    assert!(
        deps.file_name().is_some_and(|n| n == "deps"),
        "tests write only in the build folder; expected the test program in target/<profile>/deps, not {}",
        exe.display()
    );
    deps.parent().expect("target/<profile>").to_path_buf()
}

/// A new, empty folder for one test: `target/<profile>/test-files/<name>-<pid>`.
pub fn dir(name: &str) -> PathBuf {
    let d = build_folder().join("test-files").join(format!("{name}-{}", std::process::id()));
    if d.exists() {
        std::fs::remove_dir_all(&d).expect("clear the old test folder");
    }
    std::fs::create_dir_all(&d).expect("create the test folder");
    d
}

/// Names the test a copy of this program was started for by [`run_isolated`].
#[cfg_attr(not(windows), allow(dead_code))]
const ISOLATED: &str = "SQD_TEST_ISOLATED";

/// True inside the copy of this program that [`run_isolated`] started for `test`.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn is_isolated(test: &str) -> bool {
    std::env::var(ISOLATED).is_ok_and(|t| t == test)
}

/// Runs `test` (its full name, such as `safety::tests::some_test`) in a new
/// copy of this test program, with `envs` added to its environment, and
/// fails if it fails. For tests that need process-wide state, such as
/// environment variables: the tests running beside them never see it.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn run_isolated(test: &str, envs: &[(&str, &OsStr)]) {
    let exe = std::env::current_exe().expect("path of the test program");
    let mut c = std::process::Command::new(&exe);
    c.args([test, "--exact", "--nocapture", "--test-threads=1"]).env(ISOLATED, test);
    for (k, v) in envs {
        c.env(k, v);
    }
    let out = c.output().expect("start a copy of the test program");
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success(), "{test} failed in its own process:\n{text}");
    // a mistyped name runs nothing and still succeeds
    assert!(text.contains("1 passed"), "{test} did not run in its own process (wrong name?):\n{text}");
}
