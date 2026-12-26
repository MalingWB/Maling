use super::*;
use crate::acp::events::{append_raw_frame, append_raw_frames};
use camino::Utf8Path;

mod fixtures;
mod repair;
use fixtures::{digest, sample_patch, timeline_digests, write_raw_sample, write_timeline_sample};

fn append(path: &Utf8Path, bytes: &[u8]) {
    std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(bytes)
        .unwrap();
}

/// Build an old checkpoint followed by complete updates and an independent
/// damage region. Only the record counts and watermarks model the incident.
fn damaged_timeline(path: &Utf8Path, payload: usize, zero_bytes: usize) -> Vec<u8> {
    let mut file = std::io::BufWriter::new(std::fs::File::create(path).unwrap());
    let content = "a".repeat(payload);
    for n in 1..=510 {
        serde_json::to_writer(&mut file, &sample_patch(n, &content)).unwrap();
        file.write_all(b"\n").unwrap();
        if n == 271 {
            file.flush().unwrap();
            let checkpoint = read_indexed_runtime_restore(path).unwrap();
            assert_eq!(checkpoint.covered_revision, 5_331);
            assert_eq!(checkpoint.index_locator_count, 48);
        }
    }
    file.flush().unwrap();
    drop(file);
    let prefix = std::fs::read(path).unwrap();
    append(path, &vec![0; zero_bytes]);
    prefix
}

#[test]
fn acp_maintenance_timeline_keeps_verified_tail_read_only_until_confirmation() {
    let dir = tempdir().unwrap();
    let path = Utf8Path::from_path(dir.path())
        .unwrap()
        .join("acp.timeline.jsonl");
    let prefix = damaged_timeline(&path, 4_096, 48_501);
    let damaged = std::fs::read(&path).unwrap();
    let checkpoint = std::fs::read(timeline_index_path(&path)).unwrap();
    let page = read_indexed_timeline_page(&path, None, None, None, 1).unwrap();
    let diagnostic = page.diagnostic.unwrap();
    assert_eq!(
        (diagnostic.offset, diagnostic.count),
        (prefix.len() as u64, 1)
    );
    assert_eq!(page.covered_revision, 11_317);
    assert_eq!(
        read_indexed_runtime_restore(&path).unwrap_err().to_string(),
        "acp.timeline-record-corrupt"
    );
    assert!(std::fs::read(&path).unwrap() == damaged);
    assert!(std::fs::read(timeline_index_path(&path)).unwrap() == checkpoint);
}

#[test]
fn acp_maintenance_raw_append_and_roll_must_preserve_corrupt_evidence() {
    for batch in [false, true] {
        let dir = tempdir().unwrap();
        let path = Utf8Path::from_path(dir.path())
            .unwrap()
            .join("acp.raw.jsonl");
        let frame = json!({"jsonrpc":"2.0","method":"session/update"});
        append_raw_frame(&path, "in", frame.clone(), 4096, 2048).unwrap();
        append(&path, &[0; 46_630]);
        let before = std::fs::read(&path).unwrap();
        let outcome = if batch {
            append_raw_frames(&path, "in", &[frame.clone(), frame], 8, 4)
        } else {
            append_raw_frame(&path, "in", frame, 4096, 2048)
        };
        let after = std::fs::read(&path).unwrap();
        assert!(
            after == before,
            "Raw evidence changed from {} to {} bytes, batch={batch}",
            before.len(),
            after.len()
        );
        assert!(outcome.is_err());
    }
}

#[test]
fn acp_maintenance_prevents_uncoordinated_whole_timeline_replacement() {
    let dir = tempdir().unwrap();
    let path = Utf8Path::from_path(dir.path())
        .unwrap()
        .join("acp.timeline.jsonl");
    let _ = damaged_timeline(&path, 32, 512);
    let before = std::fs::read(&path).unwrap();
    let other = std::fs::File::create(dir.path().join("acp.maintenance.lock")).unwrap();
    fs2::FileExt::try_lock_exclusive(&other).unwrap();
    let outcome = crate::acp::events::write_timeline_items(&path, &[event("new", 1, "new")]);
    assert!(
        std::fs::read(&path).unwrap() == before,
        "a writer replaced the journal during maintenance"
    );
    assert!(outcome.is_err());
}

