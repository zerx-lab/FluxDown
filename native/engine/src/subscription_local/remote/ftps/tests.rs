use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

use super::*;

#[test]
fn paths_must_stay_under_original_authority_and_root() -> Outcome<()> {
    for raw in [
        "ftp://files.test/",
        "ftps://user:secret@files.test/",
        "ftps://files.test:0/",
        "ftps://files.test/%2e./",
        "ftps://files.test/a%2fb/",
        "ftps://files.test/a%0d%0aPASS/",
        "ftps://files.test/a%252fb/",
        "ftps://files.test//",
    ] {
        assert!(directory(raw).is_err());
    }
    let root = directory("ftps://files.test:990/inbox/")?;
    for file in [
        "ftps://files.test/inbox/a",
        "ftps://files.test:990/inbox2/a",
        "ftps://files.test:990/inbox/%2e%2e/a",
        "ftps://files.test:990/inbox/a%0ab",
    ] {
        assert!(listing::validated_parent(root.clone(), file, true).is_none());
    }
    let mut tree = Listing::new(false);
    tree.parse_listing(
        &root,
        0,
        "/inbox/",
        "type=file;size=5;modify=20261220121212; a #?.bin\r\n",
        |_, _| Err(CHANGED),
    )?;
    assert_eq!(
        tree.entries[0].url,
        "ftps://files.test:990/inbox/a%20%23%3F.bin"
    );
    assert_eq!(tree.entries[0].identity, "path:/inbox/a #?.bin");
    Ok(())
}

#[test]
fn transfer_walk_rejects_replaced_ancestors_before_listing_their_children() -> Outcome<()> {
    let root = directory("ftps://files.test/inbox/")?;
    let file = "ftps://files.test/inbox/sub/batch/file";
    let target = Target {
        url: file.into(),
        parent: listing::validated_parent(root.clone(), file, true).ok_or(INVALID)?,
    };
    for (kind, valid) in [
        ("dir", true),
        ("OS.unix=slink", false),
        ("unknown", false),
        ("file", false),
    ] {
        let mut visited = Vec::new();
        let result = walk(
            root.clone(),
            false,
            Some(&target.parent),
            |tree, base, depth, _| {
                visited.push(base.path().to_owned());
                let text = match base.path() {
                    "/inbox/" => "type=dir; sub\r\ntype=dir; sub2\r\ntype=file; private\r\n".into(),
                    "/inbox/sub" => format!("type={kind};size=5;modify=20261220121212; batch\r\n"),
                    "/inbox/sub/batch" => {
                        "type=file;size=5;modify=20261220121212; file\r\n".to_owned()
                    }
                    _ => return Err(INVALID),
                };
                let line = target.line(base, &text)?;
                tree.parse_listing(base, depth, base.path(), line, |_, _| Err(INVALID))
            },
        );
        if valid {
            assert_eq!(result?[0].url, file);
            assert_eq!(visited, ["/inbox/", "/inbox/sub", "/inbox/sub/batch"]);
        } else {
            assert!(matches!(result, Err(CHANGED)));
            assert_eq!(visited, ["/inbox/", "/inbox/sub"]);
        }
    }
    Ok(())
}

#[test]
fn targeted_listing_requires_one_exact_decoded_name() -> Outcome<()> {
    let root = directory("ftps://files.test/")?;
    let target = Target {
        url: "ftps://files.test/a%20b".into(),
        parent: root.to_string(),
    };
    let text = "type=file; a b2\r\ntype=file; a b\r\n";
    assert_eq!(target.line(&root, text)?, "type=file; a b");
    assert_eq!(target.line(&root, "type=file; a b2\r\n"), Err(CHANGED));
    assert_eq!(
        target.line(&root, "type=file; a b\r\ntype=OS.unix=slink; a b\r\n"),
        Err(INVALID)
    );
    Ok(())
}

#[tokio::test]
async fn weak_metadata_cannot_authorize_resuming_a_partial_file() {
    let req = Request {
        root: "ftps://files.test/".into(),
        proxy: None,
        login: None,
        fingerprint: None,
        auto: None,
    };
    let file = Entry {
        name: "file".into(),
        url: "ftps://files.test/file".into(),
        size: 10,
        revision: "20261220121212.01:10".into(),
        identity: "unique:123".into(),
        nested: false,
    };
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    assert_eq!(
        transfer(&req, &file, 3, tx).await,
        Err("remoteRestartRequired".into())
    );
    assert!(rx.recv().await.is_none());
}

#[test]
fn pasv_can_only_supply_a_port() -> Outcome<()> {
    let port = Control::negotiate_port(|cmd| match cmd {
        "EPSV" => Ok((500, String::new())),
        "PASV" => Ok((227, "Passive (10,0,0,99,12,34)".into())),
        _ => Err(INVALID),
    })?;
    assert_eq!(port, 12 * 256 + 34);
    assert!(Control::negotiate_port(|_| Ok((229, "(|||0|)".into()))).is_err());
    Ok(())
}

#[tokio::test]
async fn refusing_auth_tls_never_gets_credentials_or_a_plaintext_retry() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let root = format!("ftps://{}/", server.local_addr().unwrap());
    let req = Request {
        root,
        proxy: None,
        login: Some(("private-name".into(), "private-password".into())),
        fingerprint: None,
        auto: None,
    };
    let peer = async {
        let (socket, _) = server.accept().await.unwrap();
        let mut reader = BufReader::new(socket);
        reader.get_mut().write_all(b"220 ready\r\n").await.unwrap();
        let mut command = String::new();
        reader.read_line(&mut command).await.unwrap();
        assert_eq!(command, "AUTH TLS\r\n");
        reader
            .get_mut()
            .write_all(b"500 plaintext only\r\n")
            .await
            .unwrap();
        let mut rest = Vec::new();
        reader.read_to_end(&mut rest).await.unwrap();
        assert!(rest.is_empty());
    };
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(peer, list(&req, false)).1
    })
    .await
    .unwrap();
    assert!(matches!(result, Err(message) if message == TLS));
}

#[tokio::test]
async fn rejected_proxy_login_is_reported_and_moves_to_the_next_route() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let route = |url: &str| crate::proxy_config::ProxyConfig::from_proxy_url(url);
    let mut req = Request {
        root: "ftps://files.test/".into(),
        proxy: Some(route(&format!("http://{}", server.local_addr().unwrap()))),
        login: Some(("private-name".into(), "private-password".into())),
        fingerprint: None,
        auto: Some(super::super::Auto::Ready(
            vec![route("http://next.test:8080")].into_iter(),
        )),
    };
    let proxy = async {
        let (socket, _) = server.accept().await.unwrap();
        let mut reader = BufReader::new(socket);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        assert_eq!(line, "CONNECT files.test:21 HTTP/1.1\r\n");
        while line != "\r\n" {
            line.clear();
            reader.read_line(&mut line).await.unwrap();
        }
        reader
            .get_mut()
            .write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\n\r\n")
            .await
            .unwrap();
    };
    let error = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(proxy, list(&req, false)).1
    })
    .await
    .unwrap()
    .err();
    assert_eq!(error.as_deref(), Some("remoteProxyAuth"));
    assert!(req.fail_over("remoteProxyAuth").await);
    assert_eq!(req.proxy.unwrap().host, "next.test");
}
