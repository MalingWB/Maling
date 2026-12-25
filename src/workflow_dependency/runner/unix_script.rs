//! Unix interpreters cannot exclude concurrent writes by holding the source open.
//! Give the child a private, unnamed snapshot. For an installed MCP entry, retain
//! its approved origin for interpreter-relative imports without writing to its tree.
mod snapshot;
use super::{E, Result, Utf8Path};
use std::{fs::File, os::fd::AsRawFd, process::Command};

pub(super) enum OriginMode {
    Shell,
    Python,
    Node,
}
impl OriginMode {
    pub fn for_program(name: &str) -> Result<Self> {
        match name {
            "sh" | "bash" | "dash" | "ksh" | "zsh" => Ok(Self::Shell),
            python if python.starts_with("python") => Ok(Self::Python),
            "node" | "nodejs" => Ok(Self::Node),
            _ => Err(E::Unsupported.into()),
        }
    }
}

// All bootstraps are host constants. Paths and arguments remain separate argv
// entries. The original path identifies modules; it is never reopened for code.
const SHELL_ENTRY: &str = "entry=$1; shift; . \"$entry\"";
const PYTHON_ENTRY: &str = include_str!("unix_python_entry.py");
// Node's module hooks resolve the real entry URL for relative modules.
// The helper deliberately stops on runtimes without hooks, rather than falling
// back to executing changed code from an installation path.
static NODE_ENTRY: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    use base64::Engine;
    format!(
        "data:text/javascript;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(include_bytes!("unix_node_entry.mjs"))
    )
});

pub(super) fn attach(
    command: &mut Command,
    bytes: &[u8],
    origin: &Utf8Path,
    mode: Option<&OriginMode>,
    args: &[String],
) -> Result<File> {
    let file = snapshot::inherit(command, bytes)?;
    let fd = file.as_raw_fd();
    let stream = format!("/dev/fd/{fd}");
    match mode {
        Some(OriginMode::Shell) => {
            command.args(["-c", SHELL_ENTRY, origin.as_str(), &stream]);
        }
        Some(OriginMode::Python) => {
            let isolated = command.get_args().any(|arg| arg == "-I");
            if !isolated {
                command.arg("-I");
            }
            command.args([
                "-c",
                PYTHON_ENTRY,
                &fd.to_string(),
                origin.as_str(),
                if isolated { "isolated" } else { "origin" },
            ]);
        }
        Some(OriginMode::Node) => {
            command.args([
                "--import",
                &NODE_ENTRY,
                "--",
                origin.as_str(),
                &fd.to_string(),
            ]);
        }
        None => {
            command.arg(stream);
        }
    }
    command.args(args);
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check_entry(program: &str, extension: &str, source: &[u8]) {
        let temp = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(temp.path()).unwrap();
        let entry = root.join(format!("main.{extension}"));
        std::fs::write(&entry, "not the approved script").unwrap();
        std::fs::write(root.join("adjacent.txt"), "verified\n").unwrap();
        let mut command = crate::process::background_command(program);
        command.current_dir("/");
        let _snapshot = attach(
            &mut command,
            source,
            &entry,
            Some(&OriginMode::for_program(program).unwrap()),
            &["arg & spaces".into()],
        )
        .unwrap();
        let out = command.output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8(out.stdout).unwrap().trim_end(),
            "verified:arg & spaces"
        );
    }

    #[test]
    fn shell_uses_snapshot_without_relocating_the_entry() {
        check_entry(
            "sh",
            "sh",
            br#"IFS= read -r data < "${0%/*}/adjacent.txt"; printf '%s:%s' "$data" "$1""#,
        );
    }

    #[test]
    #[ignore = "requires a local Python 3 interpreter"]
    fn python_uses_snapshot_without_relocating_the_entry() {
        check_entry(
            "python3",
            "py",
            br#"import pathlib, sys
print(pathlib.Path(__file__).with_name('adjacent.txt').read_text().strip() + ':' + sys.argv[1])"#,
        );
    }
}
