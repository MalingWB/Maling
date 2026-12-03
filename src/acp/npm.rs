use std::{
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
};

const MAX_SHIM_BYTES: u64 = 64 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct NpmBin {
    pub manifest: PathBuf,
    pub script: PathBuf,
}

/// Resolve the npm package that owns the selected launcher. Both supported
/// packages put their bin script one directory below their manifest.
pub(super) fn resolve(executable: &Path, package: &str, command: &str) -> Option<NpmBin> {
    let real = dunce::canonicalize(executable).ok()?;
    let dir = real.parent()?;
    let direct_script = matches!(
        real.extension().and_then(OsStr::to_str),
        Some("js" | "cjs" | "mjs")
    );
    let (root, shim_target) = if direct_script {
        (dir.parent()?.to_path_buf(), None)
    } else {
        if !executable
            .file_stem()?
            .to_str()?
            .eq_ignore_ascii_case(command)
            || !matches!(
                real.extension().and_then(OsStr::to_str),
                None | Some("cmd" | "ps1" | "bat")
            )
            || fs::metadata(&real).ok()?.len() > MAX_SHIM_BYTES
        {
            return None;
        }
        let shim = fs::read_to_string(&real).ok()?.replace('\\', "/");
        let prefix = if shim.contains(&format!("node_modules/{package}/")) {
            "node_modules"
        } else if dir.file_name() == Some(OsStr::new(".bin")) {
            ".."
        } else {
            return None;
        };
        (
            dir.join(prefix).join(package),
            Some((shim, format!("{prefix}/{package}/"))),
        )
    };
    let root = dunce::canonicalize(root).ok()?;
    let manifest = root.join("package.json");
    let metadata: serde_json::Value = serde_json::from_slice(&fs::read(&manifest).ok()?).ok()?;
    if metadata["name"] != package {
        return None;
    }
    let entry = metadata["bin"][command].as_str()?.trim_start_matches("./");
    let script = dunce::canonicalize(root.join(entry)).ok()?;
    if !script.starts_with(&root) || !script.is_file() {
        return None;
    }
    match shim_target {
        Some((shim, prefix)) if !shim.contains(&format!("{prefix}{entry}")) => return None,
        None if real != script => return None,
        _ => {}
    }
    Some(NpmBin { manifest, script })
}
