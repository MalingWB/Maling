use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    process::Command,
};

use crate::process::{background_command, find_executable_in_paths};

const AGENT: &str = "deepseek-harness";
const PACKAGE: &str = "@deepseek-ai/dsh";
const ACP_ARGS: [&str; 2] = ["--profile", "acp"];

pub(super) fn uses_model_protocol(agent: &str, args: &[String]) -> bool {
    // Node prepends an absolute entry point. A linked package can live anywhere.
    agent == AGENT
        && (args == ACP_ARGS
            || matches!(args, [entry, rest @ ..] if Path::new(entry).is_absolute() && rest == ACP_ARGS))
}

pub(super) struct Backend {
    pub node: PathBuf,
    pub script: PathBuf,
}

impl Backend {
    pub fn args(&self) -> Vec<String> {
        let mut args = vec![self.script.to_string_lossy().into_owned()];
        args.extend(ACP_ARGS.map(String::from));
        args
    }
}

pub(super) fn resolve(
    agent: &str,
    executable: &Path,
    args: &[String],
    path: Option<&str>,
) -> Option<Backend> {
    if agent != AGENT || args != ACP_ARGS {
        return None;
    }
    let script = super::npm::resolve(executable, PACKAGE, "dsh")?;
    let node_name = if cfg!(windows) { "node.exe" } else { "node" };
    let local_node = executable.parent()?.join(node_name);
    let node = if local_node.is_file() {
        local_node
    } else {
        find_executable_in_paths(node_name, path.map(OsStr::new))?
    };
    Some(Backend { node, script })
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
        assert!(uses_model_protocol(AGENT, &args));
        assert!(!uses_model_protocol("custom", &args));
        assert!(!uses_model_protocol(
            AGENT,
            &["--profile".into(), "web".into()]
        ));
        let mut prepared = vec![script.to_str().unwrap().to_owned()];
        prepared.extend(args);
        assert!(uses_model_protocol(AGENT, &prepared));
        prepared[0] = prefix
            .join("linked/lib/bin.js")
            .to_str()
            .unwrap()
            .to_owned();
        assert!(uses_model_protocol(AGENT, &prepared));
        prepared.push("--custom".into());
        assert!(!uses_model_protocol(AGENT, &prepared));
        fs::write(&shim, "custom entry point").unwrap();
        assert!(installation(&shim).is_none());
    }
}
