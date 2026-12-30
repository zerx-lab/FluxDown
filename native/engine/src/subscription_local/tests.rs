use super::{Db, FOLDER, FTP, ftp_child};
use crate::model::RssSourceInfo;
type Result = std::result::Result<(), Box<dyn std::error::Error>>;

async fn legacy_login_upgrades_only_existing_roots(db: &Db) -> Result {
    use chacha20poly1305::{
        XNonce,
        aead::{Aead, Payload},
    };
    let root = "ftp://example.org/pub/";
    let id = uuid::Uuid::new_v4().to_string();
    let nonce = rand::random::<[u8; 24]>();
    let cipher = db.subscriptions.cipher(true)?;
    let encrypted = cipher
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                aad: format!("{id}:ftp://example.org").as_bytes(),
                msg: br#"["user","password"]"#,
            },
        )
        .map_err(|_| "fixture encryption")?;
    sqlx::query("INSERT INTO subscription_logins(id,sealed,expires) VALUES($1,$2,0)")
        .bind(&id)
        .bind(format!("{}{}", hex::encode(nonce), hex::encode(encrypted)))
        .execute(db.pool())
        .await?;
    let source = RssSourceInfo {
        source_id: uuid::Uuid::new_v4().to_string(),
        provider_id: FTP.into(),
        provider_config: serde_json::json!({"credentialRef":id}).to_string(),
        url: root.into(),
        ..Default::default()
    };
    db.insert_rss_source(&source).await?;
    assert!(db.login(&id, "ftp://example.org/private/").await.is_err());
    let (first, second) = tokio::join!(db.login(&id, root), db.login(&id, root));
    assert_eq!(first?.0, "user");
    assert_eq!(second?.0, "user");
    assert!(db.login(&id, "ftp://example.org/private/").await.is_err());
    assert_eq!(db.login(&id, root).await?.1, "password");
    db.delete_rss_source(&source.source_id).await?;
    Ok(())
}

