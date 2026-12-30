use super::{parse, sha256_hex};

#[test]
fn mixed_text_preserves_physical_lines_and_exact_http_identity() {
    let url = "HTTPS://Example.org:443/a%20b?part=1&part=2#part";
    let input = format!("\u{feff}\r\n{url}\r\nGET / HTTP/1.0\n\nhttps://example.org/a");
    let lines = parse(input.into_bytes(), false).unwrap();
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0].line, 2);
    let first = lines[0].item.as_ref().unwrap();
    assert_eq!(first.url, url);
    assert_eq!(first.key, sha256_hex(url.as_bytes()));
    assert!(!first.bt);
    assert!(first.secondary_key.is_none());
    assert_eq!(lines[1].line, 3);
    assert!(matches!(lines[1].item, Err("invalid")));
    assert_eq!(lines[2].line, 5);
    assert_ne!(first.key, lines[2].item.as_ref().unwrap().key);
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn rejects_credentials_commands_and_parser_rewrites() {
    for raw in [
        "https://u:p@host/a",
        "https://@host/a",
        "http://host/?a=1&%54o%4Ben=s",
        "https://host/?x=1;X-Amz-Signature=s",
        "https://host/?api_key=s",
        "https://host/?password=p",
        "https://host/?Authorization=s",
        "https://host/?Cookie=s",
    ] {
        assert!(
            matches!(super::parse_line(raw), Err("credentials")),
            "{raw}"
        );
    }
    for raw in [
        "https:///host/path",
        "https:host",
        "https:foo://host",
        "https://host\\@other/",
        "https://host/%5cfile",
        "http://host/%0D%0AHeader:x",
        "http://host/%g0",
        "https://host/a\tb",
        "file:///tmp/f",
        "https://host/ --header=abc",
        "https://host/ https://other/",
        "curl http://host/",
        "Cookie: a=b",
    ] {
        assert!(matches!(super::parse_line(raw), Err("invalid")), "{raw}");
    }
}

#[test]
fn limits_do_not_truncate_or_turn_bad_text_into_valid_requests() {
    for bytes in [vec![], vec![0xff], b"\r\n".to_vec()] {
        assert!(matches!(parse(bytes, false), Err("invalid")));
    }
    assert!(matches!(
        parse(vec![0; 256 * 1024 + 1], false),
        Err("limit")
    ));
    assert!(matches!(
        parse(vec![0; 4 * 1024 * 1024 + 1], true),
        Err("limit")
    ));
    let rows = "https://host/\n\n".repeat(256);
    assert_eq!(parse(rows.as_bytes().to_vec(), false).unwrap().len(), 256);
    assert!(matches!(
        parse(format!("{rows}x").into_bytes(), false),
        Err("limit")
    ));
    let max = format!("https://host/{}", "x".repeat(8192 - "https://host/".len()));
    let lines = parse(format!("{max}x\n{max}").into_bytes(), false).unwrap();
    assert!(matches!(lines[0].item, Err("limit")));
    assert_eq!(lines[1].item.as_ref().unwrap().url, max);
}

#[cfg(not(feature = "bt"))]
#[test]
fn disabled_bt_does_not_reject_adjacent_http() {
    assert!(matches!(parse(vec![1], true), Err("bt_disabled")));
    let lines = parse(b"magnet:?xt=urn:btih:bad\nhttp://host/".to_vec(), false).unwrap();
    assert!(matches!(lines[0].item, Err("bt_disabled")));
    assert!(!lines[1].item.as_ref().unwrap().bt);
}

#[cfg(feature = "bt")]
mod bt {
    use super::{parse, sha256_hex};
    use crate::drop_input::{bencode, parse_line};
    use sha1::{Digest, Sha1};

    #[test]
    fn magnet_hashes_keep_the_full_v2_and_prefer_v1_for_hybrids() {
        let v1 = "00".repeat(20);
        let v2 = format!("{v1}{}", "ab".repeat(12));
        let first = format!("magnet:?xt=urn:btmh:1220{v2}");
        let second = format!("magnet:?xt=urn:btmh:1220{v1}{}", "ac".repeat(12));
        let hybrid = format!("{first}&xt=urn:btih:{v1}&tr=udp%3A%2F%2Fhost%3A80&dn=a+b");
        let base32 = format!("MAGNET:?XT=URN:BTIH:{}", "a".repeat(32));
        let pure = parse_line(&first).unwrap();
        assert!(pure.secondary_key.is_none());
        let key = pure.key;
        assert_eq!(key, sha256_hex(format!("v2:{v2}").as_bytes()));
        assert_ne!(key, parse_line(&second).unwrap().key);
        let item = parse_line(&hybrid).unwrap();
        assert!(item.bt);
        assert!(item.torrent.is_empty());
        assert_eq!(item.secondary_key, Some(key));
        assert_eq!(item.key, sha256_hex(format!("v1:{v1}").as_bytes()));
        let v1_only = parse_line(&base32).unwrap();
        assert!(v1_only.secondary_key.is_none());
        assert_eq!(item.key, v1_only.key);
    }

