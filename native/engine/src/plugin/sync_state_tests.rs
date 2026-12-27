//! 云同步 v2 的引擎层契约：卸载记录、安装来源、宽松设置写入。

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::Write;
use std::path::PathBuf;

use serde_json::json;

use super::consent_tests::{Fixture, ID, fixture, fxplug};
use super::{PluginError, REMOVAL_KEY_PREFIX, SOURCE_PRIVATE};
use crate::model::PluginInfo;

fn zip_of(manifest: serde_json::Value) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    writer.start_file("manifest.json", options).unwrap();
    writer.write_all(manifest.to_string().as_bytes()).unwrap();
    writer.finish().unwrap().into_inner()
}

fn settings_plugin(version: &str) -> Vec<u8> {
    zip_of(json!({
        "identity": ID, "name": "Demo", "version": version,
        "settings": [
            {"key": "quality", "title": "Quality", "type": "string", "widget": "select",
             "options": [{"value": "best", "label": "Best"}, {"value": "low", "label": "Low"}],
             "default": "best"},
            {"key": "limit", "title": "Limit", "type": "number", "min": 1, "max": 10},
            {"key": "note", "title": "Note", "type": "string"},
            {"key": "token", "title": "Token", "type": "string", "sync": false},
            {"key": "secret", "title": "Secret", "type": "string", "widget": "password"},
            {"key": "dir", "title": "Dir", "type": "string", "widget": "folder"},
        ]
    }))
}

