//! 去掉 64 位动态库对某个库的依赖。
//!
//! FFmpeg 7.1.1 的 WebP 库没有按 16 KB 对齐，在 16 KB 页的设备上无法加载，整个 FFmpeg
//! 因此起不来；改对齐需要重新链接。引用它们的只有 libavcodec 的 WebP 编码器，所以把依赖
//! 去掉、把引用的函数改成可缺省：其余功能不受影响，只是不能输出 WebP。

const PT_LOAD: u32 = 1;
const PT_DYNAMIC: u32 = 2;
const DT_NEEDED: u64 = 1;
const DT_STRTAB: u64 = 5;
const DT_SYMTAB: u64 = 6;
/// 值为地址的其他表。符号表没有记录长度，到其后最近的一张表为止。
const TABLES: [u64; 9] = [
    4,           // HASH
    DT_STRTAB,   //
    7,           // RELA
    23,          // JMPREL
    0x6000_0011, // ANDROID_RELA
    0x6fff_fef5, // GNU_HASH
    0x6fff_fff0, // VERSYM
    0x6fff_fffc, // VERDEF
    0x6fff_fffe, // VERNEED
];
const SYMBOL_LEN: usize = 24;
const STB_WEAK: u8 = 2;

struct Segment {
    kind: u32,
    offset: u64,
    address: u64,
    len: u64,
}

fn read<const N: usize>(bytes: &[u8], at: usize) -> Option<[u8; N]> {
    bytes.get(at..at.checked_add(N)?)?.try_into().ok()
}

fn read_u64(bytes: &[u8], at: usize) -> Option<u64> {
    read(bytes, at).map(u64::from_le_bytes)
}

fn segments(bytes: &[u8]) -> Option<Vec<Segment>> {
    let table = usize::try_from(read_u64(bytes, 32)?).ok()?;
    let entry_len = usize::from(u16::from_le_bytes(read(bytes, 54)?));
    let count = usize::from(u16::from_le_bytes(read(bytes, 56)?));
    (0..count)
        .map(|index| {
            let at = table.checked_add(index * entry_len)?;
            Some(Segment {
                kind: u32::from_le_bytes(read(bytes, at)?),
                offset: read_u64(bytes, at + 8)?,
                address: read_u64(bytes, at + 16)?,
                len: read_u64(bytes, at + 32)?,
            })
        })
        .collect()
}

