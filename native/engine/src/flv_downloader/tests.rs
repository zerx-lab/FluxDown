use bytes::Bytes;

use super::parser::Parser;

#[cfg(unix)]
mod http;

const HEADER: &[u8] = b"FLV\x01\x05\0\0\0\x09\0\0\0\0";
const AAC_CONFIG: &[u8] = &[0xaf, 0, 0x12, 0x10];
const AVC_CONFIG: &[u8] = &[
    0x17, 0, 0, 0, 0, 1, 66, 0, 30, 0xff, 0xe1, 0, 2, 0x67, 1, 1, 0, 2, 0x68, 1,
];

fn tag(kind: u8, data: &[u8]) -> Vec<u8> {
    let mut tag = vec![kind];
    tag.extend_from_slice(&(data.len() as u32).to_be_bytes()[1..]);
    tag.extend_from_slice(&[0; 7]);
    tag.extend_from_slice(data);
    tag.extend_from_slice(&(tag.len() as u32).to_be_bytes());
    tag
}

fn stream() -> Vec<u8> {
    [HEADER, &tag(8, AAC_CONFIG), &tag(8, &[0xaf, 1, 1, 2, 3])].concat()
}

fn parse(chunks: &[&[u8]]) -> Result<Vec<u8>, super::DownloadError> {
    let mut parser = Parser::default();
    let mut output = Vec::new();
    for chunk in chunks {
        let mut bytes = Bytes::copy_from_slice(chunk);
        while parser.advance(&mut bytes)? {
            output.extend_from_slice(parser.ready());
            parser.committed();
        }
    }
    parser.finish()?;
    Ok(output)
}

#[test]
fn every_split_preserves_extension_metadata_and_configured_media() {
    let mut body = HEADER.to_vec();
    body[8] = 12;
    body.splice(9..9, [0x11, 0x22, 0x33]);
    body.extend(tag(18, &[1, 2]));
    body.extend(tag(8, AAC_CONFIG));
    body.extend(tag(9, AVC_CONFIG));
    body.extend(tag(9, &[0x17, 1, 0, 0, 0, 0, 0, 0, 2, 0x65, 1]));
    body.extend(tag(8, &[0xaf, 1, 1]));
    body.extend(tag(9, &[0x17, 2, 0, 0, 0]));
    for split in 0..=body.len() {
        assert_eq!(parse(&[&body[..split], &body[split..]]).unwrap(), body);
    }
    assert_eq!(parse(&body.chunks(1).collect::<Vec<_>>()).unwrap(), body);
}

#[test]
fn headers_metadata_configuration_and_non_picture_nalus_are_not_samples() {
    let mut body = HEADER.to_vec();
    body.extend(tag(18, &[1]));
    body.extend(tag(8, AAC_CONFIG));
    body.extend(tag(9, AVC_CONFIG));
    body.extend(tag(9, &[0x17, 1, 0, 0, 0, 0, 0, 0, 2, 0x06, 1]));
    assert!(parse(&[&body]).unwrap().is_empty());
    for bad in [
        tag(8, &[0xaf, 0, 0x12]),
        tag(8, &[0xaf, 2, 1]),
        tag(8, &[0xaf, 1]),
        tag(9, &[0x17, 1, 0, 0, 0]),
        tag(9, &[0x17, 1, 0, 0, 0, 0, 0, 0, 3, 0x65, 1]),
    ] {
        assert!(parse(&[&body, &bad]).is_err());
    }
}

#[test]
fn framing_limits_include_only_the_required_back_pointers() {
    let mut body = HEADER[..9].to_vec();
    body[5..9].copy_from_slice(&65_536_u32.to_be_bytes());
    body.resize(65_536 + 4, 0);
    body.extend_from_slice(&stream()[HEADER.len()..]);
    assert_eq!(parse(&[&body[..65_536], &body[65_536..]]).unwrap(), body);
    body[5..9].copy_from_slice(&65_537_u32.to_be_bytes());
    assert!(parse(&[&body]).is_err());

    // No large allocation: the header alone distinguishes "wait" from "reject".
    for (payload, allowed) in [(16_777_201_u32, true), (16_777_202, false)] {
        let mut header = tag(18, &[]);
        header[1..4].copy_from_slice(&payload.to_be_bytes()[1..]);
        let mut parser = Parser::default();
        let mut input = Bytes::from([HEADER, &header[..11]].concat());
        let result = parser.advance(&mut input);
        if allowed {
            assert!(!result.unwrap());
            assert!(parser.finish().is_err());
        } else {
            assert!(result.is_err());
        }
    }
}