fn pairs(entries: &[(&str, &str)]) -> Vec<(String, String)> {
    entries
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

fn now_ms() -> i64 {
    let elapsed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    i64::try_from(elapsed.as_millis()).unwrap()
}

async fn listed(f: &Fixture) -> PluginInfo {
    f.manager
        .list()
        .await
        .into_iter()
        .find(|p| p.identity == ID)
        .expect("plugin listed")
}

async fn config(f: &Fixture, key: &str) -> Option<String> {
    f.db.get_config(key).await.unwrap()
}

fn dev_dir(version: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("fluxdown-sync-dev-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("manifest.json"),
        json!({"identity": ID, "name": "Demo", "version": version}).to_string(),
    )
    .unwrap();
    dir
}

// ---------------------------------------------------------------------------
// 卸载记录
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn uninstall_leaves_a_record_outside_the_purged_namespace_and_install_clears_it() {
    let f = fixture().await;
    assert!(f.manager.removals().await.unwrap().is_empty());
    f.manager
        .install_from_zip(fxplug("1.0.0", &[]))
        .await
        .unwrap();
    assert!(f.manager.removals().await.unwrap().is_empty());

    let before = now_ms();
    f.manager.uninstall(ID).await.unwrap();
    let after = now_ms();

    let removals = f.manager.removals().await.unwrap();
    assert_eq!(
        removals.keys().map(String::as_str).collect::<Vec<_>>(),
        [ID]
    );
    let removed_at = removals[ID];
    assert!(
        (before..=after).contains(&removed_at),
        "{removed_at} not in {before}..={after}"
    );
    // `plugin.<id>.*` 已被 purge 清空，记录独立存活。
    assert!(
        f.db.list_config_with_prefix(&format!("plugin.{ID}."))
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        config(&f, &format!("{REMOVAL_KEY_PREFIX}{ID}"))
            .await
            .as_deref(),
        Some(removed_at.to_string().as_str())
    );

    // 失败的安装不动记录。
    assert!(
        f.manager
            .install_from_zip(b"not a zip".to_vec())
            .await
            .is_err()
    );
    assert_eq!(f.manager.removals().await.unwrap().len(), 1);

    // 重新安装撤销记录。
    f.manager
        .install_from_zip(fxplug("1.0.0", &[]))
        .await
        .unwrap();
    assert!(f.manager.removals().await.unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn market_and_private_installs_clear_the_removal_record_too() {
    let f = fixture().await;
    for install_private in [false, true] {
        f.manager
            .install_from_zip(fxplug("1.0.0", &[]))
            .await
            .unwrap();
        f.manager.uninstall(ID).await.unwrap();
        assert_eq!(f.manager.removals().await.unwrap().len(), 1);

        if install_private {
            f.manager
                .install_private_checked(fxplug("1.1.0", &[]), |_| Ok(()))
                .await
                .unwrap();
        } else {
            f.manager
                .install_from_zip_checked(fxplug("1.1.0", &[]), true, |_| Ok(()))
                .await
                .unwrap();
        }
        assert!(f.manager.removals().await.unwrap().is_empty());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dev_install_clears_the_removal_record() {
    let f = fixture().await;
    f.manager
        .install_from_zip(fxplug("1.0.0", &[]))
        .await
        .unwrap();
    f.manager.uninstall(ID).await.unwrap();
    assert_eq!(f.manager.removals().await.unwrap().len(), 1);

    let dir = dev_dir("1.0.0");
    f.manager.install_dev(&dir).await.unwrap();
    assert!(f.manager.removals().await.unwrap().is_empty());

    f.manager.uninstall(ID).await.unwrap();
    assert_eq!(f.manager.removals().await.unwrap().len(), 1);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn invalid_identity_uninstall_writes_no_record() {
    let f = fixture().await;
    let error = f.manager.uninstall("../evil").await.unwrap_err();
    assert!(
        matches!(error, PluginError::ManifestInvalid(_)),
        "{error:?}"
    );
    assert!(f.manager.removals().await.unwrap().is_empty());
    assert!(
        f.db.list_config_with_prefix(REMOVAL_KEY_PREFIX)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn removals_skips_corrupt_rows_and_keeps_every_valid_identity() {
    let f = fixture().await;
    for (identity, value) in [("a@one", "10"), ("b@two", "20"), ("c@bad", "yesterday")] {
        f.db.set_config(&format!("{REMOVAL_KEY_PREFIX}{identity}"), value)
            .await
            .unwrap();
    }
    // 前缀相似但不属于卸载记录的键不得混入。
    f.db.set_config("plugin.a@one.enabled", "true")
        .await
        .unwrap();
    let removals = f.manager.removals().await.unwrap();
    assert_eq!(
        removals.into_iter().collect::<Vec<_>>(),
        [("a@one".to_owned(), 10), ("b@two".to_owned(), 20)]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_upgrade_restores_origin_and_removal_record() {
    let f = fixture().await;
    f.manager
        .install_from_zip_checked(fxplug("1.0.0", &[]), true, |_| Ok(()))
        .await
        .unwrap();
    let removal_key = format!("{REMOVAL_KEY_PREFIX}{ID}");
    let origin_key = format!("plugin.{ID}.origin");
    f.db.set_config(&removal_key, "42").await.unwrap();

    // 新版本声明了不存在的 resolver 入口 → 加载失败 → 安装回滚。
    let bad = std::env::temp_dir().join(format!("fluxdown-sync-bad-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&bad).unwrap();
    std::fs::write(
        bad.join("manifest.json"),
        json!({
            "identity": ID, "name": "Demo", "version": "2.0.0",
            "resolvers": [{"match": {"urls": ["*://x.com/*"]}, "entry": "missing.js"}],
        })
        .to_string(),
    )
    .unwrap();
    assert!(f.manager.install_from_dir(&bad).await.is_err());
    std::fs::remove_dir_all(bad).unwrap();

    assert_eq!(config(&f, &origin_key).await.as_deref(), Some("market"));
    assert_eq!(config(&f, &removal_key).await.as_deref(), Some("42"));
    let info = listed(&f).await;
    assert_eq!(info.version, "1.0.0");
    assert_eq!(info.origin, "market");
}

// ---------------------------------------------------------------------------
// 安装来源
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn origin_follows_the_install_channel_and_leaves_source_semantics_alone() {
    let f = fixture().await;
    let origin_key = format!("plugin.{ID}.origin");
    let source_key = format!("plugin.{ID}.source");

    f.manager
        .install_from_zip(fxplug("1.0.0", &[]))
        .await
        .unwrap();
    let info = listed(&f).await;
    assert_eq!((info.origin.as_str(), info.source.as_str()), ("local", ""));
    assert_eq!(config(&f, &source_key).await, None);

    f.manager
        .install_from_zip_checked(fxplug("1.1.0", &[]), true, |_| Ok(()))
        .await
        .unwrap();
    let info = listed(&f).await;
    assert_eq!((info.origin.as_str(), info.source.as_str()), ("market", ""));
    assert_eq!(config(&f, &origin_key).await.as_deref(), Some("market"));

    f.manager
        .install_private_checked(fxplug("1.2.0", &[]), |_| Ok(()))
        .await
        .unwrap();
    let info = listed(&f).await;
    assert_eq!(
        (info.origin.as_str(), info.source.as_str()),
        ("private", SOURCE_PRIVATE)
    );
    assert_eq!(config(&f, &origin_key).await.as_deref(), Some("private"));
    assert_eq!(
        config(&f, &source_key).await.as_deref(),
        Some(SOURCE_PRIVATE)
    );

    // 本机包覆盖私有安装：来源与 origin 都回到本机。
    f.manager
        .install_from_zip(fxplug("1.3.0", &[]))
        .await
        .unwrap();
    let info = listed(&f).await;
    assert_eq!((info.origin.as_str(), info.source.as_str()), ("local", ""));
    assert_eq!(config(&f, &source_key).await, None);

    // 目录安装同属本机包。
    let src = dev_dir("1.4.0");
    f.manager.install_from_dir(&src).await.unwrap();
    assert_eq!(listed(&f).await.origin, "local");
    std::fs::remove_dir_all(src).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn installs_without_an_origin_record_are_legacy_unless_marked_private() {
    let f = fixture().await;
    let origin_key = format!("plugin.{ID}.origin");
    let source_key = format!("plugin.{ID}.source");
    f.manager
        .install_from_zip(fxplug("1.0.0", &[]))
        .await
        .unwrap();

    // 旧版安装：没有 origin 键。
    f.db.delete_config(&origin_key).await.unwrap();
    assert_eq!(listed(&f).await.origin, "legacy");
    // 损坏 / 未知值同样按 legacy 展示，不凭空升级为可同步来源。
    f.db.set_config(&origin_key, "dev").await.unwrap();
    assert_eq!(listed(&f).await.origin, "legacy");
    f.db.set_config(&origin_key, "bogus").await.unwrap();
    assert_eq!(listed(&f).await.origin, "legacy");

    // 旧私有安装：只有 `source=private`。
    f.db.delete_config(&origin_key).await.unwrap();
    f.db.set_config(&source_key, SOURCE_PRIVATE).await.unwrap();
    let info = listed(&f).await;
    assert_eq!(
        (info.origin.as_str(), info.source.as_str()),
        ("private", SOURCE_PRIVATE)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dev_copy_lists_as_dev_without_overwriting_the_installed_origin() {
    let f = fixture().await;
    f.manager
        .install_from_zip_checked(fxplug("1.0.0", &[]), true, |_| Ok(()))
        .await
        .unwrap();
    let origin_key = format!("plugin.{ID}.origin");

    let dir = dev_dir("1.0.1");
    f.manager.install_dev(&dir).await.unwrap();

    let dev = f
        .manager
        .list()
        .await
        .into_iter()
        .find(|p| p.identity == ID && p.dev_mode)
        .expect("dev copy listed");
    assert_eq!(dev.origin, "dev");
    assert_eq!(dev.source, "");
    // dev 副本不落库：已安装副本的来源记录原样保留。
    assert_eq!(config(&f, &origin_key).await.as_deref(), Some("market"));
    std::fs::remove_dir_all(dir).unwrap();
}

// ---------------------------------------------------------------------------
// 宽松设置写入
// ---------------------------------------------------------------------------

async fn values_of(f: &Fixture) -> std::collections::BTreeMap<String, String> {
    listed(f).await.settings_values.into_iter().collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lenient_update_writes_valid_keys_and_reports_each_rejection() {
    let f = fixture().await;
    f.manager
        .install_from_zip(settings_plugin("1.0.0"))
        .await
        .unwrap();

    let rejected = f
        .manager
        .update_settings_lenient(
            ID,
            &pairs(&[
                ("quality", "low"),
                ("limit", "99"),
                ("ghost", "x"),
                ("note", "hello"),
                ("quality", "worst"),
            ]),
        )
        .await
        .unwrap();
    assert_eq!(
        rejected.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(),
        ["limit", "ghost", "quality"]
    );
    assert!(rejected[0].1.contains("上限"), "{rejected:?}");
    assert!(rejected[1].1.contains("未知设置项"), "{rejected:?}");
    assert!(rejected[2].1.contains("不是合法选项"), "{rejected:?}");

    let values = values_of(&f).await;
    assert_eq!(values.get("quality").map(String::as_str), Some("low"));
    assert_eq!(values.get("note").map(String::as_str), Some("hello"));
    assert!(!values.contains_key("limit"));
    assert!(!values.contains_key("ghost"));
    assert_eq!(
        config(&f, &format!("plugin.{ID}.setting.limit")).await,
        None
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn strict_update_stays_all_or_nothing_and_shares_the_lenient_validation() {
    let f = fixture().await;
    f.manager
        .install_from_zip(settings_plugin("1.0.0"))
        .await
        .unwrap();
    f.manager
        .update_settings(ID, &pairs(&[("quality", "low")]))
        .await
        .unwrap();

    let error = f
        .manager
        .update_settings(ID, &pairs(&[("note", "kept?"), ("limit", "0")]))
        .await
        .unwrap_err();
    assert!(
        matches!(&error, PluginError::InvalidSetting { key, .. } if key == "limit"),
        "{error:?}"
    );
    let values = values_of(&f).await;
    assert_eq!(values.get("quality").map(String::as_str), Some("low"));
    assert!(
        !values.contains_key("note"),
        "strict mode must not partially write"
    );

    // 同一份输入走宽松模式：合法键落库，被拒原因与严格模式的错误一致。
    let rejected = f
        .manager
        .update_settings_lenient(ID, &pairs(&[("note", "kept"), ("limit", "0")]))
        .await
        .unwrap();
    assert_eq!(rejected.len(), 1);
    assert_eq!(rejected[0].0, "limit");
    assert!(
        matches!(&error, PluginError::InvalidSetting { message, .. } if *message == rejected[0].1),
        "{error:?} vs {rejected:?}"
    );
    assert_eq!(
        values_of(&f).await.get("note").map(String::as_str),
        Some("kept")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lenient_update_with_nothing_valid_writes_nothing_and_unknown_plugin_fails() {
    let f = fixture().await;
    f.manager
        .install_from_zip(settings_plugin("1.0.0"))
        .await
        .unwrap();

    let rejected = f
        .manager
        .update_settings_lenient(ID, &pairs(&[("limit", "0"), ("ghost", "1")]))
        .await
        .unwrap();
    assert_eq!(rejected.len(), 2);
    assert!(values_of(&f).await.is_empty());

    assert!(
        f.manager
            .update_settings_lenient(ID, &[])
            .await
            .unwrap()
            .is_empty()
    );

    let error = f
        .manager
        .update_settings_lenient("nobody@none", &pairs(&[("note", "x")]))
        .await
        .unwrap_err();
    assert!(matches!(error, PluginError::Runtime(_)), "{error:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn listed_settings_expose_which_fields_sync() {
    let f = fixture().await;
    f.manager
        .install_from_zip(settings_plugin("1.0.0"))
        .await
        .unwrap();
    let info = listed(&f).await;
    let synced: Vec<(&str, bool)> = info
        .settings
        .iter()
        .map(|field| (field.key.as_str(), field.is_synced()))
        .collect();
    assert_eq!(
        synced,
        [
            ("quality", true),
            ("limit", true),
            ("note", true),
            ("token", false),
            ("secret", false),
            ("dir", false),
        ]
    );
}
