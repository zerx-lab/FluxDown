use super::*;

#[test]
fn href_is_exactly_self_or_one_safe_child() {
    let parent = path::http("davs://files.example/a%20b/").unwrap();
    assert_eq!(parent.scheme(), "https");
    assert_eq!(
        path::child(&parent, "/a%20b", true).unwrap(),
        path::Child::Itself
    );
    let name = path::child(
        &parent,
        "https://files.example:443/a%20b/%E6%96%87%23%3F",
        false,
    )
    .unwrap();
    assert_eq!(name, path::Child::Named("文#?".into()));
    assert_eq!(
        path::append(&parent, "文#?", false).unwrap().path(),
        "/a%20b/%E6%96%87%23%3F"
    );
    for href in [
        "http://files.example/a%20b/file",
        "https://files.example:444/a%20b/file",
        "https://user@files.example/a%20b/file",
        "https://attacker.example/a%20b/file",
        "//files.example/a%20b/file",
        "file",
        "/a%20b/../a%20b/file",
        "/a%20b/%2E%2e",
        "/a%20b/a%2fb",
        "/a%20b/a%zz",
        "/a%20b//file",
        "/a%20b/file?x",
        "/a%20b/file#x",
        "/a%20b/more/file",
        "/a%20bc/file",
    ] {
        assert!(path::child(&parent, href, false).is_err(), "{href}");
    }
    for href in [
        "/a%20b/%252e%252E",
        "/a%20b/%25%32F",
        "/a%20b/a%5Cb",
        "/a%20b/a%00b",
        "/a%20b/a%ff",
        "/a%20b/backup-10:00.tar.gz",
        "/a%20b/a%2520b",
    ] {
        assert_eq!(
            path::child(&parent, href, false),
            Ok(path::Child::Unsupported),
            "{href}"
        );
    }
}

#[test]
fn failed_and_foreign_properties_cannot_supply_versions() {
    let body = br#"<multistatus xmlns="DAV:" xmlns:x="urn:not-dav"><response>
        <href>/a&amp;b&#x2e;txt</href>
        <propstat><prop><resourcetype/><getcontentlength>12</getcontentlength>
          <x:getetag>"spoof"</x:getetag>
          <getlastmodified>Wed, 21 Oct 2015 07:28:00 GMT</getlastmodified>
        </prop><status>HTTP/1.1 200 OK</status></propstat>
        <propstat><status>HTTP/1.1 404 Not Found</status><prop>
          <getetag>"ignored"</getetag><getcontentlength>42</getcontentlength>
        </prop></propstat>
    </response></multistatus>"#;
    let mut result = xml::parse(body).unwrap().pop().unwrap();
    assert_eq!(result.href, "/a&b.txt");
    assert!(result.etag.is_none());
    let (size, revision) = result.version().unwrap();
    assert_eq!(size, 12);
    assert!(revision.starts_with("weak:"));
    result.etag = Some("W/\"v1\"".into());
    assert!(result.version().unwrap().1.starts_with("weak:"));
    result.etag = Some("\"v1\"".into());
    let strong = result.version().unwrap().1;
    assert!(strong.starts_with("strong:"));
    result.etag = Some("\"v2\"".into());
    assert_ne!(result.version().unwrap().1, strong);
}

#[test]
fn malformed_etags_are_ignored_instead_of_hiding_the_folder() {
    let parse = |tag: &str, modified: &str| {
        let body = format!(
            "<multistatus xmlns='DAV:'><response><href>/a</href><propstat><prop><resourcetype/>\
             <getcontentlength>1</getcontentlength><getetag>{tag}</getetag>{modified}</prop>\
             <status>HTTP/1.1 200 OK</status></propstat></response></multistatus>"
        );
        xml::parse(body.as_bytes()).unwrap().pop().unwrap()
    };
    let date = "<getlastmodified>Wed, 21 Oct 2015 07:28:00 GMT</getlastmodified>";
    // WsgiDAV omits the quotes.
    for tag in ["156809635-1798589884-4194304", "\"open", "\"a\"b\"", "\""] {
        let resource = parse(tag, date);
        assert!(resource.etag.is_none(), "{tag}");
        assert!(resource.version().unwrap().1.starts_with("weak:"), "{tag}");
        // Without a date there is nothing left to tell versions apart.
        assert!(parse(tag, "").version().is_err(), "{tag}");
    }
    assert_eq!(parse("W/\"v1\"", "").etag.as_deref(), Some("W/\"v1\""));
}

#[test]
fn rejects_untrusted_or_incomplete_multistatus() {
    for xml in [
        "<!DOCTYPE doc><multistatus xmlns='DAV:'/>",
        "<multistatus xmlns='DAV:'><response><href>/</href></response></multistatus>",
        "<multistatus xmlns='DAV:'><response><href>/</href><propstat><prop><resourcetype/></prop><status>HTTP/1.1 403 Denied</status></propstat></response></multistatus>",
        "<multistatus xmlns='DAV:'><response><href>/</href><propstat><prop><resourcetype/></prop><status>HTTP/1.1 200 OK</status></propstat></response>",
        "<multistatus xmlns='urn:not-dav'/>",
    ] {
        assert!(xml::parse(xml.as_bytes()).is_err(), "{xml}");
    }
    let nested = format!(
        "<multistatus xmlns='DAV:'>{}{}</multistatus>",
        "<x>".repeat(16),
        "</x>".repeat(16)
    );
    assert!(matches!(xml::parse(nested.as_bytes()), Err(LIMIT)));
}

