//! Message policy for manual desktop SCM commits, not runtime checkpoints or merges.
//!
//! Confirmed manual commits run as a native Git transaction: the confirmation
/// snapshot, the staged-delta validation and `git commit` all read one private
/// copy of the shared index, and a process-local `reference-transaction` guard
/// aborts the ref update if the final tree, the target ref identity, or the
/// pre-commit ref value no longer matches the confirmed snapshot. User hooks
/// keep running exactly once and the shared index is never written.
use anyhow::Result;
use camino::Utf8Path;
use serde::Serialize;
use std::process::Stdio;

use super::GitServiceError;

pub const MALING_COMMIT_TRAILER: &str = "Submitted-via: Maling";

const GUARD_ENV_REF: &str = "MALING_COMMIT_GUARD_REF";
const GUARD_ENV_OLD_OID: &str = "MALING_COMMIT_GUARD_OLD_OID";
const GUARD_ENV_TREE: &str = "MALING_COMMIT_GUARD_TREE";

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitCommitMessagePreview {
    pub message: String,
    pub commit_source_marker_enabled: bool,
    pub staged_revision: Option<String>,
}

impl GitCommitMessagePreview {
    /// The input to Git, before normal repository hooks (which may reject or edit it).
    pub fn from_draft(subject: &str, body: Option<&str>, enabled: bool) -> Result<Self> {
        let subject = subject.trim();
        if subject.is_empty() || subject.contains(['\r', '\n']) {
            return Err(
                GitServiceError::new("git.invalid-commit-subject", serde_json::json!({})).into(),
            );
        }
        let body = body.unwrap_or_default();
        let mut message = subject.to_owned();
        message.push('\n');
        if enabled {
            append_marked_body(&mut message, subject, body);
        } else if !body.trim().is_empty() {
            // Keep the pre-existing plain commit input and Git cleanup behavior.
            message.push('\n');
            message.push_str(body.trim());
            message.push('\n');
        }
        Ok(Self {
            message,
            commit_source_marker_enabled: enabled,
            staged_revision: None,
        })
    }

    pub(super) fn confirmed_git_args(
        &self,
        expected: Option<&str>,
    ) -> Result<&'static [&'static str]> {
        if self
            .commit_source_marker_enabled
            .then_some(self.message.as_str())
            != expected
        {
            return Err(
                GitServiceError::new("git.commit-message-changed", serde_json::json!({})).into(),
            );
        }
        Ok(if self.commit_source_marker_enabled {
            &["commit", "--cleanup=verbatim", "--file=-"]
        } else {
            &["commit", "--file=-"]
        })
    }
}

/// Bind the confirmation to this worktree, its base, the target ref identity and
/// the exact staged delta. Raw NUL-delimited records include path bytes, modes and
/// complete object IDs. Stream them instead of holding O(changed paths) bytes or
/// reading file/blob contents.
pub(super) fn staged_revision(
    mut git: std::process::Command,
    workspace_key: &str,
    head: Option<&str>,
    ref_name: &str,
) -> Result<String> {
    use std::process::Stdio;
    let mut hash = blake3::Hasher::new();
    hash.update(workspace_key.as_bytes());
    hash.update(b"\0");
    hash.update(head.unwrap_or_default().as_bytes());
    hash.update(b"\0");
    hash.update(ref_name.as_bytes());
    hash.update(b"\0");
    let mut child = git
        .args([
            "--no-pager",
            "diff",
            "--cached",
            "--raw",
            "--no-abbrev",
            "-z",
            "--no-renames",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=none",
        ])
        .args(head)
        .arg("--")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let copied = std::io::copy(
        &mut child.stdout.take().expect("piped Git stdout"),
        &mut hash,
    );
    let status = child.wait()?;
    copied?;
    if !status.success() {
        return Err(GitServiceError::new(
            "git.status-failed",
            serde_json::json!({"exitCode": status.code()}),
        )
        .into());
    }
    Ok(hash.finalize().to_hex().to_string())
}

