use super::*;
use std::time::Instant;
use tempfile::TempDir;

const REPORT: &str = r#"{"conclusion":"pass","fields":{"report":{"file":"a"}}}"#;

fn schema() -> OutputSchema {
    serde_json::from_str(
        r#"[{"key":"report","type":"file","required":true},{"key":"other","type":"file"}]"#,
    )
    .unwrap()
}

fn output_dir(root: &Path) -> OutputDir {
    OutputDir::create(root).unwrap()
}

fn private_dir() -> TempDir {
    let root = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
    }
    root
}

fn turn() -> (TempDir, OutputDir) {
    let root = private_dir();
    let output = output_dir(root.path());
    fs::write(output.path().join(RESULT), REPORT).unwrap();
    (root, output)
}

#[test]
fn result_removed_after_stat_is_an_open_error_not_a_missing_result() {
    let (_root, output) = turn();
    let meta = cap::stat(&output.turn, RESULT.as_ref(), cap::FollowSymlinks::No).unwrap();
    fs::remove_file(output.path().join(RESULT)).unwrap();
    assert!(matches!(
        Source::open_observed(&output.turn, RESULT, meta),
        Err(FileError::Io(io::ErrorKind::NotFound))
    ));
}

#[test]
fn turns_are_isolated_and_only_committed_snapshots_survive() {
    let root = private_dir();
    let root = root.path();
    let output = OutputDir::create(root).unwrap();
    fs::write(output.path().join(RESULT), REPORT).unwrap();
    let retry = OutputDir::create(root).unwrap();
    assert_ne!(output.path(), retry.path());
    assert!(
        retry
            .freeze(root, &schema(), &NodeRules::default(), None, None)
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        output.freeze(root, &schema(), &NodeRules::default(), None, None),
        Err(StoreError::File(FileError::Io(io::ErrorKind::NotFound)))
    ));
    let source = output.path().join(FILES).join("a");
    fs::write(&source, b"one").unwrap();
    fs::create_dir(output.path().join(FILES).join("ignored")).unwrap();
    let rollback = output
        .freeze(root, &schema(), &NodeRules::default(), None, None)
        .unwrap()
        .expect("result");
    let path = rollback.dir.as_ref().unwrap().path.clone();
    assert!(path.exists());
    drop(rollback);
    assert!(!path.exists());

    let frozen = output
        .freeze(root, &schema(), &NodeRules::default(), None, None)
        .unwrap()
        .expect("result");
    assert_eq!(frozen.result, REPORT.as_bytes());
    assert_eq!(frozen.attachments.len(), 1);
    let attachment = frozen.attachments[0].clone();
    let id = frozen.id().unwrap().to_owned();
    let snapshot = frozen.dir.as_ref().unwrap().path.clone();
    // Only a committed reference keeps a snapshot directory.
    frozen.persist();
    fs::write(source, b"two").unwrap();
    let turn_path = output.path().to_owned();
    drop(output);
    assert!(!turn_path.exists());
    let mut file = open_verified(root, &id, &attachment).unwrap();
    assert!(file.write_all(b"bad").is_err());
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, b"one");
    drop(file);

    let blob = snapshot.join(blob_name(&attachment.field));
    fs::write(&blob, b"two").unwrap();
    assert!(matches!(
        open_verified(root, &id, &attachment),
        Err(FileError::InvalidSnapshot)
    ));
    fs::write(&blob, b"one!").unwrap();
    assert!(open_verified(root, &id, &attachment).is_err());
    for invalid in [
        "..",
        "../turn-other",
        "",
        &Uuid::nil().to_string(),
        "C0000000-0000-4000-8000-000000000000",
    ] {
        assert_eq!(
            remove_registered(root, invalid, Managed::Snapshot),
            Err(FileError::InvalidSnapshot)
        );
    }
    assert!(snapshot.exists());
    remove_registered(root, &id, Managed::Snapshot).unwrap();
    remove_registered(root, &id, Managed::Snapshot).unwrap();
    assert!(!snapshot.exists());
    assert!(retry.path().exists());
}

const STANDALONE: &str = r#"{"conclusion":"pass","fields":{"report":{"file":"a"}},"files":[
    {"file":"report.pdf"},{"file":"logs.txt"},{"file":"a"},{"file":"report.pdf"}]}"#;

/// A turn whose `files/` holds the field file and two standalone files.
fn standalone_turn(root: &Path) -> (OutputDir, std::path::PathBuf) {
    let output = output_dir(root);
    let files = output.files_path();
    for (name, body) in [
        ("a", "field and listed"),
        ("report.pdf", "standalone"),
        ("logs.txt", "standalone too"),
    ] {
        fs::write(files.join(name), body).unwrap();
    }
    fs::write(output.path().join(RESULT), STANDALONE).unwrap();
    let files = files.to_path_buf();
    (output, files)
}

