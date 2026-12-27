//! The input directory of one execution: fresh, private, bounded, and gone with
//! the execution that it belonged to.

use std::io::{self, Read};

use uuid::Uuid;

use super::*;
use crate::multica_delivery::{MAX_INPUT_FILE_BYTES, MAX_INPUT_FILES};

/// A stream of zero bytes that never allocates the body it stands for.
struct Zeros(u64);

impl Read for Zeros {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = (buf.len() as u64).min(self.0) as usize;
        buf[..n].fill(0);
        self.0 -= n as u64;
        Ok(n)
    }
}

/// Every execution gets a fresh directory under the private root. Dropping it
/// removes it, like a turn directory; an invalid claim gets none.
#[test]
fn inputs_directory_is_fresh_private_and_goes_away_with_its_execution() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let dir = store.begin_inputs(&task).unwrap();
    let path = dir.path().to_path_buf();
    assert!(path.is_dir());
    assert_eq!(path.parent(), Some(store.root.as_path()));
    let name = path.file_name().unwrap().to_str().unwrap();
    assert!(
        name.strip_prefix("inputs-")
            .is_some_and(|id| Uuid::parse_str(id).is_ok())
    );
    let other = store.begin_inputs(&task).unwrap();
    assert_ne!(other.path(), path);
    drop(dir);
    assert!(!path.exists());
    assert!(other.path().is_dir());
    let directories: Vec<_> = fs::read_dir(&store.root)
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.file_type().unwrap().is_dir())
        .collect();
    assert_eq!(directories.len(), 1);
    let mut invalid = task.clone();
    invalid.flow_round = 0;
    assert!(matches!(
        store.begin_inputs(&invalid),
        Err(StoreError::InvalidClaim)
    ));
}

/// A file is streamed once under a portable name. A size the server named is
/// checked when the stream ends; a file never exceeds its limit, however long the
/// stream is, and neither does the count.
#[test]
fn inputs_are_streamed_once_within_their_limits_and_checked_against_the_named_size() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let dir = store.begin_inputs(&task).unwrap();
    let body = vec![7u8; 1 << 20];
    dir.write("spec.md", Some(1 << 20), &mut body.as_slice())
        .unwrap();
    assert_eq!(fs::read(dir.path().join("spec.md")).unwrap(), body);
    // A size the server named is checked once the stream ends.
    assert_eq!(
        dir.write("short.txt", Some(5), &mut b"abc".as_slice()),
        Err(InputsError::Unavailable)
    );
    assert_eq!(
        dir.write("long.txt", Some(1), &mut b"abc".as_slice()),
        Err(InputsError::TooLarge)
    );
    dir.write("exact.txt", Some(3), &mut b"abc".as_slice())
        .unwrap();
    dir.write("unnamed.txt", None, &mut b"abc".as_slice())
        .unwrap();
    assert_eq!(fs::read(dir.path().join("exact.txt")).unwrap(), b"abc");
    // A name is one portable component, and a file is written once, never replaced.
    for bad in ["", ".", "..", "a/b", "a\\b", "C:x", "CON", "x."] {
        assert_eq!(
            dir.write(bad, None, &mut b"x".as_slice()),
            Err(InputsError::UnsafeName),
            "{bad:?}"
        );
    }
    assert_eq!(
        dir.write("spec.md", None, &mut b"again".as_slice()),
        Err(InputsError::Unavailable)
    );
    assert_eq!(fs::read(dir.path().join("spec.md")).unwrap(), body);
    // One file never exceeds its limit, however long the stream is.
    assert_eq!(
        dir.write("big.bin", None, &mut Zeros(MAX_INPUT_FILE_BYTES + 1)),
        Err(InputsError::TooLarge)
    );

    // So does the count.
    let dir = store.begin_inputs(&task).unwrap();
    for index in 0..MAX_INPUT_FILES {
        dir.write(&format!("input-{index}.md"), None, &mut b"x".as_slice())
            .unwrap();
    }
    assert_eq!(
        dir.write("one-too-many.md", None, &mut b"x".as_slice()),
        Err(InputsError::TooLarge)
    );
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), MAX_INPUT_FILES);
}

/// One code for every failure of the inputs; the reason names which one it was.
#[test]
fn input_errors_carry_one_code_and_a_reason() {
    for (error, reason) in [
        (InputsError::NotLoaded, "not_loaded"),
        (InputsError::Unavailable, "unavailable"),
        (InputsError::TooLarge, "too_large"),
        (InputsError::UnsafeName, "unsafe_name"),
    ] {
        assert_eq!(error.reason(), reason);
        assert_eq!(error.to_string(), "multica.inputs-unavailable");
    }
}