pub(super) fn check_staged_revision(expected: Option<&str>, actual: Option<&str>) -> Result<()> {
    if expected != actual {
        return Err(GitServiceError::new("git.ref-changed", serde_json::json!({})).into());
    }
    Ok(())
}

/// Everything the confirmed commit is allowed to publish, captured from the
/// isolated index copy and the checkout state at confirmation time.
pub(super) struct ConfirmedCommitTransaction {
    /// Private temp directory holding the index copy and the guard marker.
    /// Held for the transaction lifetime; removed on drop.
    workspace: tempfile::TempDir,
    /// Private copy of the shared index; validation and commit both read it.
    index_path: String,
    /// Fully qualified target ref, or `HEAD` for a detached checkout.
    expected_ref: String,
    /// Ref value before the commit; the all-zero OID for an unborn branch,
    /// with the length of the active object format.
    expected_old_oid: String,
    /// Tree the confirmed index produces, before any hook runs.
    expected_tree: String,
    /// Marker file the guard touches when it, not a user hook, rejects the
    /// transaction; distinguishes `git.ref-changed` from `git.commit-failed`.
    rejection_marker: std::path::PathBuf,
}

impl ConfirmedCommitTransaction {
    /// Copy the shared index to a private file and bind it to the current
    /// checkout state. The transaction owns its temp directory, so the
    /// private index lives exactly as long as the commit does.
    pub(super) fn capture(cwd: &Utf8Path, head: Option<&str>, expected_ref: &str) -> Result<Self> {
        let mut index_probe = super::git_background_command()
            .ok_or_else(|| GitServiceError::new("git.not-installed", serde_json::json!({})))?;
        index_probe.arg("-C").arg(cwd.as_str());
        let index_path = read_git_path(index_probe, "index")?;
        let mut temporary = tempfile::Builder::new();
        temporary.prefix("gold-band-commit-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            temporary.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let workspace = temporary.tempdir().map_err(|error| {
            GitServiceError::new(
                "git.status-failed",
                serde_json::json!({"error": error.to_string()}),
            )
        })?;
        let staged_index = workspace.path().join("index");
        std::fs::copy(&index_path, &staged_index).map_err(|error| {
            GitServiceError::new(
                "git.status-failed",
                serde_json::json!({"error": error.to_string()}),
            )
        })?;
        let tree = write_tree(cwd, &staged_index)?;
        let rejection_marker = workspace.path().join("guard-rejected");
        // An unborn branch starts from the all-zero OID of the object format
        // in use, derived from the real OID length rather than hardcoded.
        let expected_old_oid = head
            .map(str::to_string)
            .unwrap_or_else(|| "0".repeat(tree.len()));
        Ok(Self {
            workspace,
            index_path: staged_index.to_string_lossy().into_owned(),
            expected_ref: expected_ref.to_string(),
            expected_old_oid,
            expected_tree: tree,
            rejection_marker,
        })
    }

    pub(super) fn index_path(&self) -> &str {
        &self.index_path
    }

    /// Run the guarded `git commit`: the process reads the isolated index via
    /// `GIT_INDEX_FILE`, user hooks run through a forwarding overlay, and the
    /// process-local `reference-transaction` guard aborts the ref update when
    /// the final tree, target ref, or old ref value diverge from the snapshot.
    pub(super) fn run_guarded_commit(
        &self,
        mut git: std::process::Command,
        args: &[&str],
        message: &[u8],
        user_hooks_path: &str,
    ) -> Result<std::process::Output> {
        let overlay = self.workspace.path().join("hooks");
        install_hooks(&overlay, user_hooks_path)?;
        let mut config = std::ffi::OsString::from("core.hooksPath=");
        config.push(overlay);
        git.arg("-c")
            .arg(config)
            .env("GIT_INDEX_FILE", &self.index_path)
            .env(GUARD_ENV_REF, &self.expected_ref)
            .env(GUARD_ENV_OLD_OID, &self.expected_old_oid)
            .env(GUARD_ENV_TREE, &self.expected_tree)
            .env("MALING_GUARD_MARKER", &self.rejection_marker)
            .env("MALING_HOOKS_DIR", user_hooks_path)
            .env(
                "MALING_PARENT_GIT_CONFIG",
                std::env::var_os("GIT_CONFIG_PARAMETERS").unwrap_or_default(),
            )
            .args(args);
        super::source_control::run_git_with_input(git, message)
    }

    /// Whether the guard (not a user hook) rejected the transaction, so the
    /// caller maps the failure to `git.ref-changed` without parsing stderr.
    pub(super) fn guard_rejected(&self) -> bool {
        self.rejection_marker
            .as_path()
            .try_exists()
            .unwrap_or(false)
    }
}