#[tokio::test]
async fn legacy_login_sqlite() -> Result {
    let work = tempfile::tempdir()?;
    let db = Db::open(work.path()).await?;
    db.subscriptions.initialize(work.path());
    legacy_login_upgrades_only_existing_roots(&db).await?;
    db.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn legacy_login_postgres() -> Result {
    let work = tempfile::tempdir()?;
    let db = Db::connect(&std::env::var("PG_TEST_URL")?).await?;
    db.subscriptions.initialize(work.path());
    legacy_login_upgrades_only_existing_roots(&db).await?;
    db.close().await;
    Ok(())
}

#[test]
fn ftp_scope_uses_canonical_immediate_child() {
    let directory = "FTP://Example.org:21/pub/";
    assert!(ftp_child(directory, "ftp://example.org/pub/a%20file.zip"));
    assert!(!ftp_child(directory, "ftp://example.org/pub/private/a"));
    assert!(!ftp_child(directory, "ftp://example.org:22/pub/a"));
    assert!(!ftp_child(directory, "ftp://example.org/pub/../a"));
}
#[tokio::test]
async fn credential_is_origin_bound_and_collected_after_last_source() -> Result {
    let work = tempfile::tempdir()?;
    let db = Db::open(work.path()).await?;
    db.subscriptions.initialize(work.path());
    let url = "ftp://example.org/files/";
    let id = db
        .store_subscription_login(url, "account".into(), "secret-test".into())
        .await?;
    let sealed: String = sqlx::query_scalar("SELECT sealed FROM subscription_logins")
        .fetch_one(db.pool())
        .await?;
    assert!(!sealed.contains("secret-test"));
    assert!(
        db.login(&id, "ftp://other.example.org/files/")
            .await
            .is_err()
    );
    let source = RssSourceInfo {
        source_id: "ftp".into(),
        provider_id: FTP.into(),
        provider_config: serde_json::json!({"credentialRef":id}).to_string(),
        url: url.into(),
        ..Default::default()
    };
    db.insert_rss_source(&source).await?;
    assert_eq!(db.login(&id, url).await?.0, "account");
    db.delete_rss_source("ftp").await?;
    assert!(db.login(&id, url).await.is_err());
    db.close().await;
    Ok(())
}
#[cfg(target_os = "linux")]
#[tokio::test]
async fn host_subscription_folder_survives_restart_and_can_be_revoked_offline() -> Result {
    let root = tempfile::tempdir()?;
    let base = root.path().canonicalize()?;
    let data = base.join("data");
    let input = base.join("input");
    let output = base.join("output");
    for path in [&data, &input, &output] {
        std::fs::create_dir(path)?;
    }
    let db = Db::open(&data).await?;
    let grant = |dir: &std::path::Path| {
        vec![
            "authorize".into(),
            input.display().to_string(),
            dir.display().to_string(),
        ]
    };
    assert!(
        db.administer_subscription_folders(&data, &grant(&input))
            .await
            .is_err()
    );
    let id = db
        .administer_subscription_folders(&data, &grant(&output))
        .await?;
    let tokens = crate::subscription_folder::identities(&input, &output, &data)?;
    let current = tokens.current;
    let legacy = tokens
        .legacy
        .ok_or("ordinary directory without a legacy identity")?;
    sqlx::query("UPDATE subscription_folders SET identity=$1 WHERE id=$2")
        .bind(&legacy)
        .bind(&id)
        .execute(db.pool())
        .await?;
    let hidden = input.with_extension("unmounted");
    std::fs::rename(&input, &hidden)?;
    std::fs::create_dir(&input)?;
    assert!(db.subscription_folders().await?.is_empty());
    let saved: String = sqlx::query_scalar("SELECT identity FROM subscription_folders WHERE id=$1")
        .bind(&id)
        .fetch_one(db.pool())
        .await?;
    assert_eq!(
        saved, legacy,
        "a replacement must never upgrade an old grant"
    );
    std::fs::remove_dir(&input)?;
    std::fs::rename(&hidden, &input)?;
    db.close().await;
    let db = Db::open(&data).await?;
    db.subscriptions.initialize(&data);
    assert_eq!(db.subscription_folders().await?[0].id, id);
    let saved: String = sqlx::query_scalar("SELECT identity FROM subscription_folders WHERE id=$1")
        .bind(&id)
        .fetch_one(db.pool())
        .await?;
    assert_eq!(saved, current, "upgrade only on exact legacy identity");
    std::fs::remove_dir(input)?;
    assert!(db.subscription_folders().await?.is_empty());
    assert!(
        db.administer_subscription_folders(&data, &["list".into()])
            .await?
            .contains(&id)
    );
    db.administer_subscription_folders(&data, &["revoke".into(), id])
        .await?;
    assert_eq!(
        db.administer_subscription_folders(&data, &["list".into()])
            .await?,
        "[]"
    );
    db.close().await;
    Ok(())
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
#[tokio::test]
async fn folder_is_private_until_saved_and_revocation_stops_reads() -> Result {
    let root = tempfile::tempdir()?;
    let base = root.path().canonicalize()?;
    let data = base.join("data");
    let input = base.join("input");
    let output = base.join("output");
    for path in [&data, &input, &output] {
        std::fs::create_dir(path)?;
    }
    std::fs::write(
        input.join("links.txt"),
        "https://example.org/file.zip\nhttps://example.org/file.zip\n",
    )?;
    let db = Db::open(&data).await?;
    db.subscriptions.initialize(&data);
    let session = uuid::Uuid::new_v4().to_string();
    let grant = db
        .authorize_subscription(
            input.display().to_string(),
            output.display().to_string(),
            &session,
        )
        .await?;
    let url = format!("folder://{}", grant.id);
    assert!(db.subscription_folders().await?.is_empty());
    assert!(
        db.preview_folder(&url, "{}", &uuid::Uuid::new_v4().to_string(), None)
            .await
            .is_err()
    );
    assert!(
        db.check_subscription(FOLDER, &url, "{}", Some("/wrong"), &session, None)
            .await
            .is_err()
    );
    let feed = db.preview_folder(&url, "{}", &session, None).await?;
    assert_eq!(feed.items.len(), 1);
    assert_eq!(feed.items[0].title, "file.zip");
    db.insert_rss_source(&RssSourceInfo {
        source_id: "folder".into(),
        provider_id: FOLDER.into(),
        url: url.clone(),
        save_dir: grant.save_dir,
        ..Default::default()
    })
    .await?;
    assert!(!db.discard_subscription_draft(&grant.id, &session).await?);
    assert_eq!(db.subscription_folders().await?.len(), 1);
    assert!(db.revoke_subscription(&grant.id, &session).await?);
    assert!(db.preview_folder(&url, "{}", &session, None).await.is_err());
    assert!(input.join("links.txt").exists());
    db.close().await;
    Ok(())
}

/// 换盘后设备号、inode 都相同时，只有接入编号不同。
#[cfg(target_os = "linux")]
#[tokio::test]
async fn remounted_removable_disk_imports_nothing_until_confirmed() -> Result {
    use crate::subscription_folder::TEST_MEDIA;
    let attach = |input: &std::path::Path, token: &str| -> Result {
        TEST_MEDIA
            .lock()
            .map_err(|_| "media lock")?
            .insert(input.to_owned(), token.to_owned());
        Ok(())
    };
    let root = tempfile::tempdir()?;
    let base = root.path().canonicalize()?;
    let [data, input, output] = ["data", "input", "output"].map(|name| base.join(name));
    for path in [&data, &input, &output] {
        std::fs::create_dir(path)?;
    }
    std::fs::write(input.join("links.txt"), "https://example.org/first.zip\n")?;
    attach(&input, "disk:1")?;
    let db = Db::open(&data).await?;
    let admin = |args: &[&str]| args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
    let id = db
        .administer_subscription_folders(
            &data,
            &admin(&[
                "authorize",
                &input.display().to_string(),
                &output.display().to_string(),
            ]),
        )
        .await?;
    let source = RssSourceInfo {
        source_id: "folder".into(),
        provider_id: FOLDER.into(),
        provider_config: r#"{"watch":true}"#.into(),
        url: format!("folder://{id}"),
        save_dir: output.display().to_string(),
        enabled: true,
        ..Default::default()
    };
    db.insert_rss_source(&source).await?;
    let fetch = async || super::scan::materialize(&db, &source).await;
    let first = fetch().await?;
    assert_eq!(first.len(), 1);

    attach(&input, "disk:2")?;
    std::fs::write(
        input.join("links.txt"),
        "https://example.org/other-disk.zip\n",
    )?;
    // Neither a refresh, a restart nor the watcher may accept the disk by itself.
    for _ in 0..2 {
        assert_eq!(fetch().await.err().as_deref(), Some(super::REMOUNTED));
    }
    assert!(db.subscription_folders().await?.is_empty());
    let (roots, unavailable) = db.subscription_watch_roots().await?;
    assert!(roots.is_empty() && unavailable.contains("folder"));

    assert_eq!(
        db.administer_subscription_folders(&data, &admin(&["confirm", &id]))
            .await?,
        id
    );
    let confirmed = fetch().await?;
    assert_eq!(confirmed.len(), 1);
    assert!(confirmed.keys().all(|guid| !first.contains_key(guid)));
    assert_eq!(db.subscription_watch_roots().await?.0.len(), 1);
    // The confirmation covers this attachment only.
    attach(&input, "disk:3")?;
    assert_eq!(fetch().await.err().as_deref(), Some(super::REMOUNTED));

    TEST_MEDIA.lock().map_err(|_| "media lock")?.remove(&input);
    assert!(
        db.administer_subscription_folders(&data, &admin(&["confirm", &id]))
            .await
            .is_err(),
        "a directory that can prove its identity needs a new grant instead"
    );
    db.close().await;
    Ok(())
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
#[tokio::test]
async fn bad_entries_in_a_folder_do_not_hide_good_ones() -> Result {
    let root = tempfile::tempdir()?;
    let base = root.path().canonicalize()?;
    let [data, input, output] = ["data", "input", "output"].map(|name| base.join(name));
    for path in [&data, &input, &output] {
        std::fs::create_dir(path)?;
    }
    std::fs::write(
        input.join("a.txt"),
        "# comment\nftp://example.org/a\nhttps://example.org/space.zip \nhttps://example.org/good.zip\n",
    )?;
    std::fs::write(input.join("b.torrent"), b"not a torrent")?;
    std::fs::write(input.join("c.txt"), b"\xff\xfe")?;
    std::fs::write(input.join("d.txt"), "https://example.org/also-good.zip\n")?;
    let db = Db::open(&data).await?;
    db.subscriptions.initialize(&data);
    let session = uuid::Uuid::new_v4().to_string();
    let grant = db
        .authorize_subscription(
            input.display().to_string(),
            output.display().to_string(),
            &session,
        )
        .await?;
    let url = format!("folder://{}", grant.id);
    let feed = db
        .preview_folder(&url, r#"{"allowBt":true}"#, &session, None)
        .await?;
    let titles: Vec<_> = feed.items.iter().map(|item| item.title.as_str()).collect();
    assert_eq!(titles, ["good.zip", "also-good.zip"]);
    db.close().await;
    Ok(())
}
