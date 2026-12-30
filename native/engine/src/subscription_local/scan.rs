use super::{Config, DENIED, Db, FOLDER, SubscriptionFetchRequest, folder_id};
use crate::{
    drop_input::DropItem,
    file_hash::sha256_hex,
    model::RssSourceInfo,
    subscription::{ParsedFeed, ParsedItem},
};
use std::time::Duration;

const CHANGING: &str = "subscription directory changed; retry after files settle";

/// 扫描期间目录还在变化，稍后重试即可，不是来源故障。
pub(crate) fn unsettled(error: &str) -> bool {
    matches!(error, "unstable" | CHANGING)
}

async fn settle() {
    tokio::time::sleep(Duration::from_secs(2)).await;
}

pub(super) async fn fetch(db: &Db, req: SubscriptionFetchRequest) -> Result<ParsedFeed, String> {
    let cfg = Config::parse(&req.provider_config)?;
    if req.provider_id == FOLDER {
        return folder_feed(db, &req.url, &cfg, "").await;
    }
    super::check_directory(&req.provider_id, &req.url)?;
    let list = || async {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if req.provider_id != super::FTP {
            return super::remote::scan(
                db,
                &req.url,
                cfg.credential_ref.as_deref().unwrap_or_default(),
                cfg.recursive,
            )
            .await;
        }
        let login = match &cfg.credential_ref {
            Some(id) => Some(db.login(id, &req.url).await?),
            None => None,
        };
        let proxy = req.proxy.is_active().then(|| req.proxy.clone());
        crate::ftp_downloader::list_directory(&req.url, proxy, login, cfg.recursive).await
    };
    let first = list().await?;
    settle().await;
    let second = list().await?;
    let previous: std::collections::HashMap<_, _> = first
        .iter()
        .map(|f| (&f.url, (&f.identity, &f.revision)))
        .collect();
    if first.len() != second.len()
        || second
            .iter()
            .any(|f| previous.get(&f.url) != Some(&(&f.identity, &f.revision)))
    {
        return Err("remoteChanged".into());
    }
    let items = second
        .into_iter()
        .map(|f| ParsedItem {
            guid: crate::ftp_downloader::ftp_version(&f),
            nested: f.nested,
            title: f.name,
            enclosure_url: f.url,
            enclosure_length: f.size,
            ..Default::default()
        })
        .collect();
    Ok(ParsedFeed {
        title: req.url,
        items,
        ..Default::default()
    })
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
async fn read(
    db: &Db,
    f: &super::Folder,
    cfg: &Config,
) -> Result<Vec<crate::subscription_folder::FolderFile>, String> {
    let data = db.subscriptions.data()?.to_owned();
    let f = f.clone();
    let recursive = cfg.recursive;
    let id = f.id.clone();
    let (files, paths) = tokio::task::spawn_blocking(move || {
        crate::subscription_folder::scan(
            f.path.as_ref(),
            f.save_dir.as_ref(),
            &data,
            &f.identity,
            recursive,
        )
    })
    .await
    .map_err(|_| DENIED)??;
    if recursive && cfg.watch {
        let mut watched = db.subscriptions.watch_dirs.lock().map_err(|_| DENIED)?;
        if watched.get(&id) != Some(&paths) {
            watched.insert(id, paths);
            db.subscriptions.changes.notify_one();
        }
    }
    Ok(files)
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
async fn entries(
    db: &Db,
    url: &str,
    cfg: &Config,
    session: &str,
    lookup: bool,
) -> Result<(ParsedFeed, std::collections::HashMap<String, DropItem>), String> {
    let id = folder_id(url)?;
    let f = db.folder(id, session).await?;
    let files = read(db, &f, cfg).await?;
    let mut feed = ParsedFeed {
        title: std::path::Path::new(&f.path)
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        ..Default::default()
    };
    let mut seen = std::collections::HashSet::new();
    let mut found = std::collections::HashMap::new();
    let mut skipped = 0usize;
    for file in files {
        if file.identity.is_empty() || file.revision.is_empty() {
            return Err(CHANGING.into());
        }
        if file.torrent && !cfg.allow_bt {
            continue;
        }
        // 与目录投递一致：坏文件和坏行只跳过自己，不能挡住同目录的其他内容。
        let Ok(lines) = crate::drop_input::parse(file.bytes, file.torrent) else {
            skipped += 1;
            continue;
        };
        for line in lines {
            let Ok(item) = line.item else {
                skipped += 1;
                continue;
            };
            if item.bt && !cfg.allow_bt {
                continue;
            }
            let guid = sha256_hex(format!("{id}\0{}", item.key).as_bytes());
            if !seen.insert(guid.clone()) {
                continue;
            }
            if seen.len() > 4096 {
                return Err("subscription directory exceeds item limit".into());
            }
            if lookup {
                found.insert(guid, item);
                continue;
            }
            let title = if item.bt {
                file.name.clone()
            } else {
                url::Url::parse(&item.url)
                    .ok()
                    .and_then(|u| {
                        u.path_segments()?
                            .next_back()
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                    })
                    .unwrap_or_else(|| file.name.clone())
            };
            feed.items.push(ParsedItem {
                enclosure_url: format!("folder-item://{guid}"),
                nested: file.nested,
                guid,
                title,
                ..Default::default()
            });
        }
    }
    if skipped > 0 {
        // Names and lines may contain credentials; the count is enough to explain a gap.
        tracing::warn!(skipped, "folder subscription skipped invalid entries");
    }
    db.folder(id, session).await?;
    Ok((feed, found))
}
#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
async fn entries(
    _: &Db,
    _: &str,
    _: &Config,
    _: &str,
    _: bool,
) -> Result<(ParsedFeed, std::collections::HashMap<String, DropItem>), String> {
    Err(DENIED.into())
}
async fn folder_feed(
    db: &Db,
    url: &str,
    cfg: &Config,
    session: &str,
) -> Result<ParsedFeed, String> {
    Ok(entries(db, url, cfg, session, false).await?.0)
}
impl Db {
    pub async fn preview_folder(
        &self,
        url: &str,
        raw: &str,
        session: &str,
        source_id: Option<&str>,
    ) -> Result<ParsedFeed, String> {
        self.check_subscription(FOLDER, url, raw, None, session, source_id)
            .await?;
        folder_feed(self, url, &Config::parse(raw)?, session).await
    }
}
pub(crate) async fn materialize(
    db: &Db,
    source: &RssSourceInfo,
) -> Result<std::collections::HashMap<String, DropItem>, String> {
    let cfg = Config::parse(&source.provider_config)?;
    Ok(entries(db, &source.url, &cfg, "", true).await?.1)
}