#[test]
fn acp_maintenance_lease_excludes_existing_and_new_writers_but_allows_history() {
    use crate::acp::branches::{
        branch_timeline_path, initialize_standalone_agent_timeline_storage,
        migrate_legacy_agent_timeline, migrate_legacy_events_timeline,
    };
    use crate::acp::ownership::AttemptLease;

    let dir = tempdir().unwrap();
    let root = Utf8Path::from_path(dir.path()).unwrap();
    let path = root.join("acp.timeline.jsonl");
    let raw = root.join("acp.raw.jsonl");
    let branch = branch_timeline_path(root, "agent-0123456789abcdef0123456789abcdef");
    let mut store = TimelineStore::open(path.clone(), Default::default()).unwrap();
    store.upsert(1, &event("one", 1, "first")).unwrap();
    store.force_checkpoint().unwrap();
    store.upsert(2, &event("two", 2, "second")).unwrap();
    let before = timeline_digests(&path);
    let lease = AttemptLease::try_maintenance(root).unwrap();
    let third = event("three", 3, "third");
    assert!(TimelineStore::open(path.clone(), Default::default()).is_err());
    assert!(TimelineStore::open(branch.clone(), Default::default()).is_err());
    assert!(store.upsert(3, &third).is_err());
    assert!(store.upsert_batch(&[(3, third.clone())]).is_err());
    assert!(store.force_checkpoint().is_err());
    assert!(store.compact_if_needed().is_err());
    assert!(
        settle_timeline_item_status(&path, "one", None, "processing", "cancelled", "3Z".into())
            .is_err()
    );
    assert!(settle_latest_processing_retry_prompt(&path, None, "3Z".into()).is_err());
    assert!(migrate_legacy_events_timeline(root).is_err());
    assert!(migrate_legacy_agent_timeline(root).is_err());
    assert!(initialize_standalone_agent_timeline_storage(root).is_err());
    assert!(append_raw_frame(&raw, "in", json!({}), 4096, 2048).is_err());
    assert!(!raw.exists() && !branch.exists());
    assert_eq!(
        read_indexed_timeline_page(&path, None, None, None, 1)
            .unwrap()
            .covered_revision,
        2
    );
    assert_eq!(
        read_indexed_timeline_item(&path, "two")
            .unwrap()
            .unwrap()
            .revision,
        2
    );
    assert_eq!(
        read_indexed_runtime_restore(&path)
            .unwrap()
            .covered_revision,
        2
    );
    assert_eq!(timeline_digests(&path), before);
    let other = tempdir().unwrap();
    let other_path = Utf8Path::from_path(other.path())
        .unwrap()
        .join("acp.timeline.jsonl");
    TimelineStore::open(other_path, Default::default())
        .unwrap()
        .upsert(3, &third)
        .unwrap();
    drop(lease);
    store.upsert(3, &third).unwrap();
    assert_eq!(store.read_item("three").unwrap().unwrap().seq, 3);
}

