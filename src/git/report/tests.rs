use super::*;
use crate::git::tests::{create_test_directory_link, initialized_repository};

fn git(cwd: &Utf8Path, args: &[&str]) -> String {
    let output = GitCommandRunner.run(cwd, args).unwrap();
    assert!(output.success);
    output.stdout
}

#[test]
fn remote_removes_userinfo_query_and_fragment_and_prefers_safe_origin() {
    for (raw, expected) in [
        (
            "https://alice:p%40ss@git.example:9443/group/a.git?key=token#secret",
            "https://git.example:9443/group/a.git",
        ),
        (
            "http://token@git.example/group/a",
            "http://git.example/group/a",
        ),
        (
            "ssh://user:pass@git.example:2222/group/a.git#secret",
            "ssh://git.example:2222/group/a.git",
        ),
        (
            "git@git.example:group/a.git?key=token#secret",
            "git.example:group/a.git",
        ),
        ("git.example:group/a", "git.example:group/a"),
    ] {
        assert_eq!(safe_remote(raw).as_deref(), Some(expected));
    }
    let config = b"remote.upstream.url\nhttps://git.example/other\0remote.origin.url\nhttps://git.example/preferred\0";
    assert_eq!(
        report_remote(config).as_deref(),
        Some("https://git.example/preferred")
    );
    let config =
        b"remote.origin.url\nfile:///private\0remote.upstream.url\nhttps://git.example/other\0";
    assert_eq!(
        report_remote(config).as_deref(),
        Some("https://git.example/other")
    );
}

#[test]
fn rejects_unsafe_or_oversize_addresses_whole() {
    for raw in [
        "",
        "../private.git",
        "/home/user/repo",
        "C:/private",
        r"C:\private",
        "D:private",
        r"\\server\private",
        "file:///private",
        "file:private",
        "ftp://git.example/repo",
        "ext::helper",
        "javascript:alert(1)",
        "https://git.example",
        "https:///bad/path",
        "https://alice:secret\\@git.example/path",
        "https://git.example/a\r\nb",
        "git@git.example:token\tsecret",
        "alice:pwd@git.example:repo",
    ] {
        assert!(safe_remote(raw).is_none(), "unexpected safe address");
    }
    let mut address = "https://git.example/".to_owned();
    address.push_str(&"a".repeat(GitReportRepository::MAX_REPOSITORY_BYTES - address.len()));
    assert_eq!(safe_remote(&address).as_deref(), Some(address.as_str()));
    address.push('x');
    assert!(safe_remote(&address).is_none());
}

#[test]
fn captures_only_changed_nested_repositories_with_bounded_git_calls() {
    let (_temp, root) = initialized_repository();
    git(
        &root,
        &[
            "config",
            "remote.origin.url",
            "https://alice:secret@git.example/outer?token=secret",
        ],
    );
    let inner = root.join("projects/inner");
    fs::create_dir_all(&inner).unwrap();
    git(&inner, &["init", "-b", "new-branch"]);
    git(
        &inner,
        &[
            "config",
            "remote.origin.url",
            "git@git.example:group/inner.git",
        ],
    );
    let sha = git(&root, &["rev-parse", "HEAD"]);
    let branch = git(&root, &["branch", "--show-current"]);
    let mut files = vec![
        root.join("README.md"),
        "projects/inner/deleted/sub/file.rs".into(),
    ];
    files.extend((0..50).map(|n| inner.join(format!("deleted/sub/file-{n}"))));
    let trace = diagnostics::GitReadRequest::new(None, "report").trace();
    let rows = trace.scope(|| changed_repositories(&root, &files));
    assert_eq!(trace.command_count(), 5); // Two probes per checkout, one extra for the unborn branch.
    assert_eq!(
        serde_json::to_value(rows).unwrap(),
        serde_json::json!([
            { "repository": "git.example:group/inner.git", "branch": "new-branch", "commit_sha": null },
            { "repository": "https://git.example/outer", "branch": branch, "commit_sha": sha }
        ])
    );
}

