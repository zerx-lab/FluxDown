//! Container framing, independent of the HTTP chunking and checkpoint cadence.
use bytes::{Buf, Bytes, BytesMut};

use super::DownloadError;

const MAX_HEADER: usize = 65_536;
const MAX_TAG: usize = 16_777_216;
const TAG_HEADER: usize = 11;
const BACK_POINTER: usize = 4;
const TAG_OVERHEAD: usize = TAG_HEADER + BACK_POINTER;

// DataOffset excludes PreviousTagSize0; the tag limit includes both framing fields.
fn header_bytes(offset: usize) -> Option<usize> {
    if offset < 9 {
        return None;
    }
    if offset > MAX_HEADER {
        return None;
    }
    Some(offset + BACK_POINTER)
}

fn tag_bytes(payload: usize) -> Option<usize> {
    let total = payload.saturating_add(TAG_OVERHEAD);
    if total > MAX_TAG { None } else { Some(total) }
}

// None rejects the packet, Some(false) installs configuration, Some(true) emits audio.
fn aac_sample(configured: bool, packet: u8, bytes: usize) -> Option<bool> {
    if packet == 0 && bytes >= 2 {
        Some(false)
    } else if packet == 1 && configured && bytes > 0 {
        Some(true)
    } else {
        None
    }
}

fn avc_sample(kind: u8, bytes: usize) -> bool {
    // Parameter sets, SEI, access unit delimiters and bare NAL headers are not frames.
    kind > 0 && kind <= 5 && bytes > 1
}

fn invalid(reason: &str) -> DownloadError {
    DownloadError::Other(format!("invalid HTTP-FLV stream: {reason}"))
}

#[derive(Default)]
pub(super) struct Parser {
    // Uncommitted original bytes. Only [..complete] may ever reach the writer.
    data: BytesMut,
    complete: usize,
    flags: Option<u8>,
    codecs: Codecs,
    has_sample: bool,
}

impl Parser {
    pub(super) fn ready(&self) -> &[u8] {
        &self.data[..self.complete]
    }

    pub(super) fn committed(&mut self) {
        self.data.advance(self.complete);
        self.complete = 0;
    }

    pub(super) fn finish(&self) -> Result<(), DownloadError> {
        if self.flags.is_none() || self.data.len() != self.complete {
            return Err(invalid("truncated header or tag"));
        }
        Ok(())
    }

    fn fill(&mut self, input: &mut Bytes, size: usize) -> bool {
        let missing = (self.complete + size).saturating_sub(self.data.len());
        let take = missing.min(input.len());
        self.data.extend_from_slice(&input[..take]);
        input.advance(take);
        take == missing
    }

    /// Stop at a completed tag, so a later bad tag in the same HTTP chunk
    /// cannot invalidate an earlier complete prefix. Never emit just init data.
    pub(super) fn advance(&mut self, input: &mut Bytes) -> Result<bool, DownloadError> {
        if self.flags.is_none() {
            if !self.fill(input, 9) {
                return Ok(false);
            }
            let flags = self.data[4];
            if &self.data[..4] != b"FLV\x01" || flags == 0 || flags & !5 != 0 {
                return Err(invalid("signature, version or flags"));
            }
            let offset = (&self.data[5..9]).get_u32() as usize;
            let required = header_bytes(offset).ok_or_else(|| invalid("DataOffset"))?;
            if !self.fill(input, required) {
                return Ok(false);
            }
            if self.data[offset..] != [0; 4] {
                return Err(invalid("PreviousTagSize0"));
            }
            self.flags = Some(flags);
            self.complete = self.data.len();
        }
        while !input.is_empty() {
            if !self.fill(input, TAG_HEADER) {
                return Ok(false);
            }
            let header = &self.data[self.complete..];
            let kind = header[0];
            let flags = self.flags.unwrap_or_default();
            match kind {
                8 if flags & 4 != 0 => {}
                9 if flags & 1 != 0 => {}
                18 => {}
                _ => return Err(invalid("unsupported, filtered or undeclared tag")),
            }
            if header[8..11] != [0; 3] {
                return Err(invalid("StreamID"));
            }
            let required = tag_bytes((&header[1..4]).get_uint(3) as usize)
                .ok_or_else(|| invalid("tag exceeds 16 MiB"))?;
            if !self.fill(input, required) {
                return Ok(false);
            }
            let size = required - BACK_POINTER;
            let tag = &self.data[self.complete..];
            if (&tag[size..]).get_u32() as usize != size {
                return Err(invalid("PreviousTagSize"));
            }
            let payload = &tag[TAG_HEADER..size];
            self.has_sample |= match kind {
                8 => self.codecs.audio(payload)?,
                9 => self.codecs.video(payload)?,
                _ => false,
            };
            self.complete = self.data.len();
            if self.has_sample {
                return Ok(true);
            }
            // A metadata-only stream must not accumulate unbounded init data.
            if self.complete > MAX_HEADER + MAX_TAG {
                return Err(invalid("no media in initial tags"));
            }
        }
        Ok(false)
    }
}

