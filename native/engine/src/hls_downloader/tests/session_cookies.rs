use super::HlsRequestCtx;
use crate::http_client::{VERIFIED_COOKIE_JAR, configure_download_client};
use crate::http_exchange::DownloadSpec;
use crate::request_spec::RequestSpec;
use reqwest::cookie::CookieStore;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct Hop<'a> {
    path: &'a str,
    cookies: &'a [&'a str],
    response_headers: &'a str,
}

struct Origin {
    listener: TcpListener,
    client: reqwest::Client,
    manifest: reqwest::Url,
}

impl Origin {
    async fn bind(host: &str) -> TestResult<Self> {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
        let addr = listener.local_addr()?;
        let client = configure_download_client(
            reqwest::Client::builder().no_proxy().resolve(host, addr),
            false,
        )
        .build()?;
        let manifest = format!("http://{host}:{}/master.m3u8", addr.port()).parse()?;
        Ok(Self {
            listener,
            client,
            manifest,
        })
    }

    // 每次调用发起独立的 HLS 请求；只在本次调用中跟随重定向。
    async fn get(&self, spec: &DownloadSpec, hops: &[Hop<'_>]) -> TestResult {
        let ctx = HlsRequestCtx {
            spec,
            header_origin_url: self.manifest.as_str(),
        };
        let url = self.manifest.join(hops[0].path)?;
        let identity = spec.current();
        self.exchange(ctx.get(&self.client, url.as_str(), &identity), hops)
            .await
    }

    async fn exchange(
        &self,
        request: crate::http_request::HttpRequest<'_>,
        hops: &[Hop<'_>],
    ) -> TestResult {
        let request = async {
            let response = request.send().await?;
            assert_eq!(response.status(), reqwest::StatusCode::OK);
            Ok::<_, Box<dyn std::error::Error>>(())
        };
        let serve = async {
            for (index, hop) in hops.iter().enumerate() {
                let (mut socket, _) = self.listener.accept().await?;
                let mut lines = BufReader::new(&mut socket).lines();
                let request_line = lines.next_line().await?.ok_or("missing request line")?;
                assert_eq!(request_line, format!("GET {} HTTP/1.1", hop.path));
                let mut cookies = Vec::new();
                while let Some(line) = lines.next_line().await? {
                    if line.is_empty() {
                        break;
                    }
                    if let Some((name, value)) = line.split_once(':')
                        && name.eq_ignore_ascii_case("cookie")
                    {
                        cookies.extend(value.split(';').map(|pair| pair.trim().to_owned()));
                    }
                }
                cookies.sort_unstable();
                assert_eq!(cookies, hop.cookies, "{}", hop.path);
                let status = if let Some(next) = hops.get(index + 1) {
                    format!("302 Found\r\nLocation: {}", next.path)
                } else {
                    "200 OK".to_owned()
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\n{}Content-Length: 0\r\nConnection: close\r\n\r\n",
                    hop.response_headers
                );
                socket.write_all(response.as_bytes()).await?;
            }
            Ok::<_, Box<dyn std::error::Error>>(())
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::try_join!(request, serve)
        })
        .await??;
        Ok(())
    }
}

#[tokio::test]
async fn manifest_and_redirect_rotate_captured_cookies_until_explicit_deletion() -> TestResult {
    let origin = Origin::bind("hls-rotation.test").await?;
    let spec = DownloadSpec::for_hls(RequestSpec {
        cookies: "sid=captured; keep=other".into(),
        ..RequestSpec::empty_get()
    });
    origin
        .get(
            &spec,
            &[
                Hop {
                    path: "/master.m3u8",
                    cookies: &["keep=other", "sid=captured"],
                    response_headers: "Set-Cookie: sid=redirect; Path=/\r\n\
                                       Set-Cookie: media=yes; Path=/media\r\n\
                                       Set-Cookie: secret=tls; Secure; Path=/\r\n",
                },
                Hop {
                    path: "/playlist.m3u8",
                    cookies: &["keep=other", "sid=redirect"],
                    response_headers: "Set-Cookie: sid=manifest; Path=/\r\n",
                },
            ],
        )
        .await?;
    let media = origin.manifest.join("/media/key")?;
    assert!(VERIFIED_COOKIE_JAR.cookies(&media).is_none());
    for hop in [
        Hop {
            path: "/media/key",
            cookies: &["keep=other", "media=yes", "sid=manifest"],
            response_headers: "",
        },
        Hop {
            path: "/media-alt/part.ts",
            cookies: &["keep=other", "sid=manifest"],
            response_headers: "Set-Cookie: sid=gone; Max-Age=0; Path=/\r\n",
        },
        Hop {
            path: "/media/part.ts",
            cookies: &["keep=other", "media=yes"],
            response_headers: "",
        },
    ] {
        origin.get(&spec, &[hop]).await?;
        assert!(VERIFIED_COOKIE_JAR.cookies(&media).is_none());
    }
    Ok(())
}

#[tokio::test]
async fn origin_cookie_rotates_and_expires_without_restoring_the_scoped_value() -> TestResult {
    let origin = Origin::bind("hls-scoped.test").await?;
    let spec = DownloadSpec::for_hls(RequestSpec {
        cookies: "sid=captured".into(),
        origin_headers: vec![crate::site_request_headers::OriginHeaders {
            origin: crate::credential_scope::site_key_for_url(&origin.manifest).ok_or("origin")?,
            headers: [("cOoKie".into(), "sid=scoped; keep=yes".into())].into(),
        }],
        ..RequestSpec::empty_get()
    });
    for (cookies, response_headers) in [
        (
            &["keep=yes", "sid=scoped"][..],
            "Set-Cookie: sid=new; Path=/\r\n",
        ),
        (
            &["keep=yes", "sid=new"][..],
            "Set-Cookie: sid=; Max-Age=0; Path=/\r\n",
        ),
        (&["keep=yes"][..], ""),
    ] {
        origin
            .get(
                &spec,
                &[Hop {
                    path: "/segment",
                    cookies,
                    response_headers,
                }],
            )
            .await?;
    }
    Ok(())
}

#[tokio::test]
async fn explicit_port_cookie_is_isolated_at_start_and_after_global_reset() -> TestResult {
    let playlist = Origin::bind("hls-ports.test").await?;
    let cdn = Origin::bind("hls-ports.test").await?;
    let dir = tempfile::tempdir()?;
    let db = crate::db::Db::connect("sqlite::memory:").await?;
    let (mut params, _) = super::token_params(
        "ports",
        playlist.manifest.as_str(),
        dir.path(),
        &db,
        Some(r#"{"cookies":"sid=fresh"}"#),
    )?;
    params.spec.cookies = "sid=initial".into();
    params
        .spec
        .origin_headers
        .push(crate::site_request_headers::OriginHeaders {
            origin: crate::credential_scope::site_key_for_url(&cdn.manifest).ok_or("cdn origin")?,
            headers: [("cOoKie".into(), "sid=cdn".into())].into(),
        });
    let spec = DownloadSpec::for_hls(params.spec.clone()).with_refresher(
        crate::intercept::Refresher::for_params(&params, crate::url_kind::ProtocolKind::Hls),
    );
    for initial in ["sid=initial", "sid=fresh"] {
        if initial == "sid=fresh" {
            spec.refresh_after_rejection(
                &spec.current(),
                reqwest::StatusCode::FORBIDDEN,
                Some(&playlist.manifest),
            )
            .await?
            .ok_or("missing global reset")?;
        }
        for (expected, response_headers) in [
            (initial, "Set-Cookie: sid=playlist; Path=/\r\n"),
            ("sid=playlist", "Set-Cookie: sid=; Max-Age=0; Path=/\r\n"),
        ] {
            playlist
                .get(
                    &spec,
                    &[Hop {
                        path: "/master.m3u8",
                        cookies: &[expected],
                        response_headers,
                    }],
                )
                .await?;
            cdn.get(
                &spec,
                &[Hop {
                    path: "/segment",
                    cookies: &["sid=cdn"],
                    response_headers: "",
                }],
            )
            .await?;
        }
    }
    Ok(())
}

#[tokio::test]
async fn empty_header_changes_preserve_current_session() -> TestResult {
    let origin = Origin::bind("hls-blank.test").await?;
    let dir = tempfile::tempdir()?;
    let db = crate::db::Db::connect("sqlite::memory:").await?;
    let url = origin.manifest.as_str();
    for patch in [
        r#"{"removeHeaders":[]}"#.to_owned(),
        r#"{"setHeaders":{"User-Agent":" "}}"#.to_owned(),
        format!(r#"{{"originHeaders":[{{"origin":"{url}","headers":{{"User-Agent":" "}}}}]}}"#),
    ] {
        let (params, interceptor) =
            super::token_params("blank", url, dir.path(), &db, Some(&patch))?;
        let spec = DownloadSpec::for_hls(params.spec.clone()).with_refresher(
            crate::intercept::Refresher::for_params(&params, crate::url_kind::ProtocolKind::Hls),
        );
        origin
            .get(
                &spec,
                &[Hop {
                    path: "/key",
                    cookies: &[],
                    response_headers: "Set-Cookie: sid=live; Path=/\r\n",
                }],
            )
            .await?;
        let used = spec.current();
        assert!(
            spec.refresh_after_rejection(
                &used,
                reqwest::StatusCode::FORBIDDEN,
                Some(&origin.manifest)
            )
            .await?
            .is_none()
        );
        assert_eq!(super::refresh_calls(&interceptor)?.len(), 1);
        assert!(spec.current().origin_headers.is_empty());
        origin
            .get(
                &spec,
                &[Hop {
                    path: "/segment",
                    cookies: &["sid=live"],
                    response_headers: "",
                }],
            )
            .await?;
    }
    Ok(())
}

#[tokio::test]
async fn token_refresh_keeps_rotations_and_deletions_but_ignores_late_writes() -> TestResult {
    let origin = Origin::bind("hls-token.test").await?;
    let dir = tempfile::tempdir()?;
    let db = crate::db::Db::connect("sqlite::memory:").await?;
    let url = origin.manifest.as_str();
    let cdn = reqwest::Url::parse("https://cdn.test/s0.ts")?;
    let (mut params, _) = super::token_params(
        "token",
        url,
        dir.path(),
        &db,
        Some(r#"{"originHeaders":[{"origin":"https://cdn.test","headers":{"X-Token":"new"}}]}"#),
    )?;
    params.spec.cookies = "sid=captured; gone=expired".into();
    let spec = DownloadSpec::for_hls(params.spec.clone()).with_refresher(
        crate::intercept::Refresher::for_params(&params, crate::url_kind::ProtocolKind::Hls),
    );
    origin.get(&spec, &[Hop {
        path: "/master.m3u8", cookies: &["gone=expired", "sid=captured"],
        response_headers: "Set-Cookie: sid=live; Path=/\r\nSet-Cookie: gone=; Max-Age=0; Path=/\r\n",
    }]).await?;
    let old = spec.current();
    let ctx = HlsRequestCtx {
        spec: &spec,
        header_origin_url: url,
    };
    let late = ctx.get(&origin.client, url, &old);
    let fresh = spec
        .refresh_after_rejection(&old, reqwest::StatusCode::FORBIDDEN, Some(&cdn))
        .await?
        .ok_or("missing token refresh")?;
    assert_eq!(fresh.origin_headers[0].headers["X-Token"], "new");
    origin.exchange(late, &[Hop {
        path: "/master.m3u8", cookies: &["sid=live"],
        response_headers: "Set-Cookie: sid=late; Path=/\r\nSet-Cookie: gone=late; Path=/\r\n",
    }]).await?;
    origin
        .get(
            &spec,
            &[Hop {
                path: "/key",
                cookies: &["sid=live"],
                response_headers: "",
            }],
        )
        .await?;
    Ok(())
}

#[tokio::test]
async fn origin_cookie_refresh_preserves_other_sites_rotations_and_deletions() -> TestResult {
    let playlist = Origin::bind("hls-list.test").await?;
    let cdn = Origin::bind("hls-cdn.test").await?;
    let dir = tempfile::tempdir()?;
    let db = crate::db::Db::connect("sqlite::memory:").await?;
    let patch = format!(
        r#"{{"originHeaders":[{{"origin":"{}","headers":{{"CoOkIe":"sid=new"}}}}]}}"#,
        cdn.manifest
    );
    let (mut params, _) = super::token_params(
        "scoped",
        playlist.manifest.as_str(),
        dir.path(),
        &db,
        Some(&patch),
    )?;
    params.spec.cookies = "sid=captured; gone=expired".into();
    let spec = DownloadSpec::for_hls(params.spec.clone()).with_refresher(
        crate::intercept::Refresher::for_params(&params, crate::url_kind::ProtocolKind::Hls),
    );
    for origin in [&playlist, &cdn] {
        origin.get(&spec, &[Hop {
            path: "/master.m3u8",
            cookies: &["gone=expired", "sid=captured"],
            response_headers: "Set-Cookie: sid=live; Path=/\r\nSet-Cookie: gone=; Max-Age=0; Path=/\r\n",
        }]).await?;
    }
    let old = spec.current();
    spec.refresh_after_rejection(&old, reqwest::StatusCode::FORBIDDEN, Some(&cdn.manifest))
        .await?
        .ok_or("missing scoped cookie refresh")?;
    let ctx = HlsRequestCtx {
        spec: &spec,
        header_origin_url: cdn.manifest.as_str(),
    };
    cdn.exchange(
        ctx.get(&cdn.client, cdn.manifest.as_str(), &old),
        &[Hop {
            path: "/master.m3u8",
            cookies: &["sid=live"],
            response_headers: "Set-Cookie: sid=late; Path=/\r\n",
        }],
    )
    .await?;
    for (origin, expected) in [(&playlist, "sid=live"), (&cdn, "sid=new")] {
        origin
            .get(
                &spec,
                &[Hop {
                    path: "/key",
                    cookies: &[expected],
                    response_headers: "",
                }],
            )
            .await?;
    }
    Ok(())
}

#[tokio::test]
async fn explicit_cookie_header_changes_replace_learned_session() -> TestResult {
    let origin = Origin::bind("hls-reset.test").await?;
    let dir = tempfile::tempdir()?;
    let db = crate::db::Db::connect("sqlite::memory:").await?;
    let url = origin.manifest.as_str();
    for (patch, expected) in [
        (r#"{"removeHeaders":["cOOkie"]}"#.to_owned(), &[][..]),
        (
            r#"{"setHeaders":{"CookIe":"sid=set"}}"#.to_owned(),
            &["sid=set"][..],
        ),
        (
            format!(
                r#"{{"originHeaders":[{{"origin":"{url}","headers":{{"cookie":"sid=origin"}}}}]}}"#
            ),
            &["sid=origin"][..],
        ),
    ] {
        let (mut params, _) = super::token_params("reset", url, dir.path(), &db, Some(&patch))?;
        params.spec.cookies = "sid=base".into();
        let spec = DownloadSpec::for_hls(params.spec.clone()).with_refresher(
            crate::intercept::Refresher::for_params(&params, crate::url_kind::ProtocolKind::Hls),
        );
        origin
            .get(
                &spec,
                &[Hop {
                    path: "/master.m3u8",
                    cookies: &["sid=base"],
                    response_headers: "Set-Cookie: sid=live; Path=/\r\n",
                }],
            )
            .await?;
        spec.refresh_after_rejection(
            &spec.current(),
            reqwest::StatusCode::FORBIDDEN,
            Some(&origin.manifest),
        )
        .await?
        .ok_or("missing cookie refresh")?;
        origin
            .get(
                &spec,
                &[Hop {
                    path: "/key",
                    cookies: expected,
                    response_headers: "",
                }],
            )
            .await?;
    }
    Ok(())
}

#[tokio::test]
async fn late_segment_response_cannot_restore_cookies_after_refresh() -> TestResult {
    let origin = Origin::bind("hls-refresh.test").await?;
    let dir = tempfile::tempdir()?;
    let db = crate::db::Db::connect("sqlite::memory:").await?;
    let url = origin.manifest.as_str();
    let (mut params, _) = super::token_params(
        "t-cookie",
        url,
        dir.path(),
        &db,
        Some(r#"{"cookies":"sid=refreshed"}"#),
    )?;
    params.spec.cookies = "sid=captured".into();
    let spec = DownloadSpec::for_hls(params.spec.clone()).with_refresher(
        crate::intercept::Refresher::for_params(&params, crate::url_kind::ProtocolKind::Hls),
    );
    let ctx = HlsRequestCtx {
        spec: &spec,
        header_origin_url: url,
    };
    let old = spec.current();
    origin
        .get(
            &spec,
            &[Hop {
                path: "/key",
                cookies: &["sid=captured"],
                response_headers: "Set-Cookie: sid=rotated; Path=/\r\n",
            }],
        )
        .await?;
    spec.refresh_after_rejection(&old, reqwest::StatusCode::FORBIDDEN, Some(&origin.manifest))
        .await?
        .ok_or("expected credential refresh")?;
    origin
        .exchange(
            ctx.get(&origin.client, url, &old),
            &[Hop {
                path: "/master.m3u8",
                cookies: &["sid=rotated"],
                response_headers: "Set-Cookie: sid=late; Path=/\r\n",
            }],
        )
        .await?;
    origin
        .get(
            &spec,
            &[Hop {
                path: "/part.ts",
                cookies: &["sid=refreshed"],
                response_headers: "",
            }],
        )
        .await?;
    assert!(VERIFIED_COOKIE_JAR.cookies(&origin.manifest).is_none());
    Ok(())
}

#[tokio::test]
async fn uncaptured_cookies_belong_to_one_download_not_the_shared_client() -> TestResult {
    let origin = Origin::bind("hls-isolation.test").await?;
    struct Seed<'a>(&'a reqwest::Url);
    impl Drop for Seed<'_> {
        fn drop(&mut self) {
            VERIFIED_COOKIE_JAR.add_cookie_str("global=; Max-Age=0; Path=/", self.0);
        }
    }
    let _seed = Seed(&origin.manifest);
    VERIFIED_COOKIE_JAR.add_cookie_str("global=unrelated; Path=/", &origin.manifest);
    let first = DownloadSpec::for_hls(RequestSpec::empty_get());
    let second = DownloadSpec::for_hls(RequestSpec::empty_get());
    for (spec, cookies, response_headers) in [
        (&first, &[][..], "Set-Cookie: sid=first; Path=/\r\n"),
        (&second, &[][..], "Set-Cookie: sid=second; Path=/\r\n"),
        (&first, &["sid=first"][..], ""),
        (&second, &["sid=second"][..], ""),
    ] {
        origin
            .get(
                spec,
                &[Hop {
                    path: "/master.m3u8",
                    cookies,
                    response_headers,
                }],
            )
            .await?;
        assert_eq!(
            VERIFIED_COOKIE_JAR.cookies(&origin.manifest),
            Some(reqwest::header::HeaderValue::from_static(
                "global=unrelated"
            ))
        );
    }
    Ok(())
}
