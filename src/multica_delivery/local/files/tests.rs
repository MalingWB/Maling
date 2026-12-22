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
    OutputDir::create(&Registry::open(root).unwrap(), None).unwrap()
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
    let registry = Registry::open(root).unwrap();
    let key = b"task";
    let output = OutputDir::create(&registry, Some(key.to_vec())).unwrap();
    fs::write(output.path().join(RESULT), REPORT).unwrap();
    let retry = OutputDir::create(&registry, None).unwrap();
    assert_ne!(output.path(), retry.path());
    assert!(retry.freeze(root, &schema(), None).unwrap().is_none());
    assert!(matches!(
        output.freeze(root, &schema(), None),
        Err(StoreError::File(FileError::Io(io::ErrorKind::NotFound)))
    ));
    let source = output.path().join(FILES).join("a");
    fs::write(&source, b"one").unwrap();
    fs::create_dir(output.path().join(FILES).join("ignored")).unwrap();
    let rollback = output
        .freeze(root, &schema(), None)
        .unwrap()
        .expect("result");
    let path = rollback.dir.as_ref().unwrap().path().to_owned();
    assert!(path.exists());
    drop(rollback);
    assert!(!path.exists());

    let frozen = output
        .freeze(root, &schema(), None)
        .unwrap()
        .expect("result");
    assert_eq!(frozen.result, REPORT.as_bytes());
    assert_eq!(frozen.attachments.len(), 1);
    let attachment = frozen.attachments[0].clone();
    let id = frozen.id().unwrap().to_owned();
    let snapshot = frozen.dir.as_ref().unwrap().path().to_owned();
    {
        let mut db = registry.connection().unwrap();
        let tx = db.transaction().unwrap();
        frozen.transfer(&tx, key, attachment.bytes).unwrap();
        tx.commit().unwrap();
    }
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
            remove_registered(root, invalid, false, false),
            Err(FileError::InvalidSnapshot)
        );
    }
    assert!(snapshot.exists());
    remove_registered(root, &id, false, false).unwrap();
    remove_registered(root, &id, false, false).unwrap();
    assert!(!snapshot.exists());
    assert!(retry.path().exists());
}

