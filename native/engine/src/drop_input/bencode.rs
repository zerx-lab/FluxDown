//! Bound the raw structure before deserializing. The shared BT inspector subsequently
//! validates piece layers, file layout and identities against the original bytes.

use std::collections::HashSet;

use super::check_url;

#[derive(Clone, Copy)]
enum Role {
    Root,
    Info,
    Files,
    File,
    Tree,
    Path,
    Component,
    Attributes,
    Tiers,
    Tier,
    Announce,
    Tracker,
    Seeds,
    Seed,
    Other,
}

struct Reader<'a> {
    rest: &'a [u8],
    remaining: usize,
    tree_files: usize,
}

pub(super) fn check(bytes: &[u8]) -> Result<(), &'static str> {
    let mut reader = Reader {
        rest: bytes,
        remaining: 100_000,
        tree_files: 0,
    };
    reader.value(Role::Root, 0)?;
    if !reader.rest.is_empty() {
        return Err("invalid");
    }
    Ok(())
}

impl<'a> Reader<'a> {
    fn node(&mut self) -> Result<(), &'static str> {
        self.remaining = self.remaining.checked_sub(1).ok_or("limit")?;
        Ok(())
    }

    fn consume(&mut self, prefix: u8) -> bool {
        if let Some(rest) = self.rest.strip_prefix(&[prefix]) {
            self.rest = rest;
            return true;
        }
        false
    }

    fn number(&mut self, terminator: u8) -> Result<&'a str, &'static str> {
        let end = self
            .rest
            .iter()
            .position(|&b| b == terminator)
            .ok_or("invalid")?;
        let (digits, tail) = self.rest.split_at(end);
        self.rest = tail.get(1..).ok_or("invalid")?;
        if digits.is_empty()
            || digits.len() > 1 && digits.starts_with(b"0")
            || !digits.iter().all(u8::is_ascii_digit)
        {
            return Err("invalid");
        }
        std::str::from_utf8(digits).map_err(|_| "invalid")
    }

    fn string(&mut self) -> Result<&'a [u8], &'static str> {
        let size = self.number(b':')?.parse::<usize>().map_err(|_| "invalid")?;
        let (value, rest) = self.rest.split_at_checked(size).ok_or("invalid")?;
        self.rest = rest;
        Ok(value)
    }

    fn value(&mut self, role: Role, depth: usize) -> Result<(), &'static str> {
        self.node()?;
        if depth >= 64 && matches!(self.rest.first(), Some(b'd' | b'l')) {
            return Err("limit");
        }
        if self.consume(b'd') {
            if !matches!(
                role,
                Role::Root | Role::Info | Role::File | Role::Tree | Role::Other
            ) {
                return Err("invalid");
            }
            let mut keys = HashSet::new();
            while !self.consume(b'e') {
                self.node()?;
                let key = self.string()?;
                if !keys.insert(key) {
                    return Err("invalid");
                }
                let child = self.field(role, key)?;
                self.value(child, depth + 1)?;
            }
        } else if self.consume(b'l') {
            let child = match role {
                Role::Tiers => Role::Tier,
                Role::Tier => Role::Tracker,
                Role::Seeds => Role::Seed,
                Role::Files => Role::File,
                Role::Path => Role::Component,
                Role::Other => Role::Other,
                _ => return Err("invalid"),
            };
            let mut count = 0;
            while !self.consume(b'e') {
                count += 1;
                if matches!(role, Role::Files) && count > 10_000 {
                    return Err("limit");
                }
                self.value(child, depth + 1)?;
            }
            if matches!(role, Role::Path) && count == 0 {
                return Err("invalid");
            }
        } else if self.consume(b'i') {
            if !matches!(role, Role::Other) {
                return Err("invalid");
            }
            let negative = self.consume(b'-');
            let number = self.number(b'e')?.parse::<i64>().map_err(|_| "invalid")?;
            if negative && number == 0 {
                return Err("invalid");
            }
        } else {
            let bytes = self.string()?;
            match role {
                Role::Component => component(bytes)?,
                Role::Attributes if bytes.contains(&b'l') => return Err("invalid"),
                Role::Announce if bytes.is_empty() => {}
                Role::Announce | Role::Tracker | Role::Seed | Role::Seeds => {
                    let url = std::str::from_utf8(bytes).map_err(|_| "invalid")?;
                    check_url(url, matches!(role, Role::Announce | Role::Tracker))?;
                }
                Role::Attributes | Role::Other => {}
                _ => return Err("invalid"),
            }
        }
        Ok(())
    }

    fn field(&mut self, role: Role, key: &[u8]) -> Result<Role, &'static str> {
        Ok(match (role, key) {
            (Role::Root, b"info") => Role::Info,
            (Role::Root, b"announce") => Role::Announce,
            (Role::Root, b"announce-list") => Role::Tiers,
            (Role::Root, b"url-list" | b"httpseeds") => Role::Seeds,
            (Role::Info, b"name" | b"name.utf-8") => Role::Component,
            (Role::Info, b"files") => Role::Files,
            (Role::Info, b"file tree") => Role::Tree,
            (Role::Tree, b"") => {
                self.tree_files += 1;
                if self.tree_files > 10_000 {
                    return Err("limit");
                }
                Role::File
            }
            (Role::Tree, part) => {
                component(part)?;
                Role::Tree
            }
            (Role::File, b"path" | b"path.utf-8") => Role::Path,
            (Role::Info | Role::File, b"attr") => Role::Attributes,
            (Role::Info | Role::File, b"symlink path" | b"symlink path.utf-8") => {
                return Err("invalid");
            }
            _ => Role::Other,
        })
    }
}

fn component(bytes: &[u8]) -> Result<(), &'static str> {
    if bytes.is_empty()
        || bytes.len() > 255
        || bytes.ends_with(b".")
        || bytes.ends_with(b" ")
        || bytes
            .iter()
            .any(|&b| b.is_ascii_control() || matches!(b, b'/' | b'\\' | b':'))
    {
        return Err("invalid");
    }
    Ok(())
}