    #[test]
    fn refuses_ambiguous_hashes_and_non_allowlisted_magnet_fields_before_expansion() {
        let magnet = format!("magnet:?xt=urn:btih:{}", "ab".repeat(20));
        for suffix in [
            "&xt=urn:btih:0123456789012345678901234567890123456789",
            "&xt=urn:sha1:123",
            "&xt=urn:btmh:1220abcd",
            "&so=0-4294967295",
            "&%73o=0-4294967295",
            "&dn=a&dn=b",
            "&tr=file:///tmp/f",
            "&ws=https://host/",
            "#fr",
        ] {
            assert!(matches!(
                parse_line(&format!("{magnet}{suffix}")),
                Err("invalid")
            ));
        }
        for suffix in [
            "&tr=https%3A%2F%2Fuser%40host",
            "&tr=https%3A%2F%2Fhost%2F%3F%2574oken%3Ds",
        ] {
            assert!(matches!(
                parse_line(&format!("{magnet}{suffix}")),
                Err("credentials")
            ));
        }
    }

    #[test]
    fn validated_torrent_and_magnet_share_primary_identity() {
        let info = b"d9:file treed1:ad0:d6:lengthi1e11:pieces root32:0123456789abcdef0123456789abcdefeee\
            6:lengthi1e12:meta versioni2e4:name1:a12:piece lengthi16384e6:pieces20:01234567890123456789e";
        let bytes = [b"d4:info".as_slice(), info, b"e"].concat();
        let magnet = format!("magnet:?xt=urn:btih:{}", hex::encode(Sha1::digest(info)));
        let lines = parse(bytes.clone(), true).unwrap();
        let item = lines[0].item.as_ref().unwrap();
        assert!(item.bt && item.url.is_empty());
        assert_eq!(item.torrent, bytes);
        assert_eq!(item.key, parse_line(&magnet).unwrap().key);
        let exported =
            crate::bt_downloader::rule_metadata::restore_magnet(&bytes, &magnet).unwrap();
        let round_trip = parse(exported, true).unwrap();
        assert_eq!(round_trip[0].item.as_ref().unwrap().key, item.key);
        let invalid = [b"d8:announce4:nope4:info".as_slice(), info, b"e"].concat();
        assert!(parse(invalid, true).is_err());
        let v2 = format!("v2:{}", sha256_hex(info));
        assert_eq!(item.secondary_key, Some(sha256_hex(v2.as_bytes())));
    }

    #[test]
    fn pure_v2_metainfo_uses_sha256_of_the_original_info_dictionary() {
        let info =
            b"d9:file treed1:ad0:d6:lengthi1e11:pieces root32:0123456789abcdef0123456789abcdefeee\
            12:meta versioni2e4:name1:a12:piece lengthi16384ee";
        let bytes = [b"d4:info".as_slice(), info, b"e"].concat();
        let lines = parse(bytes, true).unwrap();
        let item = lines[0].item.as_ref().unwrap();
        let magnet = format!("magnet:?xt=urn:btmh:1220{}", sha256_hex(info));
        assert_eq!(item.key, parse_line(&magnet).unwrap().key);
        assert!(item.secondary_key.is_none());
    }

    #[test]
    fn preflight_checks_nested_urls_and_raw_paths_even_in_alternate_fields() {
        let url = "https://host/?access_token=secret";
        for (prefix, suffix) in [
            ("8:announce", ""),
            ("13:announce-listll", "ee"),
            ("8:url-listl", "e"),
            ("9:httpseeds", ""),
        ] {
            let bytes = format!("d{prefix}{}:{url}{suffix}e", url.len());
            assert_eq!(bencode::check(bytes.as_bytes()), Err("credentials"));
        }
        for bytes in [
            "d4:infode4:infodee",
            "d4:infod4:name2:..ee",
            "d4:infod5:filesld4:pathl2:/aeeeee",
            "d4:infod5:filesld10:path.utf-8l2:..eeeee",
            "d4:infod9:file treed2:..deeee",
            "d4:infod9:file treed1:ad0:d4:attr1:leeeee",
            "d4:infod12:symlink pathleee",
            "d1:a18446744073709551616:xe",
            "d1:a2:x",
            "detrash",
        ] {
            assert_eq!(bencode::check(bytes.as_bytes()), Err("invalid"), "{bytes}");
        }
        assert!(matches!(
            parse(b"d4:infodee".to_vec(), true),
            Err("invalid")
        ));
    }

    #[test]
    fn bencode_limits_apply_before_deserialization() {
        let deep = format!("d1:a{}{}e", "l".repeat(64), "e".repeat(64));
        let many = format!("d1:al{}ee", "0:".repeat(100_000));
        let files = format!("d4:infod5:filesl{}eee", "de".repeat(10_001));
        for input in [deep, many, files] {
            assert_eq!(bencode::check(input.as_bytes()), Err("limit"));
        }
    }
}
