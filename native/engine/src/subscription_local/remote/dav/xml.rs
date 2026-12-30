//! Consume only DAV properties in successful propstats. Never interpret extension
//! elements by local name, nor a failed property as an empty successful value.
use quick_xml::{events::Event, name::ResolveResult, reader::NsReader};

use super::{DavResult, INVALID, LIMIT, MAX_ENTRIES, MAX_URL};

#[derive(Default)]
pub(super) struct Resource {
    pub href: String,
    pub collection: bool,
    pub size: Option<String>,
    pub modified: Option<String>,
    pub etag: Option<String>,
}

/// 有些服务（WsgiDAV）返回的 ETag 不带引号；这种值不能放进条件请求，当作没有，
/// 改用修改时间区分版本。
fn valid_etag(tag: &str) -> bool {
    tag.strip_prefix("W/")
        .unwrap_or(tag)
        .strip_prefix('"')
        .and_then(|tag| tag.strip_suffix('"'))
        .is_some_and(|inner| inner.bytes().all(|b| b.is_ascii_graphic() && b != b'"'))
}

#[derive(Default)]
struct Properties {
    collection: Option<bool>,
    size: Option<String>,
    modified: Option<String>,
    etag: Option<String>,
}

fn set<T>(slot: &mut Option<T>, value: T) -> DavResult<()> {
    if slot.replace(value).is_some() {
        return Err(INVALID);
    }
    Ok(())
}

impl Properties {
    fn merge(&mut self, other: Self) -> DavResult<()> {
        if let Some(value) = other.collection {
            set(&mut self.collection, value)?;
        }
        if let Some(value) = other.size {
            set(&mut self.size, value)?;
        }
        if let Some(value) = other.modified {
            set(&mut self.modified, value)?;
        }
        if let Some(value) = other.etag {
            set(&mut self.etag, value)?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Node {
    Multi,
    Response,
    Href,
    Propstat,
    Status,
    Prop,
    Type,
    Collection,
    Size,
    Modified,
    Etag,
    Extension,
}

impl Node {
    fn scalar(self) -> bool {
        matches!(
            self,
            Self::Href | Self::Status | Self::Size | Self::Modified | Self::Etag
        )
    }
}

fn append(parent: Option<&Node>, text: &mut String, value: &str) -> DavResult<()> {
    if parent.is_some_and(|node| node.scalar()) {
        if text.len() + value.len() > MAX_URL {
            return Err(LIMIT);
        }
        text.push_str(value);
    } else if parent != Some(&Node::Extension) && !value.trim_ascii().is_empty() {
        return Err(INVALID);
    }
    Ok(())
}

pub(super) fn parse(bytes: &[u8]) -> DavResult<Vec<Resource>> {
    use Node::*;
    let mut reader = NsReader::from_reader(bytes);
    reader.config_mut().expand_empty_elements = true;
    let mut stack = Vec::new();
    let mut complete = false;
    let mut results = Vec::new();
    let mut href = None;
    let mut status = None;
    let mut props = Properties::default();
    let mut pending = Properties::default();
    let mut text = String::new();
    loop {
        let (ns, event) = reader.read_resolved_event().map_err(|_| INVALID)?;
        match event {
            Event::Start(tag) => {
                if stack.len() >= 16 || tag.len() > 8192 {
                    return Err(LIMIT);
                }
                let local = tag.local_name();
                let name = match ns {
                    ResolveResult::Bound(ns) if ns.as_ref() == b"DAV:" => local.as_ref(),
                    ResolveResult::Unknown(_) => return Err(INVALID),
                    _ => b"".as_slice(),
                };
                let node = match (stack.last().copied(), name) {
                    (None, b"multistatus") if !complete => Multi,
                    (None, _) => return Err(INVALID),
                    (Some(Multi), b"response") => Response,
                    (Some(Response), b"href") => Href,
                    (Some(Response), b"propstat") => Propstat,
                    (Some(Response), b"status") => return Err(INVALID),
                    (Some(Propstat), b"status") => Status,
                    (Some(Propstat), b"prop") => Prop,
                    (Some(Prop), b"resourcetype") => {
                        set(&mut pending.collection, false)?;
                        Type
                    }
                    (Some(Type), b"collection") => {
                        pending.collection = Some(true);
                        Collection
                    }
                    (Some(Type | Collection), _) => return Err(INVALID),
                    (Some(Prop), b"getcontentlength") => Size,
                    (Some(Prop), b"getlastmodified") => Modified,
                    (Some(Prop), b"getetag") => Etag,
                    (Some(node), _) if node.scalar() => return Err(INVALID),
                    _ => Extension,
                };
                stack.push(node);
            }
            Event::End(_) => match stack.pop().ok_or(INVALID)? {
                Multi => complete = true,
                Response => {
                    if results.len() > MAX_ENTRIES {
                        return Err(LIMIT);
                    }
                    let values = std::mem::take(&mut props);
                    results.push(Resource {
                        href: href.take().ok_or(INVALID)?,
                        collection: values.collection.ok_or(INVALID)?,
                        size: values.size,
                        modified: values.modified,
                        etag: values.etag.filter(|tag| valid_etag(tag)),
                    });
                }
                Href => set(&mut href, std::mem::take(&mut text))?,
                Status => {
                    let mut fields = text.split_ascii_whitespace();
                    if !matches!(fields.next(), Some("HTTP/1.0" | "HTTP/1.1" | "HTTP/2")) {
                        return Err(INVALID);
                    }
                    let code = fields.next().ok_or(INVALID)?;
                    if code.len() != 3 || !code.bytes().all(|b| b.is_ascii_digit()) {
                        return Err(INVALID);
                    }
                    set(&mut status, code == "200")?;
                    text.clear();
                }
                Propstat => {
                    let values = std::mem::take(&mut pending);
                    if status.take().ok_or(INVALID)? {
                        props.merge(values)?;
                    }
                }
                Size => set(&mut pending.size, std::mem::take(&mut text))?,
                Modified => set(&mut pending.modified, std::mem::take(&mut text))?,
                Etag => set(&mut pending.etag, std::mem::take(&mut text))?,
                Prop | Type | Collection | Extension => {}
            },
            Event::Text(value) => append(
                stack.last(),
                &mut text,
                &value.decode().map_err(|_| INVALID)?,
            )?,
            Event::CData(value) => append(
                stack.last(),
                &mut text,
                &value.decode().map_err(|_| INVALID)?,
            )?,
            Event::GeneralRef(value) => {
                let mut buf = [0; 4];
                let reference: &[u8] = &value;
                let decoded: &str = match reference {
                    b"amp" => "&",
                    b"gt" => ">",
                    b"lt" => "<",
                    b"apos" => "'",
                    b"quot" => "\"",
                    _ => value
                        .resolve_char_ref()
                        .map_err(|_| INVALID)?
                        .ok_or(INVALID)?
                        .encode_utf8(&mut buf),
                };
                append(stack.last(), &mut text, decoded)?;
            }
            Event::Decl(_) if stack.is_empty() && !complete => {}
            Event::Comment(_) => {}
            Event::Eof if complete && stack.is_empty() => return Ok(results),
            _ => return Err(INVALID),
        }
    }
}
