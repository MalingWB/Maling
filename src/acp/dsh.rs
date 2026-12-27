use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    process::Command,
};

use crate::config::DiagnosticError;
use crate::process::{background_command, find_executable_in_paths};
use serde::Deserialize;

pub(super) const AGENT: &str = "deepseek-harness";
const PACKAGE: &str = "@deepseek-ai/dsh";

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

pub(super) struct Backend {
    pub node: PathBuf,
    pub manifest: PathBuf,
}

impl Backend {
    pub fn args(&self) -> Vec<String> {
        vec![
            "--input-type=commonjs".into(),
            "-e".into(),
            HOST.into(),
            "--".into(),
            self.manifest.to_string_lossy().into_owned(),
        ]
    }
}

pub(super) fn resolve(
    agent: &str,
    executable: &Path,
    args: &[String],
    path: Option<&str>,
) -> Option<Backend> {
    if agent != AGENT || args != ["--profile", "acp"] {
        return None;
    }
    let installation = super::npm::resolve(executable, PACKAGE, "dsh")?;
    let node_name = if cfg!(windows) { "node.exe" } else { "node" };
    let local_node = executable.parent()?.join(node_name);
    let node = if local_node.is_file() {
        local_node
    } else {
        find_executable_in_paths(node_name, path.map(OsStr::new))?
    };
    Some(Backend {
        node,
        manifest: installation.manifest,
    })
}

pub(super) fn launch(
    agent: &str,
    executable: &Path,
    args: &[String],
    path: Option<&str>,
) -> Option<Command> {
    let backend = resolve(agent, executable, args, path)?;
    let mut command = background_command(&backend.node);
    command.args(backend.args());
    Some(command)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn only_the_selected_npm_binary_activates_the_builtin_adapter() {
        let installation = |path: &Path| crate::acp::npm::resolve(path, PACKAGE, "dsh");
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
