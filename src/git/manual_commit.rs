//! Message policy for manual desktop SCM commits, not runtime checkpoints or merges.
use anyhow::Result;
use serde::Serialize;

use super::GitServiceError;

pub const MALING_COMMIT_TRAILER: &str = "Submitted-via: Maling";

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

/// Bind the confirmation to this worktree, its base and the exact staged delta. Raw
/// NUL-delimited records include path bytes, modes and complete object IDs. Stream
/// them instead of holding O(changed paths) bytes or reading file/blob contents.
pub(super) fn staged_revision(
    mut git: std::process::Command,
    workspace_key: &str,
    head: Option<&str>,
) -> Result<String> {
    use std::process::Stdio;
    let mut hash = blake3::Hasher::new();
    hash.update(workspace_key.as_bytes());
    hash.update(b"\0");
    hash.update(head.unwrap_or_default().as_bytes());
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