fn takes_files() -> NodeRules {
    NodeRules {
        attachment_list: true,
        ..NodeRules::default()
    }
}

#[test]
fn standalone_filename_cannot_overwrite_a_field_slot() {
    let root = private_dir();
    let output = output_dir(root.path());
    fs::write(output.files_path().join("field.pdf"), b"field").unwrap();
    fs::write(output.files_path().join("report"), b"separate").unwrap();
    fs::write(output.path().join(RESULT), br#"{"conclusion":"pass","fields":{"report":{"file":"field.pdf"}},"files":[{"file":"report"}]}"#).unwrap();
    let frozen = output
        .freeze(root.path(), &schema(), &takes_files(), None, None)
        .unwrap()
        .unwrap();
    assert_eq!(frozen.attachments.len(), 2);
    let first = &frozen.attachments[0];
    let second = &frozen.attachments[1];
    assert_eq!(first.field, "report");
    assert_eq!(second.name, "report");
    assert_ne!(first.field, second.field);
    for (entry, body) in [(first, "field"), (second, "separate")] {
        assert_eq!(
            io::read_to_string(open_verified(root.path(), frozen.id().unwrap(), entry).unwrap())
                .unwrap(),
            body
        );
    }
}

/// A manifest's standalone files are frozen after the field files, each once, in
/// the one directory the fields use. Only a node that takes the list may publish
/// one, and the same byte budget covers both kinds of file.
#[test]
fn standalone_files_follow_the_field_files_once_within_the_same_limits() {
    let (temp, _) = turn();
    let root = temp.path();
    let (output, _) = standalone_turn(root);
    let frozen = output
        .freeze(root, &schema(), &takes_files(), None, None)
        .unwrap()
        .expect("result");
    let attachments = frozen.attachments.clone();
    let listed: Vec<(&str, &str)> = attachments
        .iter()
        .map(|a| (a.field.as_str(), a.name.as_str()))
        .collect();
    // Field files by field name first, then the standalone files in manifest order.
    assert_eq!(
        listed,
        [
            ("report", "a"),
            ("report.pdf", "report.pdf"),
            ("logs.txt", "logs.txt")
        ]
    );
    let id = frozen.id().unwrap().to_string();
    frozen.persist();
    drop(output);
    let read = |index: usize| {
        io::read_to_string(open_verified(root, &id, &attachments[index]).unwrap()).unwrap()
    };
    assert_eq!(read(0), "field and listed");
    assert_eq!(read(1), "standalone");
    assert_eq!(read(2), "standalone too");
    remove_registered(root, &id, Managed::Snapshot).unwrap();

    // A node without the list publishes nothing that names a file. An empty list is no
    // list, so the conclusion is judged alone; a listed file must exist beside the
    // field files; the schema still has its say first.
    let without = r#"{"conclusion":"pass","fields":{"report":{"file":"a"}}}"#;
    for (rules, result, expected) in [
        (
            NodeRules::default(),
            STANDALONE,
            Err(FileError::Schema(SchemaError::FilesNotAccepted)),
        ),
        (NodeRules::default(), without, Ok(1)),
        (
            NodeRules::default(),
            r#"{"conclusion":"pass","fields":{"report":{"file":"a"}},"files":[]}"#,
            Ok(1),
        ),
        (
            takes_files(),
            r#"{"conclusion":"pass","files":[{"file":"absent.txt"}]}"#,
            Err(FileError::Schema(SchemaError::MissingField {
                key: "report".into(),
            })),
        ),
        (
            takes_files(),
            r#"{"conclusion":"pass","fields":{"report":{"file":"a"}},"files":[{"file":"absent.txt"}]}"#,
            Err(FileError::Io(io::ErrorKind::NotFound)),
        ),
    ] {
        let (output, _) = standalone_turn(root);
        fs::write(output.path().join(RESULT), result).unwrap();
        let frozen = output.freeze(root, &schema(), &rules, None, None);
        match expected {
            Ok(count) => assert_eq!(
                frozen.unwrap().unwrap().attachments.len(),
                count,
                "{result}"
            ),
            Err(error) => assert!(
                matches!(frozen, Err(StoreError::File(found)) if found == error),
                "{result}"
            ),
        }
    }

    // One byte budget for both kinds of file: 60 MiB + 60 MiB is over.
    let (output, files) = standalone_turn(root);
    for name in ["a", "report.pdf"] {
        File::create(files.join(name))
            .unwrap()
            .set_len(60 * 1024 * 1024)
            .unwrap();
    }
    assert!(matches!(
        output.freeze(root, &schema(), &takes_files(), None, None),
        Err(StoreError::File(FileError::AttachmentLimit { field })) if field == "report.pdf"
    ));
}

#[test]
fn bounded_result_uses_strict_json_and_the_claimed_schema() {
    let (root, output) = turn();
    let path = output.path().join(RESULT);
    let freeze = || output.freeze(root.path(), &schema(), &NodeRules::default(), None, None);
    fs::write(&path, br#"{"conclusion":"pass","conclusion":"pass"}"#).unwrap();
    assert!(matches!(
        freeze(),
        Err(StoreError::File(FileError::Delivery(
            DeliveryError::DuplicateKey { .. }
        )))
    ));
    fs::write(&path, br#"{"conclusion":"pass"}"#).unwrap();
    assert!(matches!(
        freeze(),
        Err(StoreError::File(FileError::Schema(
            SchemaError::MissingField { .. }
        )))
    ));
    let mut exact =
        br#"{"conclusion":"pass","fields":{"report":"https://example.org/a"}}"#.to_vec();
    exact.resize(MAX_DELIVERY_BYTES, b' ');
    fs::write(&path, &exact).unwrap();
    let frozen = freeze().unwrap().expect("result");
    assert_eq!(frozen.result, exact);
    assert!(frozen.attachments.is_empty());
    assert!(frozen.id().is_none());
    exact.push(b' ');
    fs::write(path, &exact).unwrap();
    assert!(matches!(
        freeze(),
        Err(StoreError::File(FileError::Delivery(
            DeliveryError::TooLarge
        )))
    ));
}

#[test]
fn shared_files_do_not_share_result_authority_or_fall_back_to_turn_files() {
    let (root, shared) = turn(); // A contributor forged a valid result in its parent.
    let old = output_dir(root.path());
    fs::write(old.path().join(RESULT), REPORT).unwrap();
    let current = output_dir(root.path());
    let freeze = || {
        current.freeze(
            root.path(),
            &schema(),
            &NodeRules::default(),
            Some(&shared),
            None,
        )
    };
    fs::write(current.files_path().join("a"), b"wrong root").unwrap();
    assert!(freeze().unwrap().is_none());
    fs::write(current.path().join(RESULT), REPORT).unwrap();
    assert!(matches!(
        freeze(),
        Err(StoreError::File(FileError::Io(io::ErrorKind::NotFound)))
    ));
    // Even an oversized unlisted file is not processed or charged.
    File::create(shared.files_path().join("unused"))
        .unwrap()
        .set_len(MAX_ATTACHMENT_BYTES + 1)
        .unwrap();
    let selected = shared.files_path().join("a");
    fs::write(&selected, b"shared").unwrap();
    let frozen = freeze().unwrap().unwrap();
    fs::write(selected, b"changed").unwrap();
    assert_eq!(frozen.attachments.len(), 1);
    let file = open_verified(root.path(), frozen.id().unwrap(), &frozen.attachments[0]).unwrap();
    assert_eq!(io::read_to_string(file).unwrap(), "shared");
}

#[test]
fn shared_workspace_rejects_linked_files_and_replaced_directories() {
    let (root, current) = turn();
    let shared = output_dir(root.path());
    let selected = shared.files_path().join("a");
    let outside = root.path().join("outside");
    fs::write(&outside, b"outside").unwrap();
    fs::hard_link(&outside, &selected).unwrap();
    let freeze = || {
        current.freeze(
            root.path(),
            &schema(),
            &NodeRules::default(),
            Some(&shared),
            None,
        )
    };
    assert!(matches!(
        freeze(),
        Err(StoreError::File(FileError::UnsafeFile))
    ));
    fs::remove_file(&selected).unwrap();
    let renamed = fs::rename(shared.files_path(), shared.path().join("old"));
    #[cfg(windows)]
    assert!(renamed.is_err());
    #[cfg(unix)]
    {
        renamed.unwrap();
        fs::create_dir(shared.files_path()).unwrap();
        fs::write(selected, b"replacement").unwrap();
        assert!(matches!(
            freeze(),
            Err(StoreError::File(FileError::Changed))
        ));
    }
}

#[test]
fn rejects_non_regular_files_links_and_directory_substitution() {
    let (root, output) = turn();
    let files = output.path().join(FILES);
    let path = files.join("a");
    let outside = root.path().join("other");
    fs::write(&outside, b"external").unwrap();
    let freeze = || output.freeze(root.path(), &schema(), &NodeRules::default(), None, None);
    let result_link = root.path().join("result-link");
    fs::hard_link(output.path().join(RESULT), &result_link).unwrap();
    assert!(matches!(
        freeze(),
        Err(StoreError::ResultFile(FileError::UnsafeFile))
    ));
    fs::remove_file(result_link).unwrap();
    fs::hard_link(&outside, &path).unwrap();
    assert!(matches!(
        freeze(),
        Err(StoreError::File(FileError::UnsafeFile))
    ));
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(freeze().is_err());
    fs::remove_dir(&path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::{ffi::OsStrExt, fs::symlink};
        let fifo = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: fifo owns the NUL-terminated path through this call.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        assert!(matches!(
            freeze(),
            Err(StoreError::File(FileError::UnsafeFile))
        ));
        fs::remove_file(&path).unwrap();
        symlink(&outside, &path).unwrap();
        assert!(freeze().is_err());
        fs::rename(&files, output.path().join("old")).unwrap();
        fs::create_dir(&files).unwrap();
        fs::write(&path, b"replacement").unwrap();
        assert!(matches!(
            freeze(),
            Err(StoreError::File(FileError::Changed))
        ));
    }
    #[cfg(windows)]
    {
        // Windows pins both directories without FILE_SHARE_DELETE.
        assert!(fs::rename(&files, output.path().join("old")).is_err());
        match std::os::windows::fs::symlink_file(&outside, &path) {
            Ok(()) => assert!(freeze().is_err()),
            Err(e) if e.raw_os_error() == Some(1314) => eprintln!("symlink privilege unavailable"),
            Err(e) => panic!("{e}"),
        }
    }
}

#[test]
fn during_copy_replacement_is_prevented_or_rejected_even_with_same_bytes() {
    let (_root, output) = turn();
    let path = output.path().join(FILES).join("a");
    fs::write(&path, b"same").unwrap();
    let mut source = Source::open(&output.files, "a").unwrap();
    let mut buffer = [0; 2];
    // Interleave deterministically after reading the first two bytes, not
    // with a sleep or a race against a background writer.
    struct Replace<'a>(Option<&'a Path>);
    impl Write for Replace<'_> {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if let Some(path) = self.0.take() {
                let renamed = fs::rename(path, path.with_extension("old"));
                #[cfg(unix)]
                {
                    renamed.unwrap();
                    fs::write(path, b"same").unwrap();
                }
                #[cfg(windows)]
                {
                    assert!(renamed.is_err());
                    assert!(fs::write(path, b"edit").is_err());
                }
            }
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let copied = source
        .stream(Replace(Some(&path)), &mut buffer)
        .and_then(|digest| source.verify(&output.files, "a", digest, &mut buffer));
    #[cfg(unix)]
    assert_eq!(copied, Err(FileError::Changed));
    #[cfg(windows)]
    copied.unwrap();
}

#[test]
fn hundred_mib_boundary_is_streamed_and_overflows_fail_before_copy() {
    let (root, output) = turn();
    let path = output.path().join(FILES).join("a");
    File::create(&path)
        .unwrap()
        .set_len(MAX_ATTACHMENT_BYTES + 1)
        .unwrap();
    let freeze = || output.freeze(root.path(), &schema(), &NodeRules::default(), None, None);
    assert!(matches!(
        freeze(),
        Err(StoreError::File(FileError::AttachmentLimit { .. }))
    ));
    File::create(&path)
        .unwrap()
        .set_len(MAX_ATTACHMENT_BYTES)
        .unwrap();
    fs::write(output.path().join(FILES).join("b"), b"x").unwrap();
    let result = output.path().join(RESULT);
    fs::write(
        &result,
        br#"{"conclusion":"pass","fields":{"report":{"file":"a"},"other":{"file":"b"}}}"#,
    )
    .unwrap();
    assert!(matches!(
        freeze(),
        Err(StoreError::File(FileError::AttachmentLimit { .. }))
    ));
    fs::write(&result, REPORT).unwrap();
    let start = Instant::now();
    let frozen = freeze().unwrap().expect("result");
    let elapsed = start.elapsed();
    let attachment = &frozen.attachments[0];
    assert_eq!(attachment.bytes, MAX_ATTACHMENT_BYTES);
    let start = Instant::now();
    let mut file = open_verified(root.path(), frozen.id().unwrap(), attachment).unwrap();
    assert_eq!(file.stream_position().unwrap(), 0);
    assert_eq!(file.metadata().unwrap().len(), MAX_ATTACHMENT_BYTES);
    eprintln!(
        "attachment bytes={}, buffer={}, freeze (copy + source recheck + sync)={elapsed:?}, verified open={:?}",
        attachment.bytes,
        BUFFER_BYTES,
        start.elapsed()
    );
}