#[tokio::test]
async fn nested_lookup_ignores_unreadable_sibling_but_rejects_changed_file() {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    fn resource(path: &str, tag: &str) -> String {
        let props = if path.ends_with('/') {
            "<resourcetype><collection/></resourcetype>".into()
        } else {
            format!(
                "<resourcetype/><getcontentlength>4</getcontentlength><getetag>\"{tag}\"</getetag>"
            )
        };
        format!(
            "<response><href>{path}</href><propstat><prop>{props}</prop>\
             <status>HTTP/1.1 200 OK</status></propstat></response>"
        )
    }

    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let req = Request {
        root: format!("dav://{}/base/", server.local_addr().unwrap()),
        proxy: None,
        login: None,
        fingerprint: None,
        auto: None,
    };
    let peer = async {
        let mut scanned_private = false;
        let mut reads = 0;
        loop {
            let (socket, _) = server.accept().await.unwrap();
            let mut reader = BufReader::new(socket);
            let mut request = String::new();
            reader.read_line(&mut request).await.unwrap();
            let mut fields = request.split_ascii_whitespace();
            assert_eq!(fields.next(), Some("PROPFIND"));
            let path = fields.next().unwrap();
            let mut children = false;
            loop {
                let mut line = String::new();
                assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                children |= line.trim().eq_ignore_ascii_case("depth: 1");
            }
            let mut body = vec![0; PROPERTIES.len()];
            reader.read_exact(&mut body).await.unwrap();
            let mut xml = resource(path, "v1");
            match path {
                "/base/" if children => {
                    xml += &resource("/base/private/", "");
                    xml += &resource("/base/open/", "");
                    // Listed first, so failing on it would hide everything below.
                    xml += &resource("/base/backup-10:00.tar.gz", "v1");
                }
                "/base/private/" if scanned_private => {
                    reader
                        .get_mut()
                        .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n")
                        .await
                        .unwrap();
                    continue;
                }
                "/base/private/" => scanned_private = true,
                "/base/open/" if children => xml += &resource("/base/open/a%20b", "v1"),
                "/base/open/a%20b" => {
                    assert!(scanned_private);
                    reads += 1;
                    if reads > 1 {
                        xml = resource(path, "v2");
                    }
                }
                "/base/" | "/base/open/" => {}
                _ => panic!("unexpected path {path}"),
            }
            let xml = format!("<multistatus xmlns='DAV:'>{xml}</multistatus>");
            let response = format!(
                "HTTP/1.1 207 Multi-Status\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{xml}",
                xml.len()
            );
            reader
                .get_mut()
                .write_all(response.as_bytes())
                .await
                .unwrap();
        }
    };
    let client = async {
        let file = list(&req, true).await.unwrap().pop().unwrap();
        let version = super::super::ftp_version(&file);
        let current = super::super::lookup(&req, &file.url, &version)
            .await
            .unwrap();
        assert_eq!(current.name, "a b");
        assert!(current.nested);
        assert_eq!(current.size, 4);
        assert!(matches!(
            super::super::lookup(&req, &file.url, &version).await,
            Err(error) if error == CHANGED
        ));
    };
    tokio::select! {
        () = peer => panic!("server stopped"),
        result = tokio::time::timeout(std::time::Duration::from_secs(5), client) => result.unwrap(),
    }
}

#[tokio::test]
async fn weak_partial_is_restarted_before_any_connection() {
    let req = Request {
        root: "davs://files.invalid/base/".into(),
        proxy: None,
        login: None,
        fingerprint: None,
        auto: None,
    };
    let file = Entry {
        name: "item".into(),
        url: "davs://files.invalid/base/item".into(),
        identity: "path:/base/item".into(),
        revision: "weak:10:v1".into(),
        size: 10,
        nested: false,
    };
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    assert_eq!(transfer(&req, &file, 4, tx).await, Err(RESTART.to_owned()));
    assert!(rx.recv().await.is_none());
}

#[test]
fn resume_requires_matching_strong_validator_and_exact_range() {
    let current = Resource {
        etag: Some("\"v1\"".into()),
        ..Default::default()
    };
    let mut headers = header::HeaderMap::new();
    headers.insert(
        header::CONTENT_RANGE,
        header::HeaderValue::from_static("bytes 3-9/10"),
    );
    assert_eq!(check_download(&headers, &current, 10, 3), Err(RESTART));
    headers.insert(header::ETAG, header::HeaderValue::from_static("\"v2\""));
    assert_eq!(check_download(&headers, &current, 10, 3), Err(CHANGED));
    headers.insert(header::ETAG, header::HeaderValue::from_static("\"v1\""));
    assert_eq!(check_download(&headers, &current, 10, 3), Ok(()));
    for range in [
        "bytes 0-9/10",
        "bytes 3-8/10",
        "bytes 3-9/*",
        "bytes 3-9/11",
    ] {
        headers.insert(
            header::CONTENT_RANGE,
            header::HeaderValue::from_static(range),
        );
        assert_eq!(check_download(&headers, &current, 10, 3), Err(INVALID));
    }
}