/// 让 `bytes` 不再依赖名字以 `library` 开头的库，并把名字以 `symbol` 开头的外部函数改成
/// 可缺省。返回改动的函数个数；格式不符或没有这样的依赖时为 `None`，此时内容不变。
pub(super) fn detach(bytes: &mut [u8], library: &str, symbol: &str) -> Option<usize> {
    if !bytes.starts_with(b"\x7fELF\x02\x01") {
        return None;
    }
    let segments = segments(bytes)?;
    let locate = |address: u64| {
        let segment = segments.iter().find(|segment| {
            segment.kind == PT_LOAD
                && (segment.address..segment.address.saturating_add(segment.len)).contains(&address)
        })?;
        usize::try_from(address - segment.address + segment.offset).ok()
    };

    let dynamic = segments.iter().find(|segment| segment.kind == PT_DYNAMIC)?;
    let start = usize::try_from(dynamic.offset).ok()?;
    // （值所在位置，标签，值）
    let entries = (0..usize::try_from(dynamic.len).ok()? / 16)
        .map(|index| {
            let at = start.checked_add(index * 16)?;
            Some((at + 8, read_u64(bytes, at)?, read_u64(bytes, at + 8)?))
        })
        .collect::<Option<Vec<_>>>()?;
    let value = |wanted: u64| {
        entries
            .iter()
            .find_map(|(_, tag, value)| (*tag == wanted).then_some(*value))
    };

    let strings = locate(value(DT_STRTAB)?)?;
    let named = |offset: u64, prefix: &str| {
        usize::try_from(offset)
            .ok()
            .and_then(|offset| bytes.get(strings.checked_add(offset)?..))
            .is_some_and(|name| name.starts_with(prefix.as_bytes()))
    };
    let (dropped, kept): (Vec<(usize, u64, u64)>, Vec<_>) = entries
        .iter()
        .copied()
        .filter(|(_, tag, _)| *tag == DT_NEEDED)
        .partition(|(_, _, name)| named(*name, library));
    if dropped.is_empty() {
        return None;
    }
    // 依赖项不能删除，改成重复写一个仍然需要的库。
    let (_, _, replacement) = *kept.first()?;

    let symbols_address = value(DT_SYMTAB)?;
    let end = entries
        .iter()
        .filter(|(_, tag, value)| TABLES.contains(tag) && *value > symbols_address)
        .map(|(_, _, value)| *value)
        .min()?;
    let symbols = locate(symbols_address)?;
    let count = usize::try_from(end - symbols_address).ok()? / SYMBOL_LEN;
    let mut optional = Vec::new();
    for index in 0..count {
        let at = symbols.checked_add(index * SYMBOL_LEN)?;
        let name = u32::from_le_bytes(read(bytes, at)?);
        let [info] = read(bytes, at + 4)?;
        let section = u16::from_le_bytes(read(bytes, at + 6)?);
        if section == 0 && named(name.into(), symbol) {
            optional.push((at + 4, STB_WEAK << 4 | info & 0x0f));
        }
    }

    let names: Vec<usize> = dropped.iter().map(|(at, _, _)| *at).collect();
    for at in names {
        bytes
            .get_mut(at..at + 8)?
            .copy_from_slice(&replacement.to_le_bytes());
    }
    for (at, info) in &optional {
        *bytes.get_mut(*at)? = *info;
    }
    Some(optional.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    const STRINGS: &[u8] = b"\0libc.so\0libwebp.so\0WebPEncode\0WebPOwn\0memcpy\0";
    const SYMBOLS_AT: usize = 0x100;
    const STRINGS_AT: usize = 0x200;
    const DYNAMIC_AT: usize = 0x300;

    fn offset_of(name: &str) -> usize {
        STRINGS
            .windows(name.len())
            .position(|window| window == name.as_bytes())
            .unwrap_or_default()
    }

    fn put(bytes: &mut [u8], at: usize, value: &[u8]) {
        bytes[at..at + value.len()].copy_from_slice(value);
    }

    /// 依赖 `needed`，引用 `WebPEncode` 与 `memcpy`，自己定义 `WebPOwn`。
    fn library(needed: &[&str]) -> Vec<u8> {
        let mut bytes = vec![0; 0x400];
        put(&mut bytes, 0, b"\x7fELF\x02\x01");
        put(&mut bytes, 32, &64_u64.to_le_bytes());
        put(&mut bytes, 54, &56_u16.to_le_bytes());
        put(&mut bytes, 56, &2_u16.to_le_bytes());
        let mut dynamic: Vec<(u64, usize)> = needed
            .iter()
            .map(|name| (DT_NEEDED, offset_of(name)))
            .collect();
        dynamic.extend([(DT_SYMTAB, SYMBOLS_AT), (DT_STRTAB, STRINGS_AT), (0, 0)]);
        for (index, (kind, at, len)) in [
            (PT_LOAD, 0, bytes.len()),
            (PT_DYNAMIC, DYNAMIC_AT, dynamic.len() * 16),
        ]
        .into_iter()
        .enumerate()
        {
            let header = 64 + index * 56;
            put(&mut bytes, header, &kind.to_le_bytes());
            put(&mut bytes, header + 8, &(at as u64).to_le_bytes());
            put(&mut bytes, header + 16, &(at as u64).to_le_bytes());
            put(&mut bytes, header + 32, &(len as u64).to_le_bytes());
        }
        for (index, (name, section)) in [("WebPEncode", 0_u16), ("WebPOwn", 7), ("memcpy", 0)]
            .into_iter()
            .enumerate()
        {
            let at = SYMBOLS_AT + (index + 1) * SYMBOL_LEN;
            put(&mut bytes, at, &(offset_of(name) as u32).to_le_bytes());
            put(&mut bytes, at + 4, &[0x12]);
            put(&mut bytes, at + 6, &section.to_le_bytes());
        }
        put(&mut bytes, STRINGS_AT, STRINGS);
        for (index, (tag, value)) in dynamic.into_iter().enumerate() {
            put(&mut bytes, DYNAMIC_AT + index * 16, &tag.to_le_bytes());
            put(
                &mut bytes,
                DYNAMIC_AT + index * 16 + 8,
                &(value as u64).to_le_bytes(),
            );
        }
        bytes
    }

    #[test]
    fn dropped_library_leaves_only_its_imports_optional() {
        let mut bytes = library(&["libwebp.so", "libc.so"]);
        assert_eq!(detach(&mut bytes, "libwebp", "WebP"), Some(1));
        let libc = Some(offset_of("libc.so") as u64);
        assert_eq!(read_u64(&bytes, DYNAMIC_AT + 8), libc);
        assert_eq!(read_u64(&bytes, DYNAMIC_AT + 24), libc);
        let info = |index: usize| bytes[SYMBOLS_AT + index * SYMBOL_LEN + 4];
        assert_eq!([info(1), info(2), info(3)], [0x22, 0x12, 0x12]);
    }

    #[test]
    fn other_files_are_left_alone() {
        let unrelated = library(&["libc.so"]);
        let mut truncated = library(&["libwebp.so", "libc.so"]);
        truncated.truncate(DYNAMIC_AT + 8);
        for original in [unrelated, truncated, b"not a library".to_vec(), Vec::new()] {
            let mut bytes = original.clone();
            assert_eq!(detach(&mut bytes, "libwebp", "WebP"), None);
            assert_eq!(bytes, original);
        }
    }
}
