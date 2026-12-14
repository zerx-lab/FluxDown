// Catalina lacks pwritev. Use one positional write so a short write or an error is
// visible to the caller and concurrent writers cannot interleave the buffers.
use std::io::IoSlice;

pub(super) fn contiguous<'a>(
    iov: &'a [IoSlice<'_>],
) -> std::io::Result<std::borrow::Cow<'a, [u8]>> {
    use std::borrow::Cow;
    use std::io::{Error, ErrorKind};

    let mut nonempty = iov.iter().filter(|buf| !buf.is_empty());
    let Some(first) = nonempty.next() else {
        return Ok(Cow::Borrowed(&[]));
    };
    if nonempty.next().is_none() {
        return Ok(Cow::Borrowed(first));
    }
    let size = iov
        .iter()
        .try_fold(0usize, |sum, buf| {
            sum.checked_add(buf.len())
                .filter(|&n| n <= isize::MAX as usize)
        })
        .ok_or(ErrorKind::InvalidInput)?;
    let mut joined = Vec::new();
    joined
        .try_reserve_exact(size)
        .map_err(|_| Error::from(ErrorKind::OutOfMemory))?;
    for buf in iov {
        joined.extend_from_slice(buf);
    }
    Ok(Cow::Owned(joined))
}