#[test]
fn acp_maintenance_raw_refuses_complete_bad_rows_and_preserves_fragment_semantics() {
    use crate::acp::timeline::maintenance::verify_raw_tail_unlocked;
    let dir = tempdir().unwrap();
    let path = Utf8Path::from_path(dir.path())
        .unwrap()
        .join("acp.raw.jsonl");
    append_raw_frame(
        &path,
        "in",
        json!({"params":"x".repeat(64 * 1024)}),
        1 << 20,
        4096,
    )
    .unwrap();
    let mut bytes = std::fs::read(&path).unwrap();
    for suffix in [b"\0\0\n".as_slice(), b"{\"unknown\":1}\n", b"x\0\n", b"\0{"] {
        std::fs::write(&path, &bytes).unwrap();
        append(&path, suffix);
        let before = digest(&path);
        assert!(append_raw_frame(&path, "in", json!({}), 8, 4).is_err());
        assert_eq!(digest(&path), before);
    }
    assert_eq!(bytes.pop(), Some(b'\n'));
    std::fs::write(&path, &bytes).unwrap();
    verify_raw_tail_unlocked(&path).unwrap();
    append(&path, b"\n{\"frame\":");
    verify_raw_tail_unlocked(&path).unwrap();
}

#[test]
fn acp_maintenance_rejects_whole_replacement_of_a_damaged_journal() {
    let dir = tempdir().unwrap();
    let path = Utf8Path::from_path(dir.path())
        .unwrap()
        .join("acp.timeline.jsonl");
    damaged_timeline(&path, 32, 512);
    let before = timeline_digests(&path);
    let result = crate::acp::events::write_timeline_items(&path, &[event("replacement", 1, "new")]);
    assert_eq!(
        timeline_digests(&path),
        before,
        "an ordinary rewrite erased historical evidence"
    );
    assert!(result.is_err());
}

#[test]
fn acp_maintenance_roll_does_not_delete_malformed_interior_raw_frames() {
    let dir = tempdir().unwrap();
    let path = Utf8Path::from_path(dir.path())
        .unwrap()
        .join("acp.raw.jsonl");
    let update = json!({"method":"session/update","params":{"body":"x"}});
    append_raw_frame(&path, "inbound", update.clone(), 4096, 2048).unwrap();
    let valid = std::fs::read(&path).unwrap();
    for bad in [
        b"\0\n".as_slice(),
        b"{broken}\n",
        b"{\"direction\":\"inbound\"}\n",
    ] {
        std::fs::write(&path, [&valid[..], bad, &valid[..]].concat()).unwrap();
        let original = digest(&path);
        let outcome = append_raw_frames(&path, "inbound", &[update.clone(), update.clone()], 8, 4);
        assert_eq!(
            original,
            digest(&path),
            "rolling removed malformed frame: {bad:?}"
        );
        assert!(outcome.is_err(), "accepted malformed frame: {bad:?}");
    }
    std::fs::write(&path, [&valid[..], &valid[..]].concat()).unwrap();
    append_raw_frame(&path, "inbound", update, 8, (valid.len() + 1) as u64).unwrap();
    let retained = std::fs::read_to_string(&path).unwrap();
    assert_eq!(retained.lines().count(), 1);
    assert!(retained.contains("session/update"));
}

#[test]
fn acp_maintenance_rejects_raw_roll_with_mixed_tail_damage() {
    let dir = tempdir().unwrap();
    let path = Utf8Path::from_path(dir.path())
        .unwrap()
        .join("acp.raw.jsonl");
    let frame = json!({"jsonrpc":"2.0","method":"session/update"});
    append_raw_frame(&path, "inbound", frame.clone(), 4096, 2048).unwrap();
    append(&path, b"\0\0x\0");
    let before = digest(&path);
    let result = append_raw_frames(&path, "inbound", &[frame.clone(), frame], 8, 4);
    assert_eq!(
        digest(&path),
        before,
        "Raw tail was silently removed before rolling"
    );
    assert!(result.is_err());
}

#[test]
fn acp_maintenance_readable_controls_do_not_publish_damaged_tails() {
    for suffix in [
        b"\0\0!\0".as_slice(),
        b"\0\0\n",
        b"{\"unknown\":1}\n\0",
        b"\0\nrow\n",
    ] {
        let dir = tempdir().unwrap();
        let path = Utf8Path::from_path(dir.path())
            .unwrap()
            .join("acp.timeline.jsonl");
        damaged_timeline(&path, 64, 0);
        let boundary = std::fs::metadata(&path).unwrap().len();
        append(&path, suffix);
        let before = timeline_digests(&path);
        let page = read_indexed_timeline_page(&path, None, None, None, 1).unwrap();
        assert_eq!(page.diagnostic.unwrap().offset, boundary);
        assert_eq!(
            read_indexed_runtime_restore(&path).unwrap_err().to_string(),
            "acp.timeline-record-corrupt"
        );
        assert_eq!(timeline_digests(&path), before);
    }
}

