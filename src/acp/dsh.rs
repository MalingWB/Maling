use std::{
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use crate::config::DiagnosticError;
use crate::process::{background_command, find_executable_in_paths};
use serde::Deserialize;

pub(super) const AGENT: &str = "deepseek-harness";
const PACKAGE: &str = "@deepseek-ai/dsh";
const MAX_SHIM_BYTES: u64 = 64 * 1024;

#[derive(Deserialize)]
#[serde(tag = "code", content = "params")]
enum ModelWarning {
    #[serde(rename = "dsh.provider-conflict")]
    Conflict { provider: String },
    #[serde(rename = "dsh.provider-invalid")]
    Invalid { provider: String, profile: Profile },
    #[serde(rename = "dsh.profile-unreadable")]
    Unreadable { profile: Profile },
}

#[derive(Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
enum Profile {
    Desktop,
    Web,
}

pub(super) fn warning(line: &str) -> Option<DiagnosticError> {
    let json = line
        .strip_prefix(r#"{"dshModelDiagnostic":"#)?
        .strip_suffix('}')?;
    let (code, params) = match serde_json::from_str::<ModelWarning>(json).ok()? {
        ModelWarning::Conflict { provider } => (
            "dsh.provider-conflict",
            serde_json::json!({ "provider": provider }),
        ),
        ModelWarning::Invalid { provider, profile } => (
            "dsh.provider-invalid",
            serde_json::json!({ "provider": provider, "profile": profile }),
        ),
        ModelWarning::Unreadable { profile } => (
            "dsh.profile-unreadable",
            serde_json::json!({ "profile": profile }),
        ),
    };
    Some(DiagnosticError {
        code: code.to_owned(),
        params,
        raw: None,
    })
}
const HOST: &str = concat!(
    include_str!("../../resources/dsh-acp-profiles.cjs"),
    "\nlaunch(process.argv[1]).catch(() => { report('dsh.start-failed', {}); process.exitCode = 1; });"
);

pub(super) fn launch(
    agent: &str,
    executable: &Path,
    args: &[String],
    path: Option<&str>,
) -> Option<Command> {
    if agent != AGENT || args != ["--profile", "acp"] {
        return None;
    }
    let anchor = installation(executable)?;
    let node_name = if cfg!(windows) { "node.exe" } else { "node" };
    let local_node = executable.parent()?.join(node_name);
    let node = if local_node.is_file() {
        local_node
    } else {
        find_executable_in_paths(node_name, path.map(OsStr::new))?
    };
    let mut command = background_command(node);
    command
        .args(["--input-type=commonjs", "-e", HOST, "--"])
        .arg(anchor);
    Some(command)
}

// Resolve only the package that owns the selected binary. npm uses a symlink
// on Unix and a package-relative shim on Windows. Custom launchers run as supplied.
fn installation(executable: &Path) -> Option<PathBuf> {
    let real = dunce::canonicalize(executable).ok()?;
    let dir = real.parent()?;
    let anchor = if real.extension() == Some(OsStr::new("js")) {
        dir.parent()?.join("package.json")
    } else {
        if !executable
            .file_stem()?
            .to_str()?
            .eq_ignore_ascii_case("dsh")
            || !matches!(
                real.extension().and_then(OsStr::to_str),
                None | Some("cmd" | "ps1" | "bat")
            )
        {
            return None;
        }
        if fs::metadata(&real).ok()?.len() > MAX_SHIM_BYTES {
            return None;
        }
        let shim = fs::read_to_string(&real).ok()?.replace('\\', "/");
        let package = if shim.contains("node_modules/@deepseek-ai/dsh/") {
            dir.join("node_modules").join(PACKAGE)
        } else if dir.file_name() == Some(OsStr::new(".bin"))
            && shim.contains("../@deepseek-ai/dsh/")
        {
            dir.parent()?.join(PACKAGE)
        } else {
            return None;
        };
        package.join("package.json")
    };
    let manifest: serde_json::Value = serde_json::from_slice(&fs::read(&anchor).ok()?).ok()?;
    if manifest["name"] != PACKAGE {
        return None;
    }
    let bin = dunce::canonicalize(anchor.parent()?.join(manifest["bin"]["dsh"].as_str()?)).ok()?;
    if real.extension() == Some(OsStr::new("js")) && real != bin {
        return None;
    }
    Some(anchor)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_selected_npm_binary_activates_the_builtin_adapter() {
        let temp = tempfile::tempdir().unwrap();
        let prefix = temp.path().join("npm prefix");
        let root = prefix.join("node_modules").join(PACKAGE);
        fs::create_dir_all(root.join("lib")).unwrap();
        fs::write(
            root.join("package.json"),
            r#"{"name":"@deepseek-ai/dsh","bin":{"dsh":"lib/bin.js"}}"#,
        )
        .unwrap();
        let script = root.join("lib/bin.js");
        fs::write(&script, "// fixture").unwrap();
        let shim = prefix.join("dsh.cmd");
        fs::write(
            &shim,
            r#""%dp0%\node_modules\@deepseek-ai\dsh\lib\bin.js" %*"#,
        )
        .unwrap();
        assert_eq!(installation(&script), installation(&shim));
        assert!(installation(&shim).is_some());
        let args = ["--profile".to_owned(), "acp".to_owned()];
        assert!(launch("custom", &shim, &args, None).is_none());
        assert!(launch(AGENT, &shim, &["web".into()], None).is_none());
        fs::write(&shim, "custom entry point").unwrap();
        assert!(installation(&shim).is_none());
    }

    #[test]
    fn diagnostics_publish_only_the_provider_identity_and_source() {
        let line = r#"{"dshModelDiagnostic":{"code":"dsh.provider-invalid","params":{"profile":"desktop","provider":"p","headers":"sensitive"},"raw":"sensitive"}}"#;
        let diagnostic = warning(line).unwrap();
        assert_eq!(
            diagnostic.params,
            serde_json::json!({"profile":"desktop","provider":"p"})
        );
        assert!(diagnostic.raw.is_none());
        assert!(warning("other stderr").is_none());
    }
}