#[derive(Default)]
struct Codecs {
    aac: bool,
    nalu_size: Option<usize>,
}

impl Codecs {
    fn audio(&mut self, payload: &[u8]) -> Result<bool, DownloadError> {
        let Some((&format, data)) = payload.split_first() else {
            return Err(invalid("empty audio tag"));
        };
        match (format >> 4, data) {
            (2 | 14, [_, ..]) => {
                check_mp3_frames(data, format >> 4 == 14)?;
                Ok(true)
            }
            (10, [packet, body @ ..]) => {
                let sample = aac_sample(self.aac, *packet, body.len())
                    .ok_or_else(|| invalid("unsupported or incomplete audio packet"))?;
                self.aac = true;
                Ok(sample)
            }
            _ => Err(invalid("unsupported or incomplete audio packet")),
        }
    }

    fn video(&mut self, payload: &[u8]) -> Result<bool, DownloadError> {
        let [frame, packet, _, _, _, data @ ..] = payload else {
            return Err(invalid("incomplete video packet"));
        };
        if frame & 15 != 7 || !(1..=4).contains(&(frame >> 4)) {
            return Err(invalid("unsupported video codec or frame type"));
        }
        match packet {
            0 => {
                self.nalu_size = Some(avc_config(data)?);
                Ok(false)
            }
            1 if !data.is_empty() => {
                let width = self
                    .nalu_size
                    .ok_or_else(|| invalid("missing AVC configuration"))?;
                let mut rest = data;
                let mut sample = false;
                while !rest.is_empty() {
                    if rest.len() < width {
                        return Err(invalid("partial AVC length"));
                    }
                    let len = rest.get_uint(width) as usize;
                    if len == 0 || len > rest.len() || rest[0] & 0x80 != 0 {
                        return Err(invalid("invalid AVC NAL unit"));
                    }
                    sample |= avc_sample(rest[0] & 31, len);
                    rest = &rest[len..];
                }
                Ok(sample)
            }
            2 if data.is_empty() => {
                self.nalu_size = None;
                Ok(false)
            }
            _ => Err(invalid("unsupported or empty AVC packet")),
        }
    }
}

// Each FLV MP3 tag carries whole Layer III frames. MPEG-2/2.5 uses half
// as many samples per frame as MPEG-1 and a different bitrate table.
fn check_mp3_frames(mut data: &[u8], require_8khz: bool) -> Result<(), DownloadError> {
    const MPEG1: [usize; 14] = [
        32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
    ];
    const MPEG2: [usize; 14] = [8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];

    while !data.is_empty() {
        let [0xff, flags, rate, mode, ..] = data else {
            return Err(invalid("missing MP3 frame header"));
        };
        // Sync, Layer III, valid emphasis. Free bitrate has no declared length.
        if flags & 0xe6 != 0xe2 || mode & 3 == 2 {
            return Err(invalid("invalid MP3 frame header"));
        }
        let (table, scale, divisor) = match (flags >> 3) & 3 {
            3 => (&MPEG1, 144_000, 1),
            2 => (&MPEG2, 72_000, 2),
            0 => (&MPEG2, 72_000, 4),
            _ => return Err(invalid("reserved MP3 version")),
        };
        let bitrate = usize::from(rate >> 4);
        if !(1..=14).contains(&bitrate) {
            return Err(invalid("unsupported MP3 bitrate"));
        }
        let hz = match (rate >> 2) & 3 {
            0 => 44_100,
            1 => 48_000,
            2 => 32_000,
            _ => return Err(invalid("reserved MP3 sample rate")),
        } / divisor;
        if require_8khz && hz != 8_000 {
            return Err(invalid("expected MP3 8 kHz"));
        }
        let bytes = scale * table[bitrate - 1] / hz + usize::from((rate >> 1) & 1);
        data = data
            .get(bytes..)
            .ok_or_else(|| invalid("truncated MP3 frame"))?;
    }
    Ok(())
}

fn avc_config(data: &[u8]) -> Result<usize, DownloadError> {
    let [1, _, _, _, length, count, mut_rest @ ..] = data else {
        return Err(invalid("incomplete AVC configuration"));
    };
    let width = usize::from(length & 3) + 1;
    if width == 3 {
        return Err(invalid("reserved AVC length field"));
    }
    let mut rest = mut_rest;
    let mut sets = count & 31;
    for kind in [7, 8] {
        if kind == 8 {
            let Some((&pps, tail)) = rest.split_first() else {
                return Err(invalid("missing AVC PPS"));
            };
            sets = pps;
            rest = tail;
        }
        if sets == 0 {
            return Err(invalid("empty AVC parameter sets"));
        }
        for _ in 0..sets {
            if rest.len() < 2 {
                return Err(invalid("partial AVC parameter length"));
            }
            let len = rest.get_u16() as usize;
            if len == 0 || len > rest.len() || rest[0] & 31 != kind {
                return Err(invalid("invalid AVC parameter set"));
            }
            rest = &rest[len..];
        }
    }
    Ok(width)
}
