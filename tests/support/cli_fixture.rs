use camino::{Utf8Path, Utf8PathBuf};
use std::sync::OnceLock;

/// Keep the granted program independent of the integration test binary, whose
/// debug info alone can exceed the host's executable size limit on Linux.
pub fn executable() -> &'static Utf8Path {
    static CLI: OnceLock<Utf8PathBuf> = OnceLock::new();
    CLI.get_or_init(|| {
        let dir = Utf8PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(env!("CARGO_CRATE_NAME"));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("forge_cli{}", std::env::consts::EXE_SUFFIX));
        let status = gold_band::process::background_command("rustc")
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .args([
                "--edition=2024",
                "--test",
                "tests/support/forge_cli.rs",
                "-o",
            ])
            .arg(&path)
            .status()
            .expect("compile Forge CLI fixture");
        assert!(status.success(), "Forge CLI fixture build failed: {status}");
        path
    })
}