#[test]
fn avc_requires_picture_data_and_new_configuration_after_end_of_sequence() {
    let config = tag(9, AVC_CONFIG);
    let bare = tag(9, &[0x17, 1, 0, 0, 0, 0, 0, 0, 1, 0x65]);
    let end = tag(9, &[0x17, 2, 0, 0, 0]);
    let sample = tag(9, &[0x17, 1, 0, 0, 0, 0, 0, 0, 2, 0x61, 1]);
    let prefix = [HEADER, &config, &bare, &end].concat();
    assert!(parse(&[&prefix]).unwrap().is_empty());
    assert!(parse(&[&prefix, &sample]).is_err());
    let restored = [&prefix[..], &config, &sample].concat();
    assert_eq!(parse(&[&restored]).unwrap(), restored);
}

#[test]
fn truncated_next_tag_never_enters_the_admitted_prefix() {
    let prefix = stream();
    let tail = tag(8, &[0xaf, 1, 3, 4]);
    for cut in 1..tail.len() {
        let mut input = Bytes::from([&prefix[..], &tail[..cut]].concat());
        let mut parser = Parser::default();
        assert!(parser.advance(&mut input).unwrap());
        assert!(!parser.advance(&mut input).unwrap());
        assert!(parser.finish().is_err());
        assert_eq!(parser.ready(), prefix);
        parser.committed();
        assert!(parser.finish().is_err());
        assert!(parser.ready().is_empty());
    }
}

#[test]
fn mp3_requires_complete_layer_three_frames_including_padding() {
    for (format, flags, rate, len) in [
        (0x2f, 0xfb, 0x90, 417), // MPEG-1, 128 kbps, 44.1 kHz
        (0x2f, 0xfb, 0x92, 418), // same frame with padding
        (0x2f, 0xf3, 0x80, 208), // MPEG-2, 64 kbps, 22.05 kHz
        (0xef, 0xe3, 0x48, 288), // MPEG-2.5, 32 kbps, 8 kHz
    ] {
        let mut payload = vec![format, 0xff, flags, rate, 0];
        payload.resize(1 + len, 0);
        payload.extend_from_within(1..);
        let valid = [HEADER, &tag(8, &payload)].concat();
        assert_eq!(parse(&[&valid]).unwrap(), valid);
        payload.truncate(payload.len() - 1);
        assert!(parse(&[HEADER, &tag(8, &payload)]).is_err());
    }
    for (format, flags, rate) in [
        (0x2f, 0xf9, 0x90), // not Layer III
        (0x2f, 0xeb, 0x90), // reserved version
        (0x2f, 0xfb, 0x9c), // reserved frequency
        (0x2f, 0xfb, 0xf0), // reserved bitrate
        (0x2f, 0xfb, 0x00), // free bitrate
        (0xef, 0xfb, 0x90), // not 8 kHz
    ] {
        let mut payload = vec![format, 0xff, flags, rate, 0];
        payload.resize(418, 0);
        assert!(parse(&[HEADER, &tag(8, &payload)]).is_err());
    }
}

#[test]
fn corrupt_container_and_unconfigured_media_fail_closed() {
    let valid = stream();
    for (index, value) in [
        (0, b'X'),
        (3, 2),
        (4, 1),
        (4, 0x85),
        (8, 8),
        (6, 2),
        (12, 1),
        (13, 0x28),
        (13, 7),
        (21, 1),
        (valid.len() - 1, 1),
    ] {
        let mut bad = valid.clone();
        bad[index] = value;
        assert!(parse(&[&bad]).is_err(), "index {index}");
    }
    let config_end = HEADER.len() + tag(8, AAC_CONFIG).len();
    for len in 0..valid.len() {
        if len != HEADER.len() && len != config_end {
            assert!(parse(&[&valid[..len]]).is_err(), "truncated at {len}");
        }
    }
    for bad in [
        tag(8, &[]),
        tag(8, &[0x2f]),
        tag(8, &[0x2f, 0]),
        tag(8, &[0xaf, 1, 2]),
        tag(8, &[0x71, 1]),
        tag(9, &[0x17, 1, 0, 0, 0, 1]),
        tag(9, &[0x1c, 1, 0, 0, 0, 1]),
    ] {
        assert!(parse(&[HEADER, &bad]).is_err());
    }
    let mut oversized = valid;
    oversized[14..17].fill(0xff);
    let mut parser = Parser::default();
    assert!(parser.advance(&mut Bytes::from(oversized)).is_err());
}