#[test]
fn acp_maintenance_synthetic_files_have_independent_boundaries_and_watermarks() {
    use std::io::{BufRead, BufReader};
    let dir = tempdir().unwrap();
    let root = Utf8Path::from_path(dir.path()).unwrap();
    let path = root.join("acp.timeline.jsonl");
    let raw = root.join("acp.raw.jsonl");
    write_timeline_sample(&path, 2_349_303, 48_501);
    write_raw_sample(&raw, 1_876_592, 46_630);
    let index: Value = crate::storage::read_json(&timeline_index_path(&path)).unwrap();
    assert_eq!(index["coveredOffset"], 712_349);
    assert_eq!(index["coveredRevision"], 5_331);
    assert_eq!(index["eventCount"], 271);
    assert_eq!(index["itemLocators"].as_object().unwrap().len(), 48);
    let before = timeline_digests(&path);
    let raw_before = digest(&raw);
    let page = read_indexed_timeline_page(&path, None, None, None, 1).unwrap();
    assert_eq!(page.covered_revision, 11_317);
    assert_eq!(page.diagnostic.unwrap().offset, 2_300_802);
    for (source, records, offset, bad) in [
        (&path, 510, 2_300_802, 48_501),
        (&raw, 5_878, 1_829_962, 46_630),
    ] {
        let mut reader = BufReader::new(std::fs::File::open(source).unwrap());
        let mut line = Vec::new();
        let mut bytes = 0;
        for _ in 0..records {
            line.clear();
            bytes += reader.read_until(b'\n', &mut line).unwrap();
            assert_eq!(line.last(), Some(&b'\n'));
            if source == &raw {
                let frame: crate::acp::events::AcpRawFrame = serde_json::from_slice(&line).unwrap();
                assert_eq!(frame.direction, "inbound");
            } else {
                let _: AcpTimelinePatch = serde_json::from_slice(&line).unwrap();
            }
        }
        assert_eq!(bytes, offset);
        line.clear();
        assert_eq!(reader.read_until(b'\n', &mut line).unwrap(), bad);
        assert!(line.iter().all(|b| *b == 0));
        assert!(reader.fill_buf().unwrap().is_empty());
    }
    assert_eq!(timeline_digests(&path), before);
    assert_eq!(digest(&raw), raw_before);
}

#[test]
#[ignore = "release benchmark for growing verified history and zero tails"]
fn acp_maintenance_release_page_benchmark() {
    for total_bytes in [2_349_303, 8 << 20, 64 << 20] {
        for good_bytes in [2_300_802, total_bytes - 48_501] {
            let dir = tempdir().unwrap();
            let path = Utf8Path::from_path(dir.path())
                .unwrap()
                .join("acp.timeline.jsonl");
            write_timeline_sample(&path, total_bytes, total_bytes - good_bytes);
            let before = timeline_digests(&path);
            let mut page_us = vec![];
            for _ in 0..20 {
                let start = Instant::now();
                let page = read_indexed_timeline_page(&path, None, None, None, 1).unwrap();
                page_us.push(start.elapsed().as_micros());
                assert_eq!(page.covered_revision, 11_317);
                assert_eq!(page.diagnostic.unwrap().offset, good_bytes);
            }
            assert_eq!(timeline_digests(&path), before);
            let first = page_us[0];
            page_us.sort_unstable();
            eprintln!(
                "bytes={total_bytes} valid_bytes={good_bytes} first_us={first} p95_us={}",
                page_us[18]
            );
            if total_bytes == 2_349_303 {
                break;
            }
        }
    }
}

