//! Keep negative Git fixtures independent of repositories containing the test TEMP.
//! Git and Gold Band both read process-wide environment variables. Only change
//! them in a child running this exact test, never in the parallel test harness.
use gold_band::process::background_command;
use std::env;

pub fn rerun_if_needed() -> bool {
    const OVERRIDES: &[&str] = &[
        "GOLD_BAND_HOME",
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
    ];
    let temp = env::temp_dir();
    let ceiling = env::var_os("GIT_CEILING_DIRECTORIES");
    if OVERRIDES.iter().all(|key| env::var_os(key).is_none())
        && (ceiling.as_deref() == Some(temp.as_os_str())
            || !temp
                .canonicalize()
                .unwrap()
                .ancestors()
                .any(|dir| dir.join(".git").try_exists().unwrap() || dir.join("HEAD").is_file()))
    {
        return false;
    }

    let thread = std::thread::current();
    let name = thread.name().expect("named Rust test");
    let mut child = background_command(env::current_exe().unwrap());
    for key in OVERRIDES {
        child.env_remove(key);
    }
    let output = child
        .env("GIT_CEILING_DIRECTORIES", temp)
        .args(["--exact", name, "--test-threads=1", "--format=pretty"])
        .output()
        .unwrap();
    assert!(
        output.status.success()
            && String::from_utf8_lossy(&output.stdout).contains("test result: ok. 1 passed;"),
        "{name}: {output:?}"
    );
    true
}