#[test]
fn bounded_result_uses_strict_m0_and_does_not_guess_material_locations() {
    let (root, output) = turn();
    let path = output.path().join(RESULT);
    let freeze = || output.freeze(root.path(), &schema(), None);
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
    fs::write(
        output.path().join(FILES).join("a"),
        b"not a registered material",
    )
    .unwrap();
    fs::write(&path, REPORT.replace("\"file\"", "\"material_id\"")).unwrap();
    assert!(matches!(
        freeze(),
        Err(StoreError::File(FileError::UnregisteredMaterial { .. }))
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
fn materials_require_a_bounded_strict_manifest_and_distinct_safe_files() {
    let (root, output) = turn();
    let manifest = output.path().join(MATERIALS);
    let freeze = || output.freeze_materials(root.path(), &Default::default());
    fs::write(output.path().join("files/a"), b"one").unwrap();
    assert!(freeze().is_err()); // result.json never serves as a materials manifest.
    for invalid in [
        r#"{}"#,
        r#"[["a"]]"#,
        r#"{"files":[]}"#,
        r#"{"files":["a","a"]}"#,
        r#"{"files":["a"],"id":"agent-issued"}"#,
        r#"{"files":["a"],"files":["a"]}"#,
        r#"{"files":[{"file":"a"}]}"#,
        r#"{"files":["../a"]}"#,
        r#"{"files":["NUL.txt"]}"#,
        r#"{"files":["a:stream"]}"#,
        r#"{"files":["a"]} {}"#,
    ] {
        fs::write(&manifest, invalid).unwrap();
        assert!(
            matches!(freeze(), Err(StoreError::File(FileError::InvalidMaterials))),
            "{invalid}"
        );
    }
    let names: Vec<_> = (0..MAX_LOCAL_ATTACHMENTS)
        .map(|i| format!("a{i}"))
        .collect();
    for name in &names {
        fs::write(output.path().join(FILES).join(name), b"x").unwrap();
    }
    let mut exact = serde_json::json!({"files":names}).to_string().into_bytes();
    exact.resize(MAX_MATERIALS_BYTES, b' ');
    fs::write(&manifest, &exact).unwrap();
    assert_eq!(freeze().unwrap().attachments.len(), MAX_LOCAL_ATTACHMENTS);
    exact.push(b' ');
    fs::write(&manifest, exact).unwrap();
    assert!(matches!(
        freeze(),
        Err(StoreError::File(FileError::InvalidMaterials))
    ));
    let mut over = names;
    over.push("a".to_string());
    fs::write(&manifest, serde_json::json!({"files":over}).to_string()).unwrap();
    assert!(matches!(
        freeze(),
        Err(StoreError::File(FileError::InvalidMaterials))
    ));
}

#[test]
fn materials_pin_the_manifest_and_files_and_bound_their_combined_bytes() {
    let (root, output) = turn();
    let manifest = output.path().join(MATERIALS);
    let first = output.path().join("files/a");
    let second = output.path().join("files/b");
    fs::write(&manifest, br#"{"files":["a","b"]}"#).unwrap();
    fs::write(&first, b"one").unwrap();
    let freeze = || output.freeze_materials(root.path(), &Default::default());
    assert!(freeze().is_err());
    fs::hard_link(&manifest, &second).unwrap();
    assert!(matches!(
        freeze(),
        Err(StoreError::File(FileError::UnsafeFile))
    ));
    fs::remove_file(&second).unwrap();
    fs::hard_link(output.path().join(RESULT), &second).unwrap();
    assert!(matches!(
        freeze(),
        Err(StoreError::File(FileError::UnsafeFile))
    ));
    fs::remove_file(&second).unwrap();
    File::create(second)
        .unwrap()
        .set_len(MAX_ATTACHMENT_BYTES)
        .unwrap();
    assert!(matches!(
        freeze(),
        Err(StoreError::File(FileError::AttachmentLimit { .. }))
    ));
}

#[test]
fn failed_copy_returns_both_material_limits_without_releasing_other_reservations() {
    let (root, output) = turn();
    let budget = Arc::new(MaterialBudget::default());
    let held = budget
        .reserve(MAX_LOCAL_ATTACHMENTS - 1, MAX_ATTACHMENT_BYTES - 3)
        .unwrap();
    fs::write(output.path().join(MATERIALS), br#"{"files":["a"]}"#).unwrap();
    fs::write(output.path().join("files/a"), b"abc").unwrap();
    // Force the post-copy digest check to fail after the remaining space was reserved.
    let failed = output.freeze_files(
        root.path(),
        (MATERIALS, Source::open(&output.turn, MATERIALS).unwrap()),
        MAX_MATERIALS_BYTES,
        FileError::InvalidMaterials,
        Some(&budget),
        |_| {
            Ok(vec![Input {
                field: "a".into(),
                name: "a".into(),
                source: Source::open(&output.files, "a")?,
                material_digest: Some([0; 32]),
            }])
        },
    );
    assert!(matches!(
        failed,
        Err(StoreError::File(FileError::InvalidSnapshot))
    ));
    let set = output.freeze_materials(root.path(), &budget).unwrap();
    assert!(matches!(
        budget.reserve(1, 0),
        Err(FileError::MaterialCapacity)
    ));
    drop((held, set));
    budget
        .reserve(MAX_LOCAL_ATTACHMENTS, MAX_ATTACHMENT_BYTES)
        .unwrap();
}

#[test]
fn final_freeze_preflights_mixed_inputs_before_reading_selected_materials() {
    let (root, producer) = turn();
    fs::write(producer.path().join(MATERIALS), br#"{"files":["a"]}"#).unwrap();
    fs::write(producer.path().join("files/a"), b"one").unwrap();
    let set = producer
        .freeze_materials(root.path(), &Default::default())
        .unwrap();
    let id = &set.attachments[0].field;
    // Same length but wrong bytes. An early material read would fail before the combined limit.
    let blob = set.dir.as_ref().unwrap().path().join(blob_name(id));
    fs::write(&blob, b"two").unwrap();
    let output = output_dir(root.path());
    let other = output.path().join("files/b");
    File::create(&other)
        .unwrap()
        .set_len(MAX_ATTACHMENT_BYTES)
        .unwrap();
    let result = output.path().join(RESULT);
    let freeze = || {
        output.freeze(
            root.path(),
            &schema(),
            Some((set.id().unwrap(), &set.attachments[0])),
        )
    };
    fs::write(
        &result,
        serde_json::json!({"conclusion":"pass", "fields":{
            "other":{"material_id":id}, "report":{"file":"b"}
        }})
        .to_string(),
    )
    .unwrap();
    assert!(matches!(
        freeze(),
        Err(StoreError::File(FileError::AttachmentLimit { .. }))
    ));
    fs::write(&other, b"small").unwrap();
    assert!(matches!(
        freeze(),
        Err(StoreError::File(FileError::InvalidSnapshot))
    ));
    fs::write(&blob, b"different length").unwrap();
    assert!(matches!(
        freeze(),
        Err(StoreError::File(FileError::InvalidSnapshot))
    ));
    // Unselected materials cannot block the final draft, even if later removed.
    fs::remove_file(blob).unwrap();
    fs::write(
        &result,
        br#"{"conclusion":"pass","fields":{"report":{"file":"b"}}}"#,
    )
    .unwrap();
    assert_eq!(freeze().unwrap().expect("result").attachments.len(), 1);
    let mut fields = serde_json::json!({"report":{"file":"b"}});
    for i in 0..MAX_LOCAL_ATTACHMENTS {
        fields[format!("field{i}")] = serde_json::json!({"material_id":id});
    }
    fs::write(
        &result,
        serde_json::json!({"conclusion":"pass", "fields":fields}).to_string(),
    )
    .unwrap();
    assert!(matches!(
        freeze(),
        Err(StoreError::File(FileError::Delivery(
            DeliveryError::TooManyLocalAttachments
        )))
    ));
}

#[test]
fn rejects_non_regular_files_links_and_directory_substitution() {
    let (root, output) = turn();
    let files = output.path().join(FILES);
    let path = files.join("a");
    let outside = root.path().join("other");
    fs::write(&outside, b"external").unwrap();
    let freeze = || output.freeze(root.path(), &schema(), None);
    let result_link = root.path().join("result-link");
    fs::hard_link(output.path().join(RESULT), &result_link).unwrap();
    assert!(matches!(
        freeze(),
        Err(StoreError::File(FileError::UnsafeFile))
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
    let freeze = || output.freeze(root.path(), &schema(), None);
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
