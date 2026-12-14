#[path = "../../third_party/nix/src/sys/pwritev_compat.rs"]
mod compat;

use std::borrow::Cow;
use std::fs::{File, OpenOptions};
use std::io::{IoSlice, Seek, SeekFrom};
use std::os::unix::fs::FileExt;

#[test]
fn ordered_gather_across_empty_slices() -> std::io::Result<()> {
    for mask in 0..32 {
        let data = [b"01", b"23", b"45", b"67", b"89"];
        let slices: Vec<_> = data
            .iter()
            .enumerate()
            .map(|(i, bytes)| {
                IoSlice::new(if mask & (1 << i) == 0 {
                    &[]
                } else {
                    &bytes[..]
                })
            })
            .collect();
        let result = compat::contiguous(&slices)?;
        let expected: Vec<_> = (0..10)
            .filter(|i| mask & (1 << (i / 2)) != 0)
            .map(|i| b'0' + i)
            .collect();
        assert_eq!(result.as_ref(), expected);
        assert_eq!(matches!(result, Cow::Borrowed(_)), expected.len() <= 2);
    }
    Ok(())
}

#[test]
fn positional_write_preserves_cursor_and_large_offset() -> std::io::Result<()> {
    let path = std::env::temp_dir().join(format!("fluxdown-write-{}", std::process::id()));
    let mut file = OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .open(&path)?;
    let readonly = File::open(&path)?;
    std::fs::remove_file(path)?;
    file.seek(SeekFrom::Start(11))?;
    let parts = [IoSlice::new(b"A"), IoSlice::new(b"BCD")];
    let data = compat::contiguous(&parts)?;
    let offset = (1_u64 << 32) + 9;
    assert_eq!(file.write_at(&data, offset)?, 4);
    assert_eq!(file.stream_position()?, 11);
    let mut actual = [0; 5];
    file.read_exact_at(&mut actual, offset - 1)?;
    assert_eq!(&actual, b"\0ABCD");
    assert!(readonly.write_at(&data, offset).is_err());
    Ok(())
}
