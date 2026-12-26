use super::*;
use std::fs::File;
use std::io::BufWriter;

pub(super) fn digest(path: &Utf8Path) -> blake3::Hash {
    let mut file = File::open(path).unwrap();
    let mut hasher = blake3::Hasher::new();
    std::io::copy(&mut file, &mut hasher).unwrap();
    hasher.finalize()
}

pub(super) fn timeline_digests(path: &Utf8Path) -> (blake3::Hash, blake3::Hash) {
    (digest(path), digest(&timeline_index_path(path)))
}

pub(super) mod incident {
    use crate as gold_band;
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/acp_incident.rs"
    ));
}

pub(super) use incident::sample_patch;
use incident::{append_zeros, write_rows, write_timeline_sample_with};

pub(super) fn write_timeline_sample(path: &Utf8Path, total_bytes: u64, zero_bytes: u64) {
    write_timeline_sample_with(path, total_bytes, zero_bytes, sample_patch);
}

pub(super) fn write_raw_sample(path: &Utf8Path, total_bytes: u64, zero_bytes: u64) {
    let mut writer = BufWriter::new(File::create(path).unwrap());
    write_rows(
        &mut writer,
        5_878,
        total_bytes - zero_bytes,
        |n, content| {
            json!({
                "timestamp": format!("{n}Z"),
                "direction": "inbound",
                "frame": {"jsonrpc": "2.0", "method": "session/update", "params": {"content": content}}
            })
        },
    );
    append_zeros(writer, total_bytes, zero_bytes);
}
