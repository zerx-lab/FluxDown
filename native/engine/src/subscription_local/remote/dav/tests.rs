use super::*;

#[test]
fn href_is_exactly_self_or_one_safe_child() {
    let parent = path::http("davs://files.example/a%20b/").unwrap();
    assert_eq!(parent.scheme(), "https");
    assert_eq!(path::child(&parent, "/a%20b", true).unwrap(), None);
    let name = path::child(
        &parent,
        "https://files.example:443/a%20b/%E6%96%87%23%3F",
        false,
    )
    .unwrap()
    .unwrap();
    assert_eq!(name, "文#?");
    assert_eq!(
        path::append(&parent, &name, false).unwrap().path(),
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
        "/a%20b/%252e%252E",
        "/a%20b/%25%32F",
        "/a%20b/a%2fb",
        "/a%20b/a%5Cb",
        "/a%20b/a%00b",
        "/a%20b/a%zz",
        "/a%20b/a%ff",
        "/a%20b//file",
        "/a%20b/file?x",
        "/a%20b/file#x",
        "/a%20b/more/file",
        "/a%20bc/file",
    ] {
        assert!(path::child(&parent, href, false).is_err(), "{href}");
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
async fn weak_partial_is_restarted_before_any_connection() {
    let req = Request {
        root: "davs://files.invalid/base/".into(),
        proxy: None,
        login: None,
        fingerprint: None,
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