/// Resolve `git rev-parse --git-path <name>` into an absolute path.
pub(super) fn read_git_path(mut git: std::process::Command, name: &str) -> Result<String> {
    git.arg("rev-parse")
        .arg("--path-format=absolute")
        .arg("--git-path")
        .arg(name)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = git.output()?;
    if !output.status.success() {
        return Err(GitServiceError::new(
            "git.status-failed",
            serde_json::json!({"exitCode": output.status.code()}),
        )
        .into());
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut lines = text.lines();
    let path = lines
        .next()
        .unwrap_or_default()
        .trim_end_matches('\r')
        .to_string();
    if path.is_empty() || lines.next().is_some() {
        return Err(GitServiceError::new("git.status-failed", serde_json::json!({})).into());
    }
    Ok(path)
}

/// Write the tree object for the isolated index and return its OID.
fn write_tree(cwd: &Utf8Path, index_path: &std::path::Path) -> Result<String> {
    let mut git = super::git_background_command()
        .ok_or_else(|| GitServiceError::new("git.not-installed", serde_json::json!({})))?;
    git.arg("-C")
        .arg(cwd.as_str())
        .env("GIT_INDEX_FILE", &index_path)
        .args(["write-tree"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = git.output()?;
    if !output.status.success() {
        return Err(GitServiceError::new(
            "git.status-failed",
            serde_json::json!({"exitCode": output.status.code()}),
        )
        .into());
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut lines = text.lines();
    let tree = lines.next().unwrap_or_default().trim().to_string();
    if tree.is_empty() || lines.next().is_some() {
        return Err(GitServiceError::new("git.status-failed", serde_json::json!({})).into());
    }
    Ok(tree)
}

/// The static guard script, kept in its own file. No repository or user paths
/// are interpolated into it: the user hooks directory arrives via
/// `MALING_HOOKS_DIR`, expectations via the `MALING_COMMIT_GUARD_*`
/// variables, and the private rejection marker via `MALING_GUARD_MARKER`. A
/// user `reference-transaction` hook runs first with the same stdin; the
/// guard then verifies the prepared transaction and must see the expected
/// target ref.
const GUARD_HOOK: &str = include_str!("commit_guard.sh");

/// Temporary directory holding the process-local hooks overlay: forwarding
/// stubs for every user hook Git would execute, plus the static
/// `reference-transaction` guard.
fn install_hooks(dir: &std::path::Path, user_hooks_path: &str) -> Result<()> {
    // core.hooksPath may point at a repository root rather than a small hooks directory.
    // Refuse an excessive directory instead of silently omitting a configured hook.
    const MAX_ENTRIES: usize = 256;
    const FORWARD: &str = "#!/bin/sh\nexport GIT_CONFIG_PARAMETERS=\"$MALING_PARENT_GIT_CONFIG\"\nexec \"$MALING_HOOKS_DIR/${0##*/}\" \"$@\"\n";
    const GUARD: &str = "reference-transaction";
    std::fs::create_dir(dir)?;
    let add = |path: &std::path::Path, script: &str| -> std::io::Result<()> {
        use std::io::Write;
        std::fs::File::create_new(path)?.write_all(script.as_bytes())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    };
    let guard = dir.join(GUARD);
    add(&guard, GUARD_HOOK)?;
    #[cfg(unix)]
    rustix::fs::access(&guard, rustix::fs::Access::EXEC_OK)?;
    let entries = match std::fs::read_dir(user_hooks_path) {
        Ok(entries) => entries,
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(());
        }
        Err(e) => return Err(e.into()),
    };
    for (i, entry) in entries.enumerate() {
        anyhow::ensure!(
            i < MAX_ENTRIES,
            GitServiceError::new(
                "git.commit-failed",
                serde_json::json!({"reason": "core.hooksPath", "maxEntries":MAX_ENTRIES})
            )
        );
        let entry = entry?;
        let name = entry.file_name();
        if name == GUARD || name.to_string_lossy().ends_with(".sample") {
            continue;
        }
        let metadata = match std::fs::metadata(entry.path()) {
            Ok(metadata) => metadata,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        if !metadata.is_file() {
            continue;
        }
        #[cfg(unix)]
        if rustix::fs::access(entry.path(), rustix::fs::Access::EXEC_OK).is_err() {
            continue;
        }
        add(&dir.join(name), FORWARD)?;
    }
    Ok(())
}

fn trailer(line: &str) -> Option<(&str, &str)> {
    let (key, value) = line.split_once(':')?;
    let key = key.trim_end_matches([' ', '\t']);
    (!key.is_empty() && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
        .then_some((key, value))
}

fn is_source(line: &str) -> bool {
    trailer(line).is_some_and(|(key, value)| {
        key.eq_ignore_ascii_case("Submitted-via") && value.trim() == "Maling"
    })
}

fn is_continuation(line: &str) -> bool {
    line.starts_with([' ', '\t']) && !line.trim().is_empty()
}

fn is_trailer_block(lines: &[&str]) -> bool {
    !lines.is_empty()
        && lines
            .iter()
            .enumerate()
            .all(|(i, line)| (i > 0 && is_continuation(line)) || trailer(line).is_some())
}

fn has_company_header(subject: &str, body: &[&str]) -> bool {
    let Some((id, name)) = subject
        .strip_prefix("--story=[")
        .and_then(|s| s.split_once("] "))
    else {
        return false;
    };
    !id.is_empty()
        && !name.trim().is_empty()
        && body.get(1) == Some(&"#AI COMMIT#")
        && body
            .first()
            .and_then(|s| s.split_once(": "))
            .is_some_and(|(kind, desc)| {
                let token = kind
                    .trim_end_matches('!')
                    .split('(')
                    .next()
                    .unwrap_or_default();
                !token.is_empty()
                    && token.bytes().all(|b| b.is_ascii_lowercase())
                    && !desc.trim().is_empty()
            })
}

fn append_marked_body(message: &mut String, subject: &str, body: &str) {
    let lines: Vec<_> = body.lines().collect();
    let mut end = lines.len();
    let (prose, trailers) = loop {
        let Some(last) = lines[..end]
            .iter()
            .rposition(|line| !line.trim().is_empty())
        else {
            break (&[][..], &[][..]);
        };
        let start = lines[..last]
            .iter()
            .rposition(|line| line.trim().is_empty())
            .map_or(0, |i| i + 1);
        let block = &lines[start..=last];
        if is_trailer_block(block) {
            if block.iter().all(|line| is_source(line)) {
                end = start;
                continue;
            }
            break (&lines[..start], block);
        }
        // A user may have put our footer directly after prose, without a blank separator.
        if is_source(lines[last]) {
            end = last;
            while end > 0 && is_source(lines[end - 1]) {
                end -= 1;
            }
            // This paragraph also contains prose; don't reinterpret earlier body paragraphs as trailers.
            break (&lines[..end], &[][..]);
        }
        break (&lines[..end], &[][..]);
    };
    if !prose.is_empty() || !trailers.is_empty() {
        if !has_company_header(subject, &lines) {
            message.push('\n');
        }
        for line in prose {
            message.push_str(line);
            message.push('\n');
        }
        for (i, line) in trailers.iter().enumerate() {
            if is_source(line)
                && !trailers
                    .get(i + 1)
                    .is_some_and(|next| is_continuation(next))
            {
                continue;
            }
            message.push_str(line);
            message.push('\n');
        }
    }
    if trailers.is_empty() && !prose.last().is_some_and(|line| line.trim().is_empty()) {
        message.push('\n');
    }
    message.push_str(MALING_COMMIT_TRAILER);
    message.push('\n');
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marked(subject: &str, body: &str) -> String {
        GitCommitMessagePreview::from_draft(subject, Some(body), true)
            .unwrap()
            .message
    }

    #[test]
    fn plain_uses_existing_input_and_repository_cleanup() {
        let preview =
            GitCommitMessagePreview::from_draft("  title  ", Some("  body\n#AI COMMIT#  "), false)
                .unwrap();
        assert_eq!(preview.message, "title\n\nbody\n#AI COMMIT#\n");
        assert_eq!(
            preview.confirmed_git_args(None).unwrap(),
            &["commit", "--file=-"]
        );
        assert!(preview.confirmed_git_args(Some(&preview.message)).is_err());
        assert!(GitCommitMessagePreview::from_draft("invalid\nsubject", None, true).is_err());
    }

    #[test]
    fn marked_preserves_body_examples_whitespace_and_other_trailers() {
        let prose = "  leading and trailing spaces  \n\n```text\nSubmitted-via: Maling\n```";
        let body = format!(
            "{prose}\n\nSubmitted-via: Maling\nReviewed-by: A\n continuation\nSubmitted-via: Elsewhere\nsubmitted-via: Maling\n"
        );
        assert_eq!(
            marked(
                "title",
                "body\n\nReviewed-by : Alice\nSubmitted-via \t: Maling"
            ),
            "title\n\nbody\n\nReviewed-by : Alice\nSubmitted-via: Maling\n"
        );
        let actual = marked("title", &body);
        assert_eq!(
            actual,
            format!(
                "title\n\n{prose}\n\nReviewed-by: A\n continuation\nSubmitted-via: Elsewhere\nSubmitted-via: Maling\n"
            )
        );
        assert_eq!(
            marked("title", actual.strip_prefix("title\n\n").unwrap()),
            actual
        );
        assert_eq!(
            marked("title", "  kept  \n\n\n"),
            "title\n\n  kept  \n\n\nSubmitted-via: Maling\n"
        );
        assert_eq!(
            marked("title", "Submitted-via: Maling\n continuation"),
            "title\n\nSubmitted-via: Maling\n continuation\nSubmitted-via: Maling\n"
        );
    }

    #[test]
    fn marked_does_not_create_company_lines_or_duplicate_standalone_footer() {
        for body in [
            "",
            "Submitted-via: Maling",
            "Submitted-via: Maling\n\nSubmitted-via: Maling",
        ] {
            assert_eq!(marked("title", body), "title\n\nSubmitted-via: Maling\n");
        }
        assert_eq!(
            marked("title", "plain\nSubmitted-via: Maling"),
            "title\n\nplain\n\nSubmitted-via: Maling\n"
        );
        assert_eq!(
            marked("--story=[0] example", "feat: example"),
            "--story=[0] example\n\nfeat: example\nSubmitted-via: Maling\n"
        );
    }

    #[test]
    fn marked_preserves_existing_three_line_company_header() {
        let subject = "--story=[42] 修复缺陷";
        let body = "fix(api): 保留标记\r\n#AI COMMIT#";
        let expected =
            "--story=[42] 修复缺陷\nfix(api): 保留标记\n#AI COMMIT#\n\nSubmitted-via: Maling\n";
        assert_eq!(marked(subject, body), expected);
        assert_eq!(
            marked(subject, expected.split_once('\n').unwrap().1),
            expected
        );
    }
}