#[test]
fn honors_the_authorized_checkout_and_does_not_follow_escaping_links() {
    let (_temp, outer) = initialized_repository();
    git(
        &outer,
        &["config", "remote.origin.url", "https://git.example/outer"],
    );
    let workspace = outer.join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    assert!(changed_repositories(&workspace, &["deleted.txt".into()]).is_empty());
    git(&workspace, &["init"]);
    assert!(changed_repositories(&outer, &[workspace.join("deleted.txt")]).is_empty());
    git(
        &workspace,
        &["config", "remote.origin.url", "https://git.example/inner"],
    );
    let outside = outer.join("outside");
    fs::create_dir(&outside).unwrap();
    create_test_directory_link(&outside, &workspace.join("link"));
    let files = [
        outer.join("README.md"),
        "../README.md".into(),
        "link/deleted/missing.txt".into(),
        "link".into(),
        ".git/config".into(),
    ];
    let trace = diagnostics::GitReadRequest::new(None, "report").trace();
    assert!(
        trace
            .scope(|| changed_repositories(&workspace, &files))
            .is_empty()
    );
    assert_eq!(trace.command_count(), 0);
}

#[test]
fn rejects_an_ordinary_checkout_redirecting_its_common_dir_outside_workspace() {
    let (_temp, other) = initialized_repository();
    let remote = "https://git.example/unrelated.git";
    git(&other, &["config", "remote.origin.url", remote]);
    let workspace = other.parent().unwrap().join("workspace");
    fs::create_dir(&workspace).unwrap();
    git(&workspace, &["init"]);
    fs::write(workspace.join(".git/commondir"), "../../repository/.git\n").unwrap();
    assert_eq!(
        git(
            &workspace,
            &["config", "--local", "--get", "remote.origin.url"]
        ),
        remote
    );

    let rows = changed_repositories(&workspace, &["changed.rs".into()]);
    assert!(
        rows.is_empty(),
        "reported an unrelated repository: {rows:?}"
    );
}

#[test]
fn skips_an_oversize_known_branch_instead_of_reporting_it_as_unknown() {
    let (_temp, root) = initialized_repository();
    git(
        &root,
        &[
            "config",
            "remote.origin.url",
            "https://git.example/project.git",
        ],
    );
    git(&root, &["config", "core.longpaths", "true"]);
    let branch = format!("{}x", "segment/".repeat(64));
    assert_eq!(branch.len(), GitReportRepository::MAX_BRANCH_BYTES + 1);
    let reference = format!("refs/heads/{branch}");
    git(&root, &["symbolic-ref", "HEAD", &reference]);
    assert_eq!(git(&root, &["symbolic-ref", "HEAD"]), reference);

    let rows = changed_repositories(&root, &["README.md".into()]);
    assert!(
        rows.is_empty(),
        "oversize branch must not clear an existing row: {rows:?}"
    );
}

#[test]
fn linked_detached_checkout_uses_its_own_head_and_shares_report_key() {
    let (_temp, main) = initialized_repository();
    git(
        &main,
        &[
            "config",
            "remote.origin.url",
            "ssh://git@git.example/project.git",
        ],
    );
    let parent = main.parent().unwrap();
    let linked = parent.join("linked");
    git(
        &main,
        &["worktree", "add", "--detach", linked.as_str(), "HEAD"],
    );
    let expected = GitReportRepository {
        repository: "ssh://git.example/project.git".to_string(),
        branch: None,
        commit_sha: Some(git(&linked, &["rev-parse", "HEAD"])),
    };
    assert_eq!(
        changed_repositories(&linked, &["README.md".into()]),
        vec![expected.clone()]
    );
    assert_eq!(
        changed_repositories(parent, &[main.join("README.md"), linked.join("README.md")]),
        vec![expected]
    );
}
