use super::*;
use std::time::Instant;

const REPORT: &str = r#"{"conclusion":"pass","fields":{"report":{"file":"a"}}}"#;

fn schema() -> OutputSchema {
    serde_json::from_str(
        r#"[{"key":"report","type":"file","required":true},{"key":"other","type":"file"}]"#,
    )
    .unwrap()
}

fn turn() -> (TempDir, OutputDir) {
    let root = tempfile::tempdir().unwrap();
    let output = OutputDir::create(root.path()).unwrap();
    fs::write(output.path().join(RESULT), REPORT).unwrap();
    (root, output)
}

#[test]
fn turns_are_isolated_and_only_committed_snapshots_survive() {
    let (root, output) = turn();
    let root = root.path();
    let retry = OutputDir::create(root).unwrap();
    assert_ne!(output.path(), retry.path());
    assert!(retry.freeze(root, &schema()).is_err());
    let source = output.path().join(FILES).join("a");
    fs::write(&source, b"one").unwrap();
    fs::create_dir(output.path().join(FILES).join("ignored")).unwrap();
    let rollback = output.freeze(root, &schema()).unwrap();
    let path = rollback.dir.path().to_owned();
    assert!(path.exists());
    drop(rollback);
    assert!(!path.exists());

    let frozen = output.freeze(root, &schema()).unwrap();
    assert_eq!(frozen.result, REPORT.as_bytes());
    assert_eq!(frozen.attachments.len(), 1);
    let attachment = frozen.attachments[0].clone();
    let id = frozen.id().to_owned();
    let snapshot = frozen.dir.path().to_owned();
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
            remove_snapshot(root, invalid),
            Err(FileError::InvalidSnapshot)
        );
    }
    assert!(snapshot.exists());
    remove_snapshot(root, &id).unwrap();
    remove_snapshot(root, &id).unwrap();
    assert!(!snapshot.exists());
    assert!(retry.path().exists());
}

#[test]
fn bounded_result_uses_strict_m0_and_does_not_guess_material_locations() {
    let (root, output) = turn();
    let path = output.path().join(RESULT);
    let freeze = || output.freeze(root.path(), &schema());
    fs::write(&path, br#"{"conclusion":"pass","conclusion":"pass"}"#).unwrap();
    assert!(matches!(
        freeze(),
        Err(FileError::Delivery(DeliveryError::DuplicateKey { .. }))
    ));
    fs::write(&path, br#"{"conclusion":"pass"}"#).unwrap();
    assert!(matches!(
        freeze(),
        Err(FileError::Schema(SchemaError::MissingField { .. }))
    ));
    fs::write(
        output.path().join(FILES).join("a"),
        b"not a registered material",
    )
    .unwrap();
    fs::write(&path, REPORT.replace("\"file\"", "\"material_id\"")).unwrap();
    assert!(matches!(
        freeze(),
        Err(FileError::UnregisteredMaterial { .. })
    ));
    let mut exact =
        br#"{"conclusion":"pass","fields":{"report":"https://example.org/a"}}"#.to_vec();
    exact.resize(MAX_DELIVERY_BYTES, b' ');
    fs::write(&path, &exact).unwrap();
    let frozen = freeze().unwrap();
    assert_eq!(frozen.result, exact);
    assert!(frozen.attachments.is_empty());
    exact.push(b' ');
    fs::write(path, &exact).unwrap();
    assert!(matches!(
        freeze(),
        Err(FileError::Delivery(DeliveryError::TooLarge))
    ));
}

#[test]
fn rejects_non_regular_files_links_and_directory_substitution() {
    let (root, output) = turn();
    let files = output.path().join(FILES);
    let path = files.join("a");
    let outside = root.path().join("other");
    fs::write(&outside, b"external").unwrap();
    let freeze = || output.freeze(root.path(), &schema());
    let result_link = root.path().join("result-link");
    fs::hard_link(output.path().join(RESULT), &result_link).unwrap();
    assert!(matches!(freeze(), Err(FileError::UnsafeFile)));
    fs::remove_file(result_link).unwrap();
    fs::hard_link(&outside, &path).unwrap();
    assert!(matches!(freeze(), Err(FileError::UnsafeFile)));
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
        assert!(matches!(freeze(), Err(FileError::UnsafeFile)));
        fs::remove_file(&path).unwrap();
        symlink(&outside, &path).unwrap();
        assert!(freeze().is_err());
        fs::rename(&files, output.path().join("old")).unwrap();
        fs::create_dir(&files).unwrap();
        fs::write(&path, b"replacement").unwrap();
        assert!(matches!(freeze(), Err(FileError::Changed)));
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
    let freeze = || output.freeze(root.path(), &schema());
    assert!(matches!(freeze(), Err(FileError::AttachmentLimit { .. })));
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
    assert!(matches!(freeze(), Err(FileError::AttachmentLimit { .. })));
    fs::write(&result, REPORT).unwrap();
    let start = Instant::now();
    let frozen = freeze().unwrap();
    let elapsed = start.elapsed();
    let attachment = &frozen.attachments[0];
    assert_eq!(attachment.bytes, MAX_ATTACHMENT_BYTES);
    let start = Instant::now();
    let mut file = open_verified(root.path(), frozen.id(), attachment).unwrap();
    assert_eq!(file.stream_position().unwrap(), 0);
    assert_eq!(file.metadata().unwrap().len(), MAX_ATTACHMENT_BYTES);
    eprintln!(
        "attachment bytes={}, buffer={}, freeze (copy + source recheck + sync)={elapsed:?}, verified open={:?}",
        attachment.bytes,
        BUFFER_BYTES,
        start.elapsed()
    );
}