#[test]
#[ignore = "release benchmark of Raw append guard overhead"]
fn acp_maintenance_release_raw_append_benchmark() {
    for batch in [1, 16] {
        let dir = tempdir().unwrap();
        let path = Utf8Path::from_path(dir.path())
            .unwrap()
            .join("acp.raw.jsonl");
        let frames = vec![
            json!({"jsonrpc":"2.0", "method":"session/update","params":{"content":"x".repeat(256)}});
            batch
        ];
        let mut times = Vec::new();
        for _ in 0..256 {
            let start = Instant::now();
            append_raw_frames(&path, "inbound", &frames, 8 << 20, 4 << 20).unwrap();
            times.push(start.elapsed().as_micros());
        }
        let records = std::fs::read(&path)
            .unwrap()
            .into_iter()
            .filter(|c| *c == b'\n')
            .count();
        assert_eq!(records, batch * 256);
        times.sort_unstable();
        eprintln!(
            "raw_batch={batch} records={records} p50_us={} p95_us={}",
            times[127], times[243]
        );
    }
}

#[test]
#[ignore = "release benchmark for explicit ACP recovery and checkpoint durability"]
fn acp_maintenance_release_benchmark() {
    fn p95_us(samples: &mut [u128]) -> u128 {
        samples.sort_unstable();
        samples[(samples.len() * 95).div_ceil(100) - 1]
    }
    for size in [2_349_303, 8 << 20, 64 << 20] {
        let dir = tempdir().unwrap();
        let path = Utf8Path::from_path(dir.path())
            .unwrap()
            .join("acp.timeline.jsonl");
        let prefix = damaged_timeline(&path, 4096, 0);
        assert!(prefix.len() < size);
        let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_len(size as u64).unwrap();
        file.sync_all().unwrap();
        drop(file);
        let mut elapsed = Vec::new();
        for _ in 0..20 {
            let now = Instant::now();
            let page = read_indexed_timeline_page(&path, None, None, None, 1).unwrap();
            elapsed.push(now.elapsed().as_micros());
            assert_eq!(page.diagnostic.unwrap().offset, prefix.len() as u64);
            assert_eq!(page.covered_revision, 11_317);
        }
        let first = elapsed[0];
        eprintln!(
            "damaged_bytes={size} prefix={} first_page_us={first} p95_page_us={}",
            prefix.len(),
            p95_us(&mut elapsed)
        );
    }
    for sync in [false, true] {
        let dir = tempdir().unwrap();
        let path = Utf8Path::from_path(dir.path())
            .unwrap()
            .join("acp.timeline.jsonl");
        let mut store = TimelineStore::open(path.clone(), Default::default()).unwrap();
        let mut batches = Vec::new();
        let mut checkpoints = Vec::new();
        let mut sync_count = 0;
        for i in 0..128 {
            let updates = (0..16)
                .map(|n| {
                    let seq = i * 16 + n + 1;
                    (
                        seq,
                        event(&format!("item-{n}"), seq, &format!("body-{seq}")),
                    )
                })
                .collect::<Vec<_>>();
            let now = Instant::now();
            store.upsert_batch(&updates).unwrap();
            batches.push(now.elapsed().as_micros());
            if (i + 1) % 4 == 0 {
                let now = Instant::now();
                if sync {
                    std::fs::OpenOptions::new()
                        .write(true)
                        .open(&path)
                        .unwrap()
                        .sync_data()
                        .unwrap();
                    sync_count += 1;
                }
                store.force_checkpoint().unwrap();
                checkpoints.push(now.elapsed().as_micros());
            }
        }
        eprintln!(
            "frames=2048 sync_count={sync_count} batch_p95_us={} checkpoint_p95_us={}",
            p95_us(&mut batches),
            p95_us(&mut checkpoints)
        );
    }
}
