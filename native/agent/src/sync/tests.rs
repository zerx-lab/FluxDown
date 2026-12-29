use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::get;
use fluxdown_protocol::{AgentEvent, CloudConnectionDto, CloudConnectionState, ErrorReason};
use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use super::catalog::{categories_to_wire, merge_categories_from_wire};
use super::observe::observe_daemon_config;
use super::{
    SyncItem, SyncOwner, SyncService, apply_pull, dirty_entries, mark_local_value, owner_for_key,
    seed_local_values,
};
use crate::state::{AgentState, CloudCredentials, PersistedSyncEntry, StateStore};

fn item(key: &str, value: Value, version: u64, device: &str) -> SyncItem {
    SyncItem {
        key: key.to_owned(),
        value,
        deleted: false,
        version,
        device_id: device.to_owned(),
        edited_at: None,
        device_name: None,
    }
}

fn dirty(value: Value) -> PersistedSyncEntry {
    PersistedSyncEntry {
        value,
        version: 1,
        dirty: true,
        deleted: false,
        edited_at_ms: None,
        last_device: None,
    }
}

#[test]
fn ownership_table_routes_daemon_agent_and_preferences_and_excludes_everything_else() {
    assert_eq!(
        owner_for_key("download.max_concurrent_tasks"),
        SyncOwner::Daemon
    );
    assert_eq!(owner_for_key("download.keep_awake"), SyncOwner::Agent);
    assert_eq!(
        owner_for_key("appearance.theme_mode"),
        SyncOwner::Preferences
    );
    assert_eq!(owner_for_key("custom_categories"), SyncOwner::Preferences);
    // 目录外键（含引擎学习键与设备本地偏好）永不同步。
    assert_eq!(owner_for_key("cdn_node_health"), SyncOwner::Excluded);
    assert_eq!(
        owner_for_key("ui.show_sidebar_devices"),
        SyncOwner::Excluded
    );
    assert_eq!(owner_for_key("totally.unknown"), SyncOwner::Excluded);
}

#[test]
fn dirty_local_value_wins_and_self_echo_only_confirms_equal_value() {
    let mut state = AgentState::default();
    state
        .sync_entries
        .insert("appearance.theme_mode".to_owned(), dirty(json!("dark")));
    apply_pull(
        &mut state,
        "device-1",
        vec![item("appearance.theme_mode", json!("light"), 2, "device-2")],
        &BTreeMap::new(),
    );
    assert_eq!(
        state.sync_entries["appearance.theme_mode"].value,
        json!("dark")
    );
    assert!(state.sync_entries["appearance.theme_mode"].dirty);
    assert!(
        !state
            .preferences
            .values
            .contains_key("appearance.theme_mode")
    );

    let report = apply_pull(
        &mut state,
        "device-1",
        vec![item("appearance.theme_mode", json!("dark"), 3, "device-1")],
        &BTreeMap::new(),
    );
    assert!(!state.sync_entries["appearance.theme_mode"].dirty);
    assert!(!report.prefs_changed);
}

#[test]
fn keys_outside_the_catalog_and_local_only_keys_are_never_applied() {
    let mut state = AgentState::default();
    state
        .sync_choices
        .insert("appearance.theme_mode".to_owned(), false);
    let report = apply_pull(
        &mut state,
        "device-1",
        vec![
            item("ui.show_sidebar_devices", json!(false), 1, "device-2"),
            item("appearance.theme_mode", json!("dark"), 2, "device-2"),
            item("general.locale", json!("zh"), 3, "device-2"),
        ],
        &BTreeMap::new(),
    );
    assert!(
        !state
            .preferences
            .values
            .contains_key("ui.show_sidebar_devices")
    );
    assert!(
        !state
            .preferences
            .values
            .contains_key("appearance.theme_mode")
    );
    assert_eq!(state.preferences.values["general.locale"], json!("zh"));
    assert_eq!(report.skipped.len(), 2);
    assert!(!state.sync_entries.contains_key("ui.show_sidebar_devices"));
}

#[test]
fn poison_pill_is_skipped_without_blocking_the_other_items() {
    let mut state = AgentState::default();
    let report = apply_pull(
        &mut state,
        "device-1",
        vec![
            // 校验失败（范围外 / 类型错）的条目被跳过……
            item(
                "download.max_concurrent_tasks",
                json!(999_999),
                1,
                "device-2",
            ),
            item("appearance.theme_mode", json!(42), 2, "device-2"),
            // ……后面的合法条目照常应用，daemon 键进入待写集合。
            item("general.locale", json!("en"), 3, "device-2"),
            item("download.default_segments", json!(8), 4, "device-2"),
        ],
        &BTreeMap::new(),
    );
    assert_eq!(state.preferences.values["general.locale"], json!("en"));
    assert_eq!(
        report.daemon_changes.get("default_segments"),
        Some(&"8".to_owned())
    );
    assert!(!report.daemon_changes.contains_key("max_concurrent_tasks"));
    assert!(
        !state
            .preferences
            .values
            .contains_key("appearance.theme_mode")
    );
    assert_eq!(report.skipped.len(), 2);
}

#[test]
fn echo_and_equal_values_do_not_patch_the_daemon_again() {
    let mut state = AgentState::default();
    let daemon = BTreeMap::from([("default_segments".to_owned(), "8".to_owned())]);
    // 本机回声。
    let echo = apply_pull(
        &mut state,
        "device-1",
        vec![item("download.default_segments", json!(8), 4, "device-1")],
        &daemon,
    );
    assert!(echo.daemon_changes.is_empty());
    // 别的设备写入的值与 daemon 当前值相同。
    let same = apply_pull(
        &mut state,
        "device-1",
        vec![item("download.default_segments", json!(8), 5, "device-2")],
        &daemon,
    );
    assert!(same.daemon_changes.is_empty());
    // 不同则需要写入。
    let different = apply_pull(
        &mut state,
        "device-1",
        vec![item("download.default_segments", json!(16), 6, "device-2")],
        &daemon,
    );
    assert_eq!(different.daemon_changes.len(), 1);
}

#[test]
fn tombstones_restore_defaults_for_preferences_and_daemon_keys() {
    let mut state = AgentState::default();
    state
        .preferences
        .values
        .insert("general.locale".to_owned(), json!("zh"));
    let mut locale = item("general.locale", Value::Null, 5, "device-2");
    locale.deleted = true;
    let mut segments = item("download.default_segments", Value::Null, 6, "device-2");
    segments.deleted = true;
    let report = apply_pull(
        &mut state,
        "device-1",
        vec![locale, segments],
        &BTreeMap::from([("default_segments".to_owned(), "8".to_owned())]),
    );
    assert!(!state.preferences.values.contains_key("general.locale"));
    assert_eq!(
        report
            .daemon_changes
            .get("default_segments")
            .map(String::as_str),
        Some(fluxdown_protocol::daemon_config_default("default_segments"))
    );
    assert!(state.sync_entries["general.locale"].deleted);
}

#[test]
fn first_sync_seeds_local_values_missing_from_the_cloud_but_never_local_only_keys() {
    let mut state = AgentState::default();
    state
        .preferences
        .values
        .insert("appearance.theme_mode".to_owned(), json!("dark"));
    state
        .preferences
        .values
        .insert("general.locale".to_owned(), json!("zh"));
    state
        .preferences
        .values
        .insert("ui.show_sidebar_devices".to_owned(), json!(false));
    state
        .sync_choices
        .insert("general.locale".to_owned(), false);
    let daemon = BTreeMap::from([("default_segments".to_owned(), "4".to_owned())]);
    // 云端已经有 theme_mode：不播种覆盖。
    let remote_keys = ["appearance.theme_mode".to_owned()].into_iter().collect();
    seed_local_values(&mut state, &remote_keys, &daemon, false, false);
    let seeded = dirty_entries(&state);
    assert!(!seeded.contains_key("appearance.theme_mode"));
    assert!(
        !seeded.contains_key("general.locale"),
        "local-only keys are not seeded"
    );
    assert!(
        !seeded.contains_key("ui.show_sidebar_devices"),
        "device-local keys never sync"
    );
    assert_eq!(seeded["download.default_segments"].value, json!(4));
}

#[test]
fn resync_re_dirties_existing_entries_the_cloud_lost() {
    let mut state = AgentState::default();
    state.sync_entries.insert(
        "general.locale".to_owned(),
        PersistedSyncEntry {
            value: json!("zh"),
            version: 3,
            dirty: false,
            deleted: false,
            edited_at_ms: None,
            last_device: None,
        },
    );
    seed_local_values(
        &mut state,
        &Default::default(),
        &BTreeMap::new(),
        true,
        false,
    );
    assert!(state.sync_entries["general.locale"].dirty);
}

#[test]
fn observing_daemon_config_marks_edits_from_any_write_path_but_not_echoes() {
    let mut state = AgentState::default();
    let base = BTreeMap::from([("default_segments".to_owned(), "4".to_owned())]);
    // 首次观察只建立影子。
    assert!(!observe_daemon_config(&mut state, &base, 1));
    assert!(state.sync_entries.is_empty());
    // 其他写入路径（CLI / REST / daemon.config.patch）改了 daemon：标脏。
    let edited = BTreeMap::from([("default_segments".to_owned(), "8".to_owned())]);
    assert!(observe_daemon_config(&mut state, &edited, 2));
    let entry = &state.sync_entries["download.default_segments"];
    assert!(entry.dirty);
    assert_eq!(entry.value, json!(8));
    assert_eq!(entry.edited_at_ms, Some(2));
    // 应用云端值后的回声：条目已是该值，不再标脏。
    state.sync_entries.clear();
    state.sync_entries.insert(
        "download.default_segments".to_owned(),
        PersistedSyncEntry {
            value: json!(16),
            version: 3,
            ..PersistedSyncEntry::default()
        },
    );
    let echoed = BTreeMap::from([("default_segments".to_owned(), "16".to_owned())]);
    assert!(!observe_daemon_config(&mut state, &echoed, 3));
    assert!(!state.sync_entries["download.default_segments"].dirty);
    // 本机不同步的键（未确认代次的第 2 代项）只跟踪影子。
    let proxy = BTreeMap::from([
        ("default_segments".to_owned(), "16".to_owned()),
        ("proxy_mode".to_owned(), "manual".to_owned()),
    ]);
    assert!(!observe_daemon_config(&mut state, &proxy, 4));
    assert!(!state.sync_entries.contains_key("proxy.mode"));
}

#[test]
fn rejoining_with_prefer_local_marks_the_local_value_dirty_with_a_fresh_edit_time() {
    let mut state = AgentState::default();
    state
        .preferences
        .values
        .insert("general.locale".to_owned(), json!("zh"));
    let daemon = BTreeMap::from([("default_segments".to_owned(), "12".to_owned())]);
    mark_local_value(&mut state, "general.locale", &daemon, 50);
    mark_local_value(&mut state, "download.default_segments", &daemon, 50);
    // 本机没有值的偏好不标脏。
    mark_local_value(&mut state, "appearance.theme_mode", &daemon, 50);
    assert_eq!(state.sync_entries["general.locale"].value, json!("zh"));
    assert_eq!(
        state.sync_entries["download.default_segments"].value,
        json!(12)
    );
    assert!(
        state
            .sync_entries
            .values()
            .all(|entry| entry.dirty && entry.edited_at_ms == Some(50))
    );
    assert!(!state.sync_entries.contains_key("appearance.theme_mode"));
}

#[test]
fn observed_proxy_rules_never_carry_userinfo() {
    let mut state = AgentState {
        sync_ack_generation: fluxdown_protocol::SYNC_CATALOG_GENERATION,
        ..AgentState::default()
    };
    state.sync_choices.insert("proxy.rules".to_owned(), true);
    assert!(!observe_daemon_config(&mut state, &BTreeMap::new(), 1));
    let rules = BTreeMap::from([(
        "proxy_rules".to_owned(),
        r#"[{"id":"a","action":"custom","proxy":"socks5://u:p@h:1080"}]"#.to_owned(),
    )]);
    assert!(observe_daemon_config(&mut state, &rules, 2));
    let wire = state.sync_entries["proxy.rules"].value.as_str().unwrap();
    assert!(wire.contains("socks5://h:1080"));
    assert!(!wire.contains("u:p@"));
}

/// 代理地址 / 组件镜像地址的本机值可能带账号密码(userinfo):推送值剥离它,拉取时按同一端点回填本机值,
/// 变更记录不留带账号密码的旧值。
#[test]
fn credentialed_proxy_and_mirror_urls_never_leave_the_device_and_come_back_from_the_local_value() {
    let proxy = "http://user:pw@proxy.example:3128";
    let socks = "socks5://user:pw@relay.example:1080";
    let cases = [
        (
            "proxy.protocol_http",
            "proxy_protocol_http",
            proxy,
            "http://proxy.example:3128",
            "http://other.example:8080",
        ),
        (
            "proxy.protocol_ftp",
            "proxy_protocol_ftp",
            proxy,
            "http://proxy.example:3128",
            "http://other.example:8080",
        ),
        (
            "proxy.protocol_hls",
            "proxy_protocol_hls",
            proxy,
            "http://proxy.example:3128",
            "http://other.example:8080",
        ),
        (
            "proxy.protocol_dash",
            "proxy_protocol_dash",
            proxy,
            "http://proxy.example:3128",
            "http://other.example:8080",
        ),
        (
            "proxy.protocol_bt",
            "proxy_protocol_bt",
            socks,
            "socks5://relay.example:1080",
            "socks5://other.example:1081",
        ),
        (
            "proxy.protocol_ed2k",
            "proxy_protocol_ed2k",
            socks,
            "socks5://relay.example:1080",
            "socks5://other.example:1081",
        ),
        (
            "general.component_mirror_base",
            "component_mirror_base",
            "https://user:pw@mirror.example/base",
            "https://mirror.example/base",
            "https://other.example/base",
        ),
    ];
    let fresh = |key: &str| {
        let mut state = AgentState {
            sync_ack_generation: fluxdown_protocol::SYNC_CATALOG_GENERATION,
            sync_pulled: true,
            ..AgentState::default()
        };
        state.sync_choices.insert(key.to_owned(), true);
        state
    };
    for (key, storage, local, stripped, other) in cases {
        let daemon = BTreeMap::from([(storage.to_owned(), local.to_owned())]);

        // 观察到的本机编辑:线上值不带账号密码。
        let mut state = fresh(key);
        assert!(!observe_daemon_config(&mut state, &BTreeMap::new(), 1));
        assert!(observe_daemon_config(&mut state, &daemon, 2), "{key}");
        let pushed = dirty_entries(&state);
        assert_eq!(pushed[key].value, json!(stripped), "{key}");
        assert!(
            !super::catalog::push_item(key, &pushed[key])
                .to_string()
                .contains("pw"),
            "{key}"
        );

        // 首次播种与「以本机为准」同样不带账号密码。
        let mut seeded = fresh(key);
        seed_local_values(&mut seeded, &Default::default(), &daemon, false, false);
        assert_eq!(dirty_entries(&seeded)[key].value, json!(stripped), "{key}");
        let mut preferred = fresh(key);
        mark_local_value(&mut preferred, key, &daemon, 5);
        assert_eq!(
            dirty_entries(&preferred)[key].value,
            json!(stripped),
            "{key}"
        );

        // 云端值与本机同一端点:回填本机账号密码,不产生 daemon 写入。
        let mut pulled = fresh(key);
        let report = apply_pull(
            &mut pulled,
            "device-1",
            vec![item(key, json!(stripped), 5, "device-2")],
            &daemon,
        );
        assert!(
            report.daemon_changes.is_empty(),
            "{key}: the local userinfo is restored"
        );

        // 云端换了端点:写入云端值,变更记录不留带账号密码的旧值,也不可撤销。
        let mut changed = fresh(key);
        let report = apply_pull(
            &mut changed,
            "device-1",
            vec![item(key, json!(other), 6, "device-2")],
            &daemon,
        );
        assert_eq!(report.daemon_changes[storage], other, "{key}");
        assert_eq!(report.daemon_history.len(), 1, "{key}");
        let record = &report.daemon_history[0];
        assert_eq!(record.change, "changed", "{key}");
        assert!(record.previous.is_none() && !record.revertible, "{key}");
        assert!(
            !serde_json::to_string(record)
                .expect("history json")
                .contains("pw"),
            "{key}"
        );
    }
}

#[test]
fn proxy_rule_changes_are_recorded_as_changed_without_the_old_value() {
    let mut state = AgentState {
        sync_ack_generation: fluxdown_protocol::SYNC_CATALOG_GENERATION,
        sync_pulled: true,
        ..AgentState::default()
    };
    state.sync_choices.insert("proxy.rules".to_owned(), true);
    let daemon = BTreeMap::from([(
        "proxy_rules".to_owned(),
        r#"[{"id":"a","action":"custom","proxy":"socks5://u:p@h:1080"}]"#.to_owned(),
    )]);
    let report = apply_pull(
        &mut state,
        "device-1",
        vec![item(
            "proxy.rules",
            json!(r#"[{"id":"a","action":"custom","proxy":"socks5://other:1080"}]"#),
            5,
            "device-2",
        )],
        &daemon,
    );
    assert_eq!(report.daemon_history.len(), 1);
    let record = &report.daemon_history[0];
    assert_eq!(record.change, "changed");
    assert!(record.previous.is_none() && !record.revertible);
}

#[test]
fn oversized_old_values_are_not_kept_in_the_change_history() {
    let ocean = fluxdown_protocol::custom_theme_key("ocean").expect("theme key");
    let mut state = AgentState {
        sync_pulled: true,
        ..AgentState::default()
    };
    state
        .preferences
        .values
        .insert(ocean.clone(), theme_text(&"x".repeat(8 * 1024)));
    apply_pull(
        &mut state,
        "device-1",
        vec![item(&ocean, theme_text("Ocean"), 5, "device-2")],
        &BTreeMap::new(),
    );
    let record = &state.sync_collections.history[0];
    assert_eq!(record.change, "changed");
    assert!(
        record.previous.is_none() && !record.revertible,
        "an 8 KB theme is not kept as a private old value"
    );
}

#[test]
fn local_edits_clear_the_remote_device_that_last_wrote_the_entry() {
    let mut state = AgentState::default();
    let base = BTreeMap::from([("default_segments".to_owned(), "4".to_owned())]);
    assert!(!observe_daemon_config(&mut state, &base, 1));
    state.sync_entries.insert(
        "download.default_segments".to_owned(),
        PersistedSyncEntry {
            value: json!(4),
            version: 3,
            last_device: Some("device-2".to_owned()),
            ..PersistedSyncEntry::default()
        },
    );
    let edited = BTreeMap::from([("default_segments".to_owned(), "8".to_owned())]);
    assert!(observe_daemon_config(&mut state, &edited, 2));
    assert_eq!(
        state.sync_entries["download.default_segments"].last_device,
        None
    );

    state.sync_entries.insert(
        "general.locale".to_owned(),
        PersistedSyncEntry {
            value: json!("en"),
            version: 3,
            last_device: Some("device-2".to_owned()),
            ..PersistedSyncEntry::default()
        },
    );
    state
        .preferences
        .values
        .insert("general.locale".to_owned(), json!("zh"));
    mark_local_value(&mut state, "general.locale", &edited, 3);
    assert_eq!(state.sync_entries["general.locale"].last_device, None);

    // 回声确认的是本机自己的编辑。
    state.sync_entries.insert(
        "general.locale".to_owned(),
        PersistedSyncEntry {
            value: json!("zh"),
            version: 3,
            dirty: true,
            last_device: Some("device-2".to_owned()),
            ..PersistedSyncEntry::default()
        },
    );
    apply_pull(
        &mut state,
        "device-1",
        vec![item("general.locale", json!("zh"), 4, "device-1")],
        &BTreeMap::new(),
    );
    assert_eq!(state.sync_entries["general.locale"].last_device, None);
}

/// 旧 `local_only_keys` 迁入逐项选择只做一次;之后的取消不会被旧列表复活。
#[test]
fn legacy_local_only_keys_migrate_into_the_per_item_choices_once() {
    let mut state = AgentState::default();
    state.sync.local_only_keys = vec!["general.locale".to_owned()];
    state.refresh_sync_projection();
    assert_eq!(state.sync_choices.get("general.locale"), Some(&false));
    assert!(state.sync_choices_migrated);
    assert!(state.sync_is_local("general.locale"));
    assert!(
        state
            .sync
            .local_only_keys
            .iter()
            .any(|key| key == "general.locale")
    );

    state.sync_choices.insert("general.locale".to_owned(), true);
    state.refresh_sync_projection();
    assert!(!state.sync_is_local("general.locale"));
    assert!(
        !state
            .sync
            .local_only_keys
            .iter()
            .any(|key| key == "general.locale")
    );
}

/// 同步目录扩展后新项立即按目录默认值参与同步(代理类仍默认本机专属),下一轮先整盘拉取一次,无需确认。
#[tokio::test]
async fn an_extended_catalog_syncs_new_items_and_pulls_everything_once() {
    let harness = Harness::new("catalog_generation", |state| {
        state.sync.enabled = true;
        state.sync.revision = 5;
        state.sync_pulled = true;
        state.sync_ack_generation = 0;
        state.refresh_sync_projection();
    })
    .await;
    {
        let state = harness.state.lock().await;
        assert!(!state.sync_is_local("desktop.notify_on_fail"));
        assert!(state.sync_is_local("proxy.mode"));
        assert!(state.sync_is_local("proxy.rules"));
    }

    harness.service.sync_once().await.expect("sync once");
    // 先从旧水位探测删除,再整盘拉取。
    assert_eq!(*harness.mock.pull_since.lock().await, vec![5, 0]);
    assert_eq!(
        harness.state.lock().await.sync_ack_generation,
        fluxdown_protocol::SYNC_CATALOG_GENERATION
    );
    harness.finish().await;
}

/// 重新加入同步要等进行中的一轮同步收尾:否则它收尾时写回的水位会盖掉这里的重置。
#[tokio::test]
async fn rejoin_waits_for_the_round_in_flight() {
    let harness = Harness::new("rejoin_gate", |state| {
        state.sync.enabled = true;
        state.sync.revision = 5;
        state.sync_pulled = true;
    })
    .await;
    let round = harness.service.gate.lock().await;
    let wait = std::time::Duration::from_millis(100);
    assert!(
        tokio::time::timeout(
            wait,
            harness.service.set_local_only(
                &["general.locale".to_owned()],
                false,
                fluxdown_protocol::SyncPrefer::Cloud,
            ),
        )
        .await
        .is_err()
    );
    {
        let state = harness.state.lock().await;
        assert_eq!(state.sync.revision, 5);
        assert!(state.sync_pulled);
    }
    drop(round);
    harness.finish().await;
}

/// 集合成员键只由集合引擎写:偏好写入口不能借 `null` 推出墓碑(绕过卸载记录与批量删除闸门)。
#[tokio::test]
async fn preference_writes_cannot_address_collection_members() {
    let harness = Harness::new("mark_local_collection", |state| state.sync.enabled = true).await;
    for key in [
        fluxdown_protocol::sync_collections::member_key(
            fluxdown_protocol::sync_collections::PLUGINS_SCOPE,
            "a@b",
        ),
        fluxdown_protocol::sync_collections::RSS_SOURCES_SCOPE.to_owned(),
    ] {
        let result = harness
            .service
            .mark_local(key.clone(), Value::Null, true)
            .await;
        assert!(
            matches!(result, Err(super::SyncError::InvalidValue(_))),
            "{key}"
        );
    }
    let state = harness.state.lock().await;
    assert!(state.sync_entries.is_empty());
    assert!(state.preferences.values.is_empty());
    drop(state);
    harness.finish().await;
}

#[test]
fn dirty_entries_exclude_local_only_and_out_of_catalog_keys() {
    let mut state = AgentState::default();
    state
        .sync_choices
        .insert("general.locale".to_owned(), false);
    for key in [
        "general.locale",
        "ui.show_sidebar_devices",
        "appearance.theme_mode",
    ] {
        state.sync_entries.insert(key.to_owned(), dirty(json!("x")));
    }
    let keys = dirty_entries(&state).into_keys().collect::<Vec<_>>();
    assert_eq!(keys, ["appearance.theme_mode"]);
}

fn theme_text(name: &str) -> Value {
    json!(format!(r#"{{"meta":{{"name":"{name}"}}}}"#))
}

/// 主题逐个成键：首次播种逐个上云，云端增删按键应用；整组本机专属时成员键既不推送也不应用，
/// 集合范围键本身即便出现在云端也不落成偏好。
#[test]
fn custom_themes_sync_per_theme_and_follow_the_collection_local_only_switch() {
    let ocean = fluxdown_protocol::custom_theme_key("ocean").expect("key");
    let nord = fluxdown_protocol::custom_theme_key("nord-square").expect("key");
    let rose = fluxdown_protocol::custom_theme_key("rose").expect("key");
    let mut state = AgentState::default();
    state
        .preferences
        .values
        .insert(ocean.clone(), theme_text("Ocean"));
    state
        .preferences
        .values
        .insert(nord.clone(), theme_text("Nord"));
    let remote_keys = [nord.clone()].into_iter().collect();
    seed_local_values(&mut state, &remote_keys, &BTreeMap::new(), false, false);
    let seeded = dirty_entries(&state);
    assert_eq!(seeded[&ocean].value, theme_text("Ocean"));
    assert!(
        !seeded.contains_key(&nord),
        "the cloud copy is not overwritten"
    );
    assert!(!seeded.contains_key(fluxdown_protocol::CUSTOM_THEMES_KEY));

    let mut gone = item(&nord, Value::Null, 5, "device-2");
    gone.deleted = true;
    let report = apply_pull(
        &mut state,
        "device-1",
        vec![
            gone,
            item(&rose, theme_text("Rose"), 6, "device-2"),
            item(
                fluxdown_protocol::CUSTOM_THEMES_KEY,
                theme_text("Root"),
                7,
                "device-2",
            ),
        ],
        &BTreeMap::new(),
    );
    assert!(report.prefs_changed);
    assert!(!state.preferences.values.contains_key(&nord));
    assert_eq!(state.preferences.values[&rose], theme_text("Rose"));
    assert!(
        !state
            .preferences
            .values
            .contains_key(fluxdown_protocol::CUSTOM_THEMES_KEY)
    );

    state
        .sync_choices
        .insert(fluxdown_protocol::CUSTOM_THEMES_KEY.to_owned(), false);
    assert!(
        dirty_entries(&state).is_empty(),
        "local-only members are not pushed"
    );
    apply_pull(
        &mut state,
        "device-1",
        vec![item(&rose, theme_text("Rose 2"), 8, "device-2")],
        &BTreeMap::new(),
    );
    assert_eq!(state.preferences.values[&rose], theme_text("Rose"));
}

#[test]
fn categories_are_pushed_without_save_dir_and_pulled_keeping_the_local_one() {
    let local = json!([
        {"id": "video", "name": "Video", "saveDir": "/mnt/video"},
        {"id": "docs", "name": "Docs", "saveDir": ""}
    ]);
    let wire = categories_to_wire(&local).expect("wire");
    assert!(
        wire.as_array()
            .expect("array")
            .iter()
            .all(|category| category.get("saveDir").is_none())
    );

    let remote = json!([
        {"id": "video", "name": "Movies"},
        {"id": "new", "name": "Fresh", "saveDir": "/other/machine"}
    ]);
    let merged = merge_categories_from_wire(&remote, Some(&local)).expect("merged");
    let merged = merged.as_array().expect("array");
    assert_eq!(merged[0]["name"], "Movies");
    assert_eq!(merged[0]["saveDir"], "/mnt/video", "local saveDir survives");
    assert!(
        merged[1].get("saveDir").is_none(),
        "another device's directory is dropped"
    );

    // 本机偏好是 JSON 字符串时保持字符串形态。
    let local_string = Value::String(local.to_string());
    let merged = merge_categories_from_wire(&remote, Some(&local_string)).expect("merged string");
    assert!(merged.is_string());
    assert!(merge_categories_from_wire(&json!("nope"), None).is_err());
}

// ───────────────────────── 需要 FluxCloud mock 的流程 ─────────────────────────

#[derive(Default)]
struct SyncMockState {
    pulls: AtomicUsize,
    events: AtomicUsize,
    push_revision: AtomicUsize,
    pushes: Mutex<Vec<Value>>,
    /// 推送响应里的 `conflicts`（云端判负、返回胜出现值的条目）。
    push_conflicts: Mutex<Vec<Value>>,
    pull_status: Mutex<Option<(StatusCode, Value)>>,
    pull_items: Mutex<Vec<Value>>,
    /// 每次拉取请求的 `since`。
    pull_since: Mutex<Vec<u64>>,
    /// `since > 0` 的拉取响应(水位重置后整拉前的探测);缺省与整拉相同。
    probe_pull: Mutex<Option<Value>>,
    pull_barrier: Mutex<Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>>,
    /// `true`：SSE 发出首个事件后保持连接不再有数据（长连接）；否则发完即断（触发重连）。
    hold_open: std::sync::atomic::AtomicBool,
}

async fn mock_pull(
    State(state): State<Arc<SyncMockState>>,
    axum::extract::Query(query): axum::extract::Query<BTreeMap<String, String>>,
) -> axum::response::Response {
    let since = query
        .get("since")
        .and_then(|since| since.parse::<u64>().ok())
        .unwrap_or(0);
    state.pull_since.lock().await.push(since);
    state.pulls.fetch_add(1, Ordering::SeqCst);
    let barrier = state.pull_barrier.lock().await.clone();
    if let Some((started, release)) = barrier {
        started.notify_one();
        release.notified().await;
    }
    if let Some((status, body)) = state.pull_status.lock().await.clone() {
        return (status, axum::Json(body)).into_response();
    }
    if since > 0
        && let Some(body) = state.probe_pull.lock().await.clone()
    {
        return axum::Json(body).into_response();
    }
    let items = state.pull_items.lock().await.clone();
    axum::Json(json!({"revision": 7, "resync": false, "items": items})).into_response()
}

async fn mock_push(
    State(state): State<Arc<SyncMockState>>,
    axum::Json(body): axum::Json<Value>,
) -> impl IntoResponse {
    state.pushes.lock().await.push(body);
    let revision = match state.push_revision.load(Ordering::SeqCst) {
        0 => 9,
        value => value,
    };
    let conflicts = state.push_conflicts.lock().await.clone();
    axum::Json(json!({"revision": revision, "conflicts": conflicts}))
}

async fn mock_events(
    State(state): State<Arc<SyncMockState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    assert_eq!(
        headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok()),
        Some("Bearer access")
    );
    state.events.fetch_add(1, Ordering::SeqCst);
    let first = axum::body::Bytes::from_static(b"data: {\"revision\":7}\n\n");
    let body = if state.hold_open.load(Ordering::SeqCst) {
        axum::body::Body::from_stream(
            futures_util::stream::once(std::future::ready(Ok::<_, std::convert::Infallible>(
                first,
            )))
            .chain(futures_util::stream::pending()),
        )
    } else {
        axum::body::Body::from(first)
    };
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/event-stream")],
        body,
    )
}

#[tokio::test]
async fn old_sync_event_cannot_resample_reopened_same_uid() {
    let harness = Harness::new("sync_event_epoch", |state| state.sync.enabled = true).await;
    let epoch = harness.service.cloud.request_epoch();
    let credentials = harness.state.lock().await.credentials.clone();
    harness.service.cloud.clear_session().await.expect("logout");
    {
        let mut state = harness.state.lock().await;
        state.credentials = credentials;
        state.bind_account(Some("u1"));
        state.sync.enabled = true;
        state.sync.revision = 99;
    }
    assert!(
        harness
            .service
            .handle_sse_line(b"data: {\"revision\":7}\n", epoch)
            .await
            .is_err()
    );
    assert_eq!(harness.mock.pulls.load(Ordering::SeqCst), 0);
    assert_eq!(harness.state.lock().await.sync.revision, 99);
    harness.finish().await;
}

#[tokio::test]
async fn old_sync_response_and_error_cannot_modify_reopened_account() {
    let harness = Harness::new("sync_epoch", |state| state.sync.enabled = true).await;
    let epoch = harness.service.cloud.request_epoch();
    let credentials = harness.state.lock().await.credentials.clone();
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    *harness.mock.pull_barrier.lock().await = Some((started.clone(), release.clone()));
    let request = harness.service.sync_once();
    let replace = async {
        started.notified().await;
        harness.service.cloud.clear_session().await.expect("logout");
        let mut state = harness.state.lock().await;
        // Reopening the same UID is a different epoch too (UID-only guards
        // cannot distinguish this logout/login ABA).
        state.credentials = credentials;
        state.bind_account(Some("u1"));
        state.sync.revision = 99;
        state.sync.last_error = None;
        drop(state);
        release.notify_one();
    };
    let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(request, replace)
    })
    .await
    .expect("barrier completes");
    let error = result.expect_err("old pull rejected");
    harness.service.record_error(&error, epoch).await;
    let state = harness.state.lock().await;
    assert_eq!(state.sync.revision, 99);
    assert!(state.sync.last_error.is_none());
    assert!(!state.sync_pulled);
    drop(state);
    harness.finish().await;
}

struct Harness {
    service: Arc<SyncService>,
    state: Arc<Mutex<AgentState>>,
    store: Arc<StateStore>,
    mock: Arc<SyncMockState>,
    dir: std::path::PathBuf,
}

impl Harness {
    async fn new(label: &str, configure: impl FnOnce(&mut AgentState)) -> Self {
        Self::build(label, configure, None).await
    }

    /// 带脚本化 daemon 入口的装配:`ready` 为 `false` 时 daemon 快照尚未载入(未连上 daemon)。
    async fn build(
        label: &str,
        configure: impl FnOnce(&mut AgentState),
        daemon: Option<(Arc<dyn super::DaemonRpc>, bool)>,
    ) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind sync mock");
        let address = listener.local_addr().expect("sync mock address");
        let mock = Arc::new(SyncMockState::default());
        let app = Router::new()
            .route("/api/v1/sync/items", get(mock_pull).put(mock_push))
            .route("/api/v1/sync/events", get(mock_events))
            .with_state(mock.clone());
        tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve sync mock");
        });
        let dir = std::env::temp_dir().join(format!(
            "fluxdown_sync_{label}_{}_{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let store = Arc::new(
            StateStore::open(dir.clone())
                .await
                .expect("sync state store"),
        );
        let session = serde_json::from_value(json!({
            "user": { "id": "u1", "email": "user@example.com" },
            "device": { "id": "row1", "deviceId": "device-1" }
        }))
        .expect("session dto");
        let mut initial = AgentState {
            device_id: "device-1".to_owned(),
            account_uid: Some("u1".to_owned()),
            credentials: Some(CloudCredentials {
                access_token: "access".to_owned(),
                refresh_token: "refresh".to_owned(),
                expires_at_unix: i64::MAX,
                session: Some(session),
                issuer: String::new(),
            }),
            ..Default::default()
        };
        configure(&mut initial);
        store.save(&initial).await.expect("save sync state");
        let state = Arc::new(Mutex::new(initial));
        let cloud_client = crate::cloud::CloudClient::new(
            format!("http://{address}"),
            state.clone(),
            store.clone(),
        )
        .expect("sync cloud client");
        // 配置 revision 保持 0:从没改过设置的设备同样已就绪。
        let snapshot = fluxdown_protocol::AgentSnapshot {
            daemon_connected: daemon.as_ref().is_some_and(|(_, ready)| *ready),
            ..fluxdown_protocol::AgentSnapshot::default()
        };
        let events = crate::event_hub::AgentEventHub::new(snapshot);
        let mut service = SyncService::new(
            crate::cloud::CloudApi::new(cloud_client),
            Arc::new(crate::daemon_client::DaemonClient::disconnected()),
            events,
            state.clone(),
            store.clone(),
        );
        if let Some((rpc, _)) = daemon {
            service = service.with_rpc(rpc);
        }
        // 固定成发布版号:本地构建的版本对 `minAppVersion` 从宽放行。
        service.app_version = "1.0.0";
        let service = Arc::new(service);
        Self {
            service,
            state,
            store,
            mock,
            dir,
        }
    }

    async fn wait_until(
        &self,
        what: &str,
        condition: impl Fn(&AgentState, &SyncMockState) -> bool,
    ) {
        tokio::time::timeout(std::time::Duration::from_secs(8), async {
            loop {
                {
                    let state = self.state.lock().await;
                    if condition(&state, &self.mock) {
                        return;
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for: {what}"));
    }

    async fn finish(self) {
        let Self {
            service,
            state,
            store,
            dir,
            ..
        } = self;
        drop(service);
        drop(state);
        drop(store);
        if let Err(error) = tokio::fs::remove_dir_all(&dir).await {
            tracing::warn!(path = %dir.display(), error = %error, "could not remove sync test directory");
        }
    }
}

#[tokio::test]
async fn enabled_worker_reconnects_authenticated_sse_after_disconnect() {
    let harness = Harness::new("reconnect", |state| state.sync.enabled = true).await;
    let cancel = CancellationToken::new();
    let worker = tokio::spawn(harness.service.clone().run(cancel.clone()));
    let mock = harness.mock.clone();
    // 断开后按真实的 `RETRY_DELAYS[0]`（5s）退避重连；超时须留足余量，避免慢 CI 偶发超时。
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        while mock.pulls.load(Ordering::SeqCst) < 2 || mock.events.load(Ordering::SeqCst) < 2 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("sync worker reconnected SSE");
    cancel.cancel();
    worker.await.expect("join sync worker");
    harness.finish().await;
}

#[tokio::test]
async fn login_enables_sync_by_default_unless_the_user_turned_it_off() {
    let harness = Harness::new("auto_enable", |_| {}).await;
    harness.mock.hold_open.store(true, Ordering::SeqCst);
    let cancel = CancellationToken::new();
    let worker = tokio::spawn(harness.service.clone().run(cancel.clone()));
    harness
        .wait_until("sync enabled and connected after login", |state, _| {
            state.sync.enabled && state.sync.connected
        })
        .await;
    assert!(
        harness
            .state
            .lock()
            .await
            .sync
            .last_synced_at_unix_ms
            .is_some()
    );
    cancel.cancel();
    worker.await.expect("join worker");
    harness.finish().await;

    let disabled = Harness::new("stays_off", |state| state.sync_user_disabled = true).await;
    let cancel = CancellationToken::new();
    let worker = tokio::spawn(disabled.service.clone().run(cancel.clone()));
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    assert!(!disabled.state.lock().await.sync.enabled);
    assert_eq!(disabled.mock.pulls.load(Ordering::SeqCst), 0);
    cancel.cancel();
    worker.await.expect("join worker");
    disabled.finish().await;
}

#[tokio::test]
async fn disabling_takes_effect_immediately_while_the_sse_stream_is_alive() {
    let harness = Harness::new("disable_live", |state| state.sync.enabled = true).await;
    // 长连接：SSE 之后一直沉默。
    harness.mock.hold_open.store(true, Ordering::SeqCst);
    let cancel = CancellationToken::new();
    let worker = tokio::spawn(harness.service.clone().run(cancel.clone()));
    harness
        .wait_until("sync connected", |state, _| state.sync.connected)
        .await;
    harness
        .service
        .set_enabled(false)
        .await
        .expect("disable sync");
    harness
        .wait_until("sync stopped", |state, _| !state.sync.connected)
        .await;
    let pulls = harness.mock.pulls.load(Ordering::SeqCst);
    // 关闭之后本地编辑不再触发任何云端往返。
    harness
        .service
        .mark_local("appearance.theme_mode".to_owned(), json!("dark"), false)
        .await
        .expect("local edit");
    tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
    assert_eq!(harness.mock.pulls.load(Ordering::SeqCst), pulls);
    assert!(harness.state.lock().await.sync_user_disabled);
    cancel.cancel();
    worker.await.expect("join worker");
    harness.finish().await;
}

#[tokio::test]
async fn untrusted_device_halts_automatic_retries_and_reports_the_reason() {
    let harness = Harness::new("halt", |state| state.sync.enabled = true).await;
    *harness.mock.pull_status.lock().await = Some((
        StatusCode::FORBIDDEN,
        json!({"code": "sync_device_untrusted", "message": "device is not trusted"}),
    ));
    let cancel = CancellationToken::new();
    let worker = tokio::spawn(harness.service.clone().run(cancel.clone()));
    harness
        .wait_until("halted", |state, _| state.sync.halted)
        .await;
    {
        let state = harness.state.lock().await;
        assert_eq!(
            state.sync.last_error_reason,
            Some(ErrorReason::DeviceUntrusted)
        );
        assert!(!state.sync.connected);
    }
    let pulls = harness.mock.pulls.load(Ordering::SeqCst);
    tokio::time::sleep(std::time::Duration::from_millis(800)).await;
    assert_eq!(
        harness.mock.pulls.load(Ordering::SeqCst),
        pulls,
        "no automatic retry while halted"
    );

    // 用户重新启用后恢复。SSE 保持长连接：否则 `connected` 只在发完即断的一瞬为真，
    // 10ms 轮询可能错过，下一次重连又落在退避之后而超时。
    harness.mock.hold_open.store(true, Ordering::SeqCst);
    *harness.mock.pull_status.lock().await = None;
    harness.service.set_enabled(true).await.expect("re-enable");
    harness
        .wait_until("recovered", |state, _| {
            !state.sync.halted && state.sync.connected
        })
        .await;
    cancel.cancel();
    worker.await.expect("join worker");
    harness.finish().await;
}

#[tokio::test]
async fn online_device_limit_never_halts_and_resumes_when_the_remote_channel_connects() {
    let harness = Harness::new("online_limit", |state| state.sync.enabled = true).await;
    *harness.mock.pull_status.lock().await = Some((
        StatusCode::FORBIDDEN,
        json!({"code": "online_device_limit", "message": "too many online devices"}),
    ));
    let cancel = CancellationToken::new();
    let worker = tokio::spawn(harness.service.clone().run(cancel.clone()));
    harness
        .wait_until("limit recorded", |state, _| {
            state.sync.last_error_reason == Some(ErrorReason::OnlineDeviceLimit)
        })
        .await;
    {
        let state = harness.state.lock().await;
        assert!(!state.sync.halted, "the online limit must not halt sync");
        assert!(!state.sync.connected);
    }
    let pulls = harness.mock.pulls.load(Ordering::SeqCst);
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert_eq!(
        harness.mock.pulls.load(Ordering::SeqCst),
        pulls,
        "retries wait a fixed 30s instead of escalating or spinning"
    );

    // 名额让出：本机任务通道连上的瞬间立即恢复，不必等满 30 秒。
    harness.mock.hold_open.store(true, Ordering::SeqCst);
    *harness.mock.pull_status.lock().await = None;
    harness
        .service
        .events
        .publish(AgentEvent::CloudConnectionChanged(CloudConnectionDto {
            state: CloudConnectionState::Connected,
            last_error: None,
            last_error_reason: None,
        }));
    harness
        .wait_until("recovered", |state, _| {
            state.sync.connected && state.sync.last_error_reason.is_none()
        })
        .await;
    cancel.cancel();
    worker.await.expect("join worker");
    harness.finish().await;
}

#[tokio::test]
async fn manual_reconnect_request_ends_the_online_limit_wait() {
    let harness = Harness::new("online_limit_kick", |state| state.sync.enabled = true).await;
    *harness.mock.pull_status.lock().await = Some((
        StatusCode::FORBIDDEN,
        json!({"code": "online_device_limit", "message": "too many online devices"}),
    ));
    let cancel = CancellationToken::new();
    let worker = tokio::spawn(harness.service.clone().run(cancel.clone()));
    harness
        .wait_until("limit recorded", |state, _| {
            state.sync.last_error_reason == Some(ErrorReason::OnlineDeviceLimit)
        })
        .await;
    harness.mock.hold_open.store(true, Ordering::SeqCst);
    *harness.mock.pull_status.lock().await = None;
    harness.service.request_reconnect();
    harness
        .wait_until("recovered", |state, _| state.sync.connected)
        .await;
    cancel.cancel();
    worker.await.expect("join worker");
    harness.finish().await;
}

#[tokio::test]
async fn push_carries_base_version_and_edit_time_and_conflicts_are_applied_clean() {
    let harness = Harness::new("push_conflicts", |state| {
        state.sync.enabled = true;
        state.sync.revision = 5;
        state.sync_pulled = true;
        state
            .preferences
            .values
            .insert("appearance.theme_mode".to_owned(), json!("dark"));
        state.sync_entries.insert(
            "appearance.theme_mode".to_owned(),
            PersistedSyncEntry {
                value: json!("dark"),
                version: 3,
                dirty: true,
                deleted: false,
                edited_at_ms: Some(1_000),
                last_device: None,
            },
        );
        state.sync_entries.insert(
            "general.locale".to_owned(),
            PersistedSyncEntry {
                value: json!("zh"),
                version: 0,
                dirty: true,
                deleted: false,
                edited_at_ms: None,
                last_device: None,
            },
        );
    })
    .await;
    *harness.mock.push_conflicts.lock().await = vec![json!({
        "key": "appearance.theme_mode",
        "value": "light",
        "deleted": false,
        "version": 5,
        "deviceId": "device-2",
        "editedAt": 2_000
    })];
    harness.service.sync_now().await.expect("sync now");

    let pushes = harness.mock.pushes.lock().await.clone();
    assert_eq!(pushes.len(), 1);
    let items = pushes[0]["items"].as_array().expect("items");
    let find = |key: &str| {
        items
            .iter()
            .find(|item| item["key"] == key)
            .unwrap_or_else(|| panic!("{key} pushed"))
    };
    let theme = find("appearance.theme_mode");
    assert_eq!(theme["baseVersion"], 3);
    assert_eq!(theme["editedAt"], 1_000);
    assert_eq!(theme["deleted"], false);
    assert!(
        theme.get("version").is_none(),
        "legacy `version` is not sent"
    );
    let locale = find("general.locale");
    assert_eq!(locale["baseVersion"], 0);
    assert!(
        locale.get("editedAt").is_none(),
        "seeded entries have no real edit time"
    );

    let state = harness.state.lock().await;
    let theme = &state.sync_entries["appearance.theme_mode"];
    assert_eq!(theme.value, json!("light"));
    assert!(!theme.dirty);
    assert_eq!(theme.version, 5);
    assert_eq!(theme.edited_at_ms, Some(2_000));
    assert_eq!(
        state.preferences.values["appearance.theme_mode"],
        json!("light"),
        "the winning cloud value replaces the rejected local edit"
    );
    assert!(!state.sync_entries["general.locale"].dirty);
    assert!(state.sync.dirty_keys.is_empty());
    drop(state);
    harness.finish().await;
}

#[tokio::test]
async fn local_edits_record_an_edit_time_and_keep_the_base_version() {
    let harness = Harness::new("edit_time", |state| {
        state.sync.enabled = true;
        state.sync_entries.insert(
            "appearance.theme_mode".to_owned(),
            PersistedSyncEntry {
                value: json!("light"),
                version: 4,
                dirty: false,
                deleted: false,
                edited_at_ms: Some(10),
                last_device: None,
            },
        );
    })
    .await;
    let before = super::now_unix_ms();
    harness
        .service
        .mark_local("appearance.theme_mode".to_owned(), json!("dark"), false)
        .await
        .expect("mark local");
    let after = super::now_unix_ms();
    let state = harness.state.lock().await;
    let entry = &state.sync_entries["appearance.theme_mode"];
    assert!(entry.dirty);
    assert_eq!(
        entry.version, 4,
        "the base version is the last cloud version seen"
    );
    let edited_at = entry.edited_at_ms.expect("edit time recorded");
    assert!((before..=after).contains(&edited_at));
    drop(state);
    harness.finish().await;
}

#[test]
fn pull_keeps_the_base_version_of_dirty_entries_and_records_remote_edit_time() {
    let mut state = AgentState::default();
    state
        .sync_entries
        .insert("appearance.theme_mode".to_owned(), dirty(json!("dark")));
    apply_pull(
        &mut state,
        "device-1",
        vec![item("appearance.theme_mode", json!("light"), 7, "device-2")],
        &BTreeMap::new(),
    );
    let theme = &state.sync_entries["appearance.theme_mode"];
    assert!(theme.dirty);
    assert_eq!(
        theme.version, 1,
        "base version must not jump past unseen cloud edits"
    );

    let mut locale = item("general.locale", json!("zh"), 2, "device-2");
    locale.edited_at = Some(42);
    apply_pull(&mut state, "device-1", vec![locale], &BTreeMap::new());
    assert_eq!(state.sync_entries["general.locale"].edited_at_ms, Some(42));
}

#[test]
fn legacy_persisted_entries_without_an_edit_time_still_load() {
    let entry = serde_json::from_value::<PersistedSyncEntry>(
        json!({"value": "x", "version": 2, "dirty": true, "deleted": false}),
    )
    .expect("legacy entry");
    assert_eq!(entry.edited_at_ms, None);
    assert_eq!(entry.version, 2);
}

#[tokio::test]
async fn network_failures_report_cloud_unreachable() {
    // 指向一个已关闭端口。
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind port");
    let address = listener.local_addr().expect("address");
    drop(listener);
    let dir = std::env::temp_dir().join(format!(
        "fluxdown_sync_unreachable_{}_{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    let store = Arc::new(StateStore::open(dir.clone()).await.expect("store"));
    let session = serde_json::from_value(json!({
        "user": { "id": "u1", "email": "user@example.com" },
        "device": { "id": "row1", "deviceId": "device-1" }
    }))
    .expect("session dto");
    let state = Arc::new(Mutex::new(AgentState {
        device_id: "device-1".to_owned(),
        account_uid: Some("u1".to_owned()),
        sync: fluxdown_protocol::SyncStatusDto {
            enabled: true,
            ..Default::default()
        },
        credentials: Some(CloudCredentials {
            access_token: "access".to_owned(),
            refresh_token: "refresh".to_owned(),
            expires_at_unix: i64::MAX,
            session: Some(session),
            issuer: String::new(),
        }),
        ..Default::default()
    }));
    let service = SyncService::new(
        crate::cloud::CloudApi::new(
            crate::cloud::CloudClient::new(
                format!("http://{address}"),
                state.clone(),
                store.clone(),
            )
            .expect("client"),
        ),
        Arc::new(crate::daemon_client::DaemonClient::disconnected()),
        crate::event_hub::AgentEventHub::new(fluxdown_protocol::AgentSnapshot::default()),
        state,
        store.clone(),
    );
    let error = service.sync_once().await.expect_err("nothing is listening");
    assert_eq!(error.reason(), Some(ErrorReason::CloudUnreachable));
    assert!(!error.halts(), "network failures retry automatically");
    drop(service);
    drop(store);
    if let Err(error) = tokio::fs::remove_dir_all(&dir).await {
        tracing::warn!(path = %dir.display(), error = %error, "could not remove unreachable sync test directory");
    }
}

#[tokio::test]
async fn a_pull_seeds_and_pushes_local_values_and_skips_cloud_items_outside_the_catalog() {
    let harness = Harness::new("seed_push", |state| {
        state.sync.enabled = true;
        state
            .preferences
            .values
            .insert("appearance.theme_mode".to_owned(), json!("dark"));
    })
    .await;
    *harness.mock.pull_items.lock().await = vec![
        json!({"key": "ui.show_sidebar_devices", "value": false, "version": 1, "deviceId": "device-2"}),
        json!({"key": "general.locale", "value": "zh", "version": 2, "deviceId": "device-2"}),
    ];
    harness.service.sync_now().await.expect("sync now");
    let state = harness.state.lock().await;
    assert!(
        !state
            .preferences
            .values
            .contains_key("ui.show_sidebar_devices")
    );
    assert_eq!(state.preferences.values["general.locale"], json!("zh"));
    assert_eq!(
        state.sync.revision, 7,
        "a push revision more than one past the pull keeps the pull watermark"
    );
    assert!(state.sync.dirty_keys.is_empty());
    drop(state);
    let pushes = harness.mock.pushes.lock().await.clone();
    assert_eq!(pushes.len(), 1);
    let pushed_keys = pushes[0]["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter_map(|item| item["key"].as_str())
        .collect::<Vec<_>>();
    assert!(
        pushed_keys.contains(&"appearance.theme_mode"),
        "unsynced local value is seeded"
    );
    assert!(!pushed_keys.contains(&"ui.show_sidebar_devices"));
    assert!(
        !pushed_keys.contains(&"general.locale"),
        "echo of a fresh cloud item is not re-pushed"
    );
    harness.finish().await;
}

/// 主题逐个成键后首次播种可能超过云端单批 128 条：分批推送且全部确认。
#[tokio::test]
async fn many_custom_themes_are_pushed_in_batches_within_the_cloud_item_limit() {
    let harness = Harness::new("theme_batches", |state| {
        state.sync.enabled = true;
        for index in 0..140 {
            let key = fluxdown_protocol::custom_theme_key(&format!("theme-{index}")).expect("key");
            state
                .preferences
                .values
                .insert(key, theme_text(&index.to_string()));
        }
    })
    .await;
    harness.mock.push_revision.store(8, Ordering::SeqCst);
    harness.service.sync_now().await.expect("sync now");
    let pushes = harness.mock.pushes.lock().await.clone();
    let sizes = pushes
        .iter()
        .map(|body| body["items"].as_array().map_or(0, Vec::len))
        .collect::<Vec<_>>();
    assert_eq!(sizes, [128, 12]);
    let state = harness.state.lock().await;
    assert!(state.sync.dirty_keys.is_empty());
    assert_eq!(
        state.sync.revision, 8,
        "both batches confirm the same contiguous revision"
    );
    drop(state);
    let error = harness
        .service
        .mark_local(
            fluxdown_protocol::CUSTOM_THEMES_KEY.to_owned(),
            theme_text("Root"),
            false,
        )
        .await
        .expect_err("the collection key carries no value");
    assert!(matches!(error, super::SyncError::InvalidValue(_)));
    harness.finish().await;
}

#[tokio::test]
async fn a_push_revision_right_after_the_pull_fast_forwards_the_watermark() {
    let harness = Harness::new("push_fast_forward", |state| {
        state.sync.enabled = true;
        state
            .preferences
            .values
            .insert("appearance.theme_mode".to_owned(), json!("dark"));
    })
    .await;
    harness.mock.push_revision.store(8, Ordering::SeqCst);
    harness.service.sync_now().await.expect("sync now");
    assert_eq!(harness.state.lock().await.sync.revision, 8);
    harness.finish().await;
}

#[tokio::test]
async fn a_previous_accounts_dirty_keys_are_stashed_and_never_pushed_to_the_new_account() {
    let harness = Harness::new("account_switch", |state| {
        state.sync.enabled = true;
        state.sync.revision = 20;
        state.sync_pulled = true;
        state
            .sync_entries
            .insert("appearance.theme_mode".to_owned(), dirty(json!("dark")));
        // 同步状态属于 u1，而当前登录会话已经是 u2。
        if let Some(session) = state
            .credentials
            .as_mut()
            .and_then(|credentials| credentials.session.as_mut())
        {
            session.user.id = "u2".to_owned();
        }
    })
    .await;
    harness.service.sync_now().await.expect("sync as u2");
    assert!(
        harness.mock.pushes.lock().await.is_empty(),
        "u1's dirty key must not be pushed to u2"
    );
    let state = harness.state.lock().await;
    assert_eq!(state.account_uid.as_deref(), Some("u2"));
    assert_eq!(state.sync.revision, 7, "u2 starts from its own watermark");
    assert!(state.sync_stash["u1"].entries["appearance.theme_mode"].dirty);
    assert_eq!(state.sync_stash["u1"].revision, 20);
    drop(state);
    harness.finish().await;
}

#[tokio::test]
async fn set_local_only_validates_keys_and_stops_pushing_them() {
    let harness = Harness::new("local_only", |state| state.sync.enabled = true).await;
    let unknown = harness
        .service
        .set_local_only(
            &["ui.show_sidebar_devices".to_owned()],
            true,
            fluxdown_protocol::SyncPrefer::Cloud,
        )
        .await;
    assert!(matches!(unknown, Err(super::SyncError::UnknownKey(_))));

    harness
        .service
        .mark_local("general.locale".to_owned(), json!("zh"), false)
        .await
        .expect("local edit");
    assert_eq!(
        harness.state.lock().await.sync.dirty_keys,
        ["general.locale"]
    );
    let status = harness
        .service
        .set_local_only(
            &["general.locale".to_owned()],
            true,
            fluxdown_protocol::SyncPrefer::Cloud,
        )
        .await
        .expect("mark local only");
    assert!(
        status
            .local_only_keys
            .iter()
            .any(|key| key == "general.locale")
    );
    // 第 2 代项无需确认即按目录默认值同步。
    assert!(
        !status
            .local_only_keys
            .iter()
            .any(|key| key == "desktop.notify_on_fail")
    );
    assert!(
        status.dirty_keys.is_empty(),
        "pending edit of a local-only key is dropped"
    );

    // 之后的编辑只在本机生效。
    harness
        .service
        .mark_local("general.locale".to_owned(), json!("en"), false)
        .await
        .expect("edit after local-only");
    {
        let state = harness.state.lock().await;
        assert_eq!(state.preferences.values["general.locale"], json!("en"));
        assert!(state.sync.dirty_keys.is_empty());
    }
    harness.service.sync_now().await.expect("sync");
    let pushed = harness.mock.pushes.lock().await.clone();
    assert!(pushed.iter().all(|body| {
        body["items"]
            .as_array()
            .is_some_and(|items| items.iter().all(|item| item["key"] != "general.locale"))
    }));

    // 取消本机专属：下一轮全量重拉。
    harness.state.lock().await.sync.revision = 42;
    let status = harness
        .service
        .set_local_only(
            &["general.locale".to_owned()],
            false,
            fluxdown_protocol::SyncPrefer::Cloud,
        )
        .await
        .expect("rejoin sync");
    assert!(
        !status
            .local_only_keys
            .iter()
            .any(|key| key == "general.locale")
    );
    assert_eq!(status.revision, 0);
    harness.finish().await;
}

#[tokio::test]
async fn off_catalog_keys_are_stored_locally_but_never_become_sync_entries() {
    let harness = Harness::new("off_catalog", |_| {}).await;
    harness
        .service
        .mark_local("ui.show_sidebar_devices".to_owned(), json!(false), false)
        .await
        .expect("device-local preference");
    let state = harness.state.lock().await;
    assert_eq!(
        state.preferences.values["ui.show_sidebar_devices"],
        json!(false)
    );
    assert!(state.sync_entries.is_empty());
    assert!(state.sync.dirty_keys.is_empty());
    drop(state);
    harness.finish().await;
}

#[tokio::test]
async fn restoring_a_default_creates_a_tombstone_that_is_pushed() {
    let harness = Harness::new("tombstone", |state| state.sync.enabled = true).await;
    harness
        .service
        .mark_local("general.locale".to_owned(), json!("zh"), false)
        .await
        .expect("set");
    harness
        .service
        .mark_local("general.locale".to_owned(), Value::Null, true)
        .await
        .expect("restore default");
    assert!(
        !harness
            .state
            .lock()
            .await
            .preferences
            .values
            .contains_key("general.locale")
    );
    harness.service.sync_now().await.expect("sync");
    let pushes = harness.mock.pushes.lock().await.clone();
    let item = pushes[0]["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|item| item["key"] == "general.locale")
        .cloned()
        .expect("tombstone pushed");
    assert_eq!(item["deleted"], true);
    harness.finish().await;
}

/// 客户端靠写入返回的 revision 判断在途写入何时被事件确认：返回值必须恰好是携带
/// 本次写入的 `PreferencesChanged` 的 revision，且严格单调。
#[tokio::test]
async fn preference_writes_return_the_revision_of_the_event_that_carries_them() {
    let harness = Harness::new("write_revision", |_| {}).await;
    let (mut events, _) = harness.service.events.subscribe_and_snapshot();
    let mut next_preferences = async || loop {
        let frame = events.recv().await.expect("event");
        if let fluxdown_protocol::ServiceEvent::Agent(
            fluxdown_protocol::AgentEvent::PreferencesChanged(prefs),
        ) = frame.event.clone()
        {
            return prefs;
        }
    };

    let synced = harness
        .service
        .mark_local("general.locale".to_owned(), json!("zh"), false)
        .await
        .expect("synced write");
    let event = next_preferences().await;
    assert_eq!(event.revision, synced);
    assert_eq!(event.values["general.locale"], json!("zh"));

    let local = harness
        .service
        .set_local_preference("desktop.window.main".to_owned(), json!({ "w": 1 }), false)
        .await
        .expect("local write");
    assert!(local > synced);
    let event = next_preferences().await;
    assert_eq!(event.revision, local);
    assert_eq!(event.values["desktop.window.main"], json!({ "w": 1 }));
    harness.finish().await;
}

/// 集合同步(RSS / Webhook / 插件)、待处理、变更记录与覆盖 / 恢复。
mod collection_sync {
    use std::sync::Mutex as StdMutex;

    use fluxdown_protocol::sync_collections::{
        PLUGINS_SCOPE, RSS_SOURCES_SCOPE, WEBHOOK_ENDPOINTS_SCOPE, member_key,
    };
    use fluxdown_protocol::{
        ApplicationErrorCode, RpcErrorData, SyncAcceptPendingParams, SyncCollectionPolicyDto,
        SyncIncoming, SyncPendingKind, SyncScopeItemKind, SyncScopeItemState, method,
    };
    use serde_json::{Value, json};

    use super::*;
    use crate::state::{HistoryRecord, SyncMemberRecord};
    use crate::sync::DaemonRpc;

    /// 脚本化 daemon:记录调用,按方法返回固定响应。
    #[derive(Default)]
    struct FakeDaemon {
        calls: StdMutex<Vec<(String, Value)>>,
        sources: StdMutex<Vec<Value>>,
        plugins: StdMutex<Option<Vec<Value>>>,
        removals: StdMutex<BTreeMap<String, i64>>,
        /// daemon 配置 `(revision, values)`。
        config: StdMutex<(u64, BTreeMap<String, String>)>,
        /// 接下来要拒绝的 `daemon.config.patch` 次数(模拟 revision 冲突)。
        conflicts: StdMutex<u32>,
        market: StdMutex<Vec<Value>>,
        /// 市场安装后插件待授权的权限。
        install_consent: StdMutex<Vec<String>>,
        /// 返回 `Unavailable` 的方法名(模拟 daemon 暂时读 / 写不了)。
        failing: StdMutex<Option<String>>,
    }

    impl FakeDaemon {
        fn called(&self, name: &str) -> Vec<Value> {
            self.calls
                .lock()
                .expect("calls lock")
                .iter()
                .filter(|(method, _)| method == name)
                .map(|(_, params)| params.clone())
                .collect()
        }
    }

    #[async_trait::async_trait]
    impl DaemonRpc for FakeDaemon {
        async fn rpc(&self, method: &str, params: Option<Value>) -> Result<Value, RpcErrorData> {
            let params = params.unwrap_or(Value::Null);
            self.calls
                .lock()
                .expect("calls lock")
                .push((method.to_owned(), params.clone()));
            if self.failing.lock().expect("failing").as_deref() == Some(method) {
                return Err(RpcErrorData::new(ApplicationErrorCode::Unavailable, true));
            }
            let unsupported = || RpcErrorData::new(ApplicationErrorCode::Unsupported, false);
            match method {
                method::DAEMON_RSS_LIST_SOURCES => {
                    Ok(Value::Array(self.sources.lock().expect("sources").clone()))
                }
                method::DAEMON_PLUGIN_LIST => self
                    .plugins
                    .lock()
                    .expect("plugins")
                    .clone()
                    .map(Value::Array)
                    .ok_or_else(unsupported),
                method::DAEMON_PLUGIN_REMOVALS => {
                    match self.plugins.lock().expect("plugins").as_ref() {
                        Some(_) => Ok(
                            json!({ "removals": self.removals.lock().expect("removals").clone() }),
                        ),
                        None => Err(unsupported()),
                    }
                }
                method::DAEMON_PLUGIN_MARKET_LIST => {
                    Ok(Value::Array(self.market.lock().expect("market").clone()))
                }
                method::DAEMON_PLUGIN_MARKET_INSTALL => {
                    let consent = self.install_consent.lock().expect("consent").clone();
                    if let Some(list) = self.plugins.lock().expect("plugins").as_mut() {
                        let identity = params["pluginId"].clone();
                        list.retain(|plugin| plugin["identity"] != identity);
                        let mut plugin =
                            plugin_dto(identity.as_str().unwrap_or_default(), "market");
                        plugin["version"] = params["version"].clone();
                        plugin["consentPending"] = json!(consent);
                        list.push(plugin);
                    }
                    Ok(json!({ "ok": true }))
                }
                method::DAEMON_PLUGIN_SET_ENABLED => {
                    if let Some(list) = self.plugins.lock().expect("plugins").as_mut() {
                        for plugin in list
                            .iter_mut()
                            .filter(|plugin| plugin["identity"] == params["identity"])
                        {
                            plugin["enabled"] = params["enabled"].clone();
                        }
                    }
                    Ok(json!({ "ok": true }))
                }
                method::DAEMON_CONFIG_GET => {
                    let (revision, values) = self.config.lock().expect("config").clone();
                    Ok(json!({ "revision": revision, "values": values }))
                }
                method::DAEMON_CONFIG_PATCH => {
                    let mut config = self.config.lock().expect("config");
                    let mut conflicts = self.conflicts.lock().expect("conflicts");
                    if *conflicts > 0 {
                        *conflicts -= 1;
                        config.0 += 1;
                        return Err(RpcErrorData::new(ApplicationErrorCode::Conflict, false));
                    }
                    if params["expectedRevision"] != json!(config.0) {
                        return Err(RpcErrorData::new(ApplicationErrorCode::Conflict, false));
                    }
                    if let Some(values) = params["values"].as_object() {
                        for (key, value) in values {
                            config
                                .1
                                .insert(key.clone(), value.as_str().unwrap_or_default().to_owned());
                        }
                    }
                    config.0 += 1;
                    Ok(json!({ "ok": true }))
                }
                _ => Ok(json!({ "ok": true })),
            }
        }
    }

    fn rss_wire(id: &str, url: Option<&str>, needs: &[&str]) -> Value {
        let mut wire = json!({
            "v": 1, "source_id": id, "name": format!("Feed {id}"), "enabled": true,
            "interval_minutes": 30
        });
        if let Some(url) = url {
            wire["url"] = json!(url);
        }
        wire["needs"] = json!(needs);
        wire
    }

    fn cloud_entry(value: Value, version: u64) -> PersistedSyncEntry {
        PersistedSyncEntry {
            value,
            version,
            dirty: false,
            deleted: false,
            edited_at_ms: Some(1),
            last_device: Some("device-2".to_owned()),
        }
    }

    async fn harness(
        label: &str,
        daemon: &Arc<FakeDaemon>,
        ready: bool,
        configure: impl FnOnce(&mut AgentState),
    ) -> Harness {
        Harness::build(
            label,
            |state| {
                state.sync.enabled = true;
                state.sync_ack_generation = fluxdown_protocol::SYNC_CATALOG_GENERATION;
                configure(state);
            },
            Some((daemon.clone() as Arc<dyn DaemonRpc>, ready)),
        )
        .await
    }

    async fn reconcile(harness: &Harness) {
        let epoch = harness.service.cloud.request_epoch();
        harness
            .service
            .reconcile_collections(epoch, "u1")
            .await
            .expect("reconcile collections");
    }

    #[tokio::test]
    async fn clean_rss_member_is_created_with_its_id_and_without_device_fields() {
        let daemon = Arc::new(FakeDaemon::default());
        let key = member_key(RSS_SOURCES_SCOPE, "s1");
        let entry_key = key.clone();
        let harness = harness("rss_create", &daemon, true, move |state| {
            state.sync_entries.insert(
                entry_key,
                cloud_entry(rss_wire("s1", Some("https://example.com/feed.xml"), &[]), 3),
            );
        })
        .await;
        reconcile(&harness).await;
        let created = daemon.called(method::DAEMON_RSS_CREATE_SOURCE);
        assert_eq!(created.len(), 1);
        assert_eq!(created[0]["sourceId"], json!("s1"));
        assert_eq!(created[0]["url"], json!("https://example.com/feed.xml"));
        for field in [
            "cookies",
            "proxyUrl",
            "saveDir",
            "position",
            "queueId",
            "syncedPosition",
        ] {
            assert!(created[0].get(field).is_none(), "{field}");
        }
        let state = harness.state.lock().await;
        assert!(state.sync_collections.pending.is_empty());
        assert_eq!(state.sync_collections.history[0].change, "added");
        drop(state);
        harness.finish().await;
    }

    #[tokio::test]
    async fn pulled_rss_positions_are_applied_when_creating_sources() {
        let daemon = Arc::new(FakeDaemon::default());
        let harness = harness("rss_pulled", &daemon, true, |_| {}).await;
        let feeds = [("s2", None), ("s1", Some(1)), ("s0", Some(0))];
        {
            let mut state = harness.state.lock().await;
            let items = feeds
                .into_iter()
                .map(|(id, position)| {
                    let mut wire = rss_wire(id, Some("https://example.com/feed.xml"), &[]);
                    if let Some(position) = position {
                        wire["position"] = json!(position);
                    }
                    item(&member_key(RSS_SOURCES_SCOPE, id), wire, 3, "device-2")
                })
                .collect();
            let report = apply_pull(&mut state, "device-1", items, &BTreeMap::new());
            assert!(report.skipped.is_empty(), "{:?}", report.skipped);
        }
        reconcile(&harness).await;
        let created = daemon.called(method::DAEMON_RSS_CREATE_SOURCE);
        assert_eq!(created.len(), 3);
        // 旧记录应在带顺序的记录全部落地后走默认追加。
        assert_eq!(created[2]["sourceId"], json!("s2"));
        assert!(created[2].get("syncedPosition").is_none());
        for (id, position) in feeds {
            let request = created
                .iter()
                .find(|request| request["sourceId"] == id)
                .expect("source is created");
            if let Some(position) = position {
                assert_eq!(request["syncedPosition"], json!(position));
            }
        }
        harness.finish().await;
    }

    #[tokio::test]
    async fn a_local_rss_reorder_event_wakes_sync_and_pushes_member_positions() {
        let daemon = Arc::new(FakeDaemon::default());
        let url = "https://example.com/feed.xml";
        let sources = [("s1", 0), ("s2", 1)].map(|(id, position)| {
            json!({
                "sourceId": id, "name": format!("Feed {id}"), "enabled": true,
                "intervalMinutes": 30, "url": url, "position": position
            })
        });
        *daemon.sources.lock().expect("sources") = sources.to_vec();
        let harness = harness("rss_reorder_push", &daemon, true, |state| {
            state.sync.revision = 7;
            state.sync_pulled = true;
            for (id, position) in [("s1", 0), ("s2", 1)] {
                let key = member_key(RSS_SOURCES_SCOPE, id);
                let mut wire = rss_wire(id, Some(url), &[]);
                wire["position"] = json!(position);
                state
                    .sync_entries
                    .insert(key.clone(), cloud_entry(wire.clone(), 3));
                state.sync_collections.members.insert(
                    key,
                    SyncMemberRecord {
                        shadow: wire,
                        applied_version: 3,
                        adopt_next: false,
                    },
                );
            }
        })
        .await;
        let cancel = CancellationToken::new();
        let observer = tokio::spawn(harness.service.clone().observe_daemon(cancel.clone()));
        let wait_for_wake = || {
            tokio::time::timeout(
                std::time::Duration::from_secs(5),
                harness.service.wake.notified(),
            )
        };
        wait_for_wake().await.expect("startup reconciliation");

        let reordered = {
            let mut local = daemon.sources.lock().expect("sources");
            local[0]["position"] = json!(1);
            local[1]["position"] = json!(0);
            local.swap(0, 1);
            serde_json::from_value(Value::Array(local.clone())).expect("RSS source DTOs")
        };
        harness
            .service
            .events
            .publish(AgentEvent::Daemon(DaemonEvent::Engine(
                fluxdown_protocol::WsServerMsg::RssSourcesChanged { sources: reordered },
            )));
        wait_for_wake()
            .await
            .expect("RSS reorder requests synchronization");
        harness.service.sync_now().await.expect("synchronize order");
        {
            let pushes = harness.mock.pushes.lock().await;
            let items = pushes[0]["items"].as_array().expect("pushed items");
            let positions: BTreeMap<&str, i64> = items
                .iter()
                .map(|item| {
                    let value = &item["value"];
                    (
                        value["source_id"].as_str().expect("source id"),
                        value["position"].as_i64().expect("position"),
                    )
                })
                .collect();
            assert_eq!(positions, BTreeMap::from([("s1", 1), ("s2", 0)]));
        }
        cancel.cancel();
        observer.await.expect("join observer");
        harness.finish().await;
    }

    #[tokio::test]
    async fn rss_order_upgrade_does_not_push_over_an_existing_cloud_position() {
        let daemon = Arc::new(FakeDaemon::default());
        let url = "https://example.com/feed.xml";
        daemon.sources.lock().expect("sources").push(json!({
            "sourceId": "s1", "name": "Feed s1", "enabled": true,
            "intervalMinutes": 30, "url": url, "position": 9
        }));
        let harness = harness("rss_order_upgrade_pull", &daemon, true, |state| {
            let key = member_key(RSS_SOURCES_SCOPE, "s1");
            let legacy = rss_wire("s1", Some(url), &[]);
            let mut remote = legacy.clone();
            remote["position"] = json!(0);
            state
                .sync_entries
                .insert(key.clone(), cloud_entry(remote, 3));
            state.sync_collections.members.insert(
                key,
                SyncMemberRecord {
                    shadow: legacy,
                    applied_version: 3,
                    adopt_next: false,
                },
            );
        })
        .await;
        reconcile(&harness).await;
        let updated = daemon.called(method::DAEMON_RSS_UPDATE_SOURCE);
        assert_eq!(updated[0]["syncedPosition"], json!(0));
        assert!(
            !harness.state.lock().await.sync_entries[&member_key(RSS_SOURCES_SCOPE, "s1")].dirty
        );
        harness.finish().await;
    }

    #[tokio::test]
    async fn rss_order_fills_a_legacy_cloud_record_without_renaming_it() {
        let daemon = Arc::new(FakeDaemon::default());
        let url = "https://example.com/feed.xml";
        daemon.sources.lock().expect("sources").push(json!({
            "sourceId": "s1", "name": "Feed s1", "enabled": true,
            "intervalMinutes": 30, "url": url, "position": 9, "userAgent": ""
        }));
        let key = member_key(RSS_SOURCES_SCOPE, "s1");
        let harness = harness("rss_order_legacy_backfill", &daemon, true, |state| {
            state.sync.revision = 7;
            state.sync_pulled = true;
            let legacy = rss_wire("s1", Some(url), &[]);
            state
                .sync_entries
                .insert(key.clone(), cloud_entry(legacy.clone(), 3));
            state.sync_collections.members.insert(
                key.clone(),
                SyncMemberRecord {
                    shadow: legacy,
                    applied_version: 3,
                    adopt_next: true,
                },
            );
        })
        .await;
        harness
            .service
            .sync_now()
            .await
            .expect("backfill legacy records");
        let mut expected = rss_wire("s1", Some(url), &[]);
        expected["position"] = json!(9);
        {
            let pushes = harness.mock.pushes.lock().await;
            let backfill = &pushes[0]["items"][0];
            assert_eq!(backfill["value"], expected);
            assert!(backfill.get("editedAt").is_none());
        }
        assert!(daemon.called(method::DAEMON_RSS_UPDATE_SOURCE).is_empty());
        harness.finish().await;
    }

    #[test]
    fn empty_member_baselines_from_an_earlier_version_are_dropped_and_re_pulled() {
        let poisoned = member_key(RSS_SOURCES_SCOPE, "s1");
        let kept = member_key(RSS_SOURCES_SCOPE, "s2");
        let mut state = AgentState::default();
        state.sync.revision = 9;
        state.sync_pulled = true;
        state.sync_entries.insert(
            poisoned.clone(),
            PersistedSyncEntry {
                version: 4,
                ..PersistedSyncEntry::default()
            },
        );
        state.sync_entries.insert(
            kept.clone(),
            cloud_entry(rss_wire("s2", Some("https://example.com/feed.xml"), &[]), 5),
        );
        assert!(crate::sync::seed::repair_collection_baselines(&mut state));
        assert!(!state.sync_entries.contains_key(&poisoned));
        assert!(state.sync_entries.contains_key(&kept));
        assert_eq!(
            (
                state.sync.revision,
                state.sync_reset_from,
                state.sync_pulled
            ),
            (0, Some(9), false)
        );
        assert!(!crate::sync::seed::repair_collection_baselines(&mut state));
    }

    #[tokio::test]
    async fn credentialed_rss_member_becomes_a_draft_then_is_created_after_filling_in() {
        let daemon = Arc::new(FakeDaemon::default());
        let key = member_key(RSS_SOURCES_SCOPE, "s2");
        let entry_key = key.clone();
        let harness = harness("rss_draft", &daemon, true, move |state| {
            state
                .sync_entries
                .insert(entry_key, cloud_entry(rss_wire("s2", None, &["url"]), 2));
        })
        .await;
        reconcile(&harness).await;
        assert!(daemon.called(method::DAEMON_RSS_CREATE_SOURCE).is_empty());
        let pending = harness.service.pending().await;
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].kind, SyncPendingKind::Credentials);
        assert_eq!(pending[0].missing_fields, vec!["url".to_owned()]);
        assert!(
            !serde_json::to_string(&pending)
                .expect("pending json")
                .contains("token=")
        );

        let mut values = serde_json::Map::new();
        values.insert(
            "url".to_owned(),
            json!("https://example.com/feed?token=abcdef0123456789"),
        );
        harness
            .service
            .accept_pending(SyncAcceptPendingParams {
                id: pending[0].id.clone(),
                values,
                action: Some("urlHasNoCredentials".to_owned()),
            })
            .await
            .expect("accept credentials draft");
        let created = daemon.called(method::DAEMON_RSS_CREATE_SOURCE);
        assert_eq!(created.len(), 1);
        assert_eq!(created[0]["sourceId"], json!("s2"));
        assert!(harness.service.pending().await.is_empty());
        let state = harness.state.lock().await;
        assert!(state.sync_url_safe.contains(&key));
        let entry = &state.sync_entries[&key];
        assert!(entry.dirty, "the filled-in address is pushed");
        assert_eq!(
            entry.value["url"],
            json!("https://example.com/feed?token=abcdef0123456789")
        );
        assert!(
            !entry.value["needs"]
                .as_array()
                .is_some_and(|needs| needs.iter().any(|name| name == "url")),
            "the address no longer needs filling in on other devices"
        );
        assert_eq!(entry.last_device, None);
        drop(state);
        harness.finish().await;
    }

    #[tokio::test]
    async fn ask_policy_holds_new_members_until_the_user_accepts_them() {
        let daemon = Arc::new(FakeDaemon::default());
        let key = member_key(RSS_SOURCES_SCOPE, "s3");
        let entry_key = key.clone();
        let harness = harness("rss_ask", &daemon, true, move |state| {
            state.collection_policies.insert(
                RSS_SOURCES_SCOPE.to_owned(),
                SyncCollectionPolicyDto {
                    incoming: SyncIncoming::Ask,
                    ..SyncCollectionPolicyDto::default()
                },
            );
            state.sync_entries.insert(
                entry_key,
                cloud_entry(rss_wire("s3", Some("https://example.com/a.xml"), &[]), 2),
            );
        })
        .await;
        reconcile(&harness).await;
        assert!(daemon.called(method::DAEMON_RSS_CREATE_SOURCE).is_empty());
        let pending = harness.service.pending().await;
        assert_eq!(pending[0].kind, SyncPendingKind::Incoming);
        harness
            .service
            .accept_pending(SyncAcceptPendingParams {
                id: pending[0].id.clone(),
                values: serde_json::Map::new(),
                action: None,
            })
            .await
            .expect("accept incoming member");
        reconcile(&harness).await;
        assert_eq!(daemon.called(method::DAEMON_RSS_CREATE_SOURCE).len(), 1);
        harness.finish().await;
    }

    fn shadowed_members(state: &mut AgentState, count: usize) {
        for index in 0..count {
            let id = format!("s{index}");
            let key = member_key(RSS_SOURCES_SCOPE, &id);
            let wire = rss_wire(&id, Some("https://example.com/feed.xml"), &[]);
            state
                .sync_entries
                .insert(key.clone(), cloud_entry(wire.clone(), 4));
            state.sync_collections.members.insert(
                key,
                SyncMemberRecord {
                    shadow: wire,
                    adopt_next: false,
                    applied_version: 4,
                },
            );
        }
    }

    #[tokio::test]
    async fn mass_local_deletion_waits_at_the_bulk_gate_and_keep_makes_members_local() {
        let daemon = Arc::new(FakeDaemon::default());
        let harness = harness("rss_bulk", &daemon, true, |state| {
            shadowed_members(state, 5)
        })
        .await;
        reconcile(&harness).await;
        {
            let state = harness.state.lock().await;
            assert!(
                state
                    .sync_entries
                    .values()
                    .all(|entry| !entry.dirty && !entry.deleted),
                "no tombstone before the user confirms"
            );
        }
        let pending = harness.service.pending().await;
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].kind, SyncPendingKind::BulkDelete);
        assert_eq!(pending[0].members.len(), 5);
        harness
            .service
            .accept_pending(SyncAcceptPendingParams {
                id: pending[0].id.clone(),
                values: serde_json::Map::new(),
                action: Some("keep".to_owned()),
            })
            .await
            .expect("keep deleted members");
        let state = harness.state.lock().await;
        assert!(state.sync_entries.values().all(|entry| !entry.dirty));
        assert!((0..5).all(|index| {
            state.sync_is_local(&member_key(RSS_SOURCES_SCOPE, &format!("s{index}")))
        }));
        drop(state);
        harness.finish().await;
    }

    #[tokio::test]
    async fn bulk_gate_confirmation_follow_pushes_tombstones() {
        let daemon = Arc::new(FakeDaemon::default());
        let harness = harness("rss_bulk_follow", &daemon, true, |state| {
            shadowed_members(state, 5)
        })
        .await;
        reconcile(&harness).await;
        let pending = harness.service.pending().await;
        harness
            .service
            .accept_pending(SyncAcceptPendingParams {
                id: pending[0].id.clone(),
                values: serde_json::Map::new(),
                action: Some("follow".to_owned()),
            })
            .await
            .expect("follow deletion");
        let state = harness.state.lock().await;
        assert_eq!(
            state
                .sync_entries
                .values()
                .filter(|entry| entry.dirty && entry.deleted)
                .count(),
            5
        );
        drop(state);
        harness.finish().await;
    }

    #[tokio::test]
    async fn an_empty_daemon_snapshot_never_produces_tombstones() {
        let daemon = Arc::new(FakeDaemon::default());
        let harness = harness("rss_not_ready", &daemon, false, |state| {
            shadowed_members(state, 5)
        })
        .await;
        reconcile(&harness).await;
        assert!(daemon.calls.lock().expect("calls").is_empty());
        let state = harness.state.lock().await;
        assert!(state.sync_collections.pending.is_empty());
        assert!(
            state
                .sync_entries
                .values()
                .all(|entry| !entry.dirty && !entry.deleted)
        );
        drop(state);
        harness.finish().await;
    }

    #[tokio::test]
    async fn daemon_without_plugin_methods_marks_plugins_unsupported_without_tombstones() {
        let daemon = Arc::new(FakeDaemon::default());
        let key = member_key(PLUGINS_SCOPE, "a@b");
        let entry_key = key.clone();
        let harness = harness("plugins_unsupported", &daemon, true, move |state| {
            let wire =
                json!({"v":1,"identity":"a@b","origin":"market","version":"1.0.0","enabled":true});
            state
                .sync_entries
                .insert(entry_key.clone(), cloud_entry(wire.clone(), 2));
            state.sync_collections.members.insert(
                entry_key,
                SyncMemberRecord {
                    shadow: wire,
                    adopt_next: false,
                    applied_version: 2,
                },
            );
        })
        .await;
        reconcile(&harness).await;
        let state = harness.state.lock().await;
        assert!(state.sync_runtime.unsupported.contains(PLUGINS_SCOPE));
        assert!(
            state
                .sync_entries
                .values()
                .all(|entry| !entry.dirty && !entry.deleted)
        );
        drop(state);
        let scope = harness.service.scope().await;
        let plugins = scope
            .groups
            .iter()
            .flat_map(|group| &group.items)
            .find(|item| item.key == PLUGINS_SCOPE)
            .expect("plugins collection item");
        assert_eq!(plugins.state, SyncScopeItemState::Unsupported);
        harness.finish().await;
    }

    fn plugin_dto(identity: &str, origin: &str) -> Value {
        json!({
            "identity": identity, "name": identity, "version": "1.0.0", "enabled": true,
            "origin": origin, "source": origin, "devMode": origin == "dev",
            "disabledReason": "None", "settings": [], "settingsValues": {}
        })
    }

    fn plugin_members(state: &mut AgentState) -> (String, String) {
        let install_key = member_key(PLUGINS_SCOPE, "a@b");
        let settings_key = member_key(
            fluxdown_protocol::sync_collections::PLUGIN_SETTINGS_SCOPE,
            "a@b",
        );
        let wire =
            json!({"v":1,"identity":"a@b","origin":"market","version":"1.0.0","enabled":true});
        let settings = json!({"v":1,"identity":"a@b","values":{"quality":"1080p"}});
        for (key, value) in [(&install_key, wire), (&settings_key, settings)] {
            state
                .sync_entries
                .insert(key.clone(), cloud_entry(value.clone(), 2));
            state.sync_collections.members.insert(
                key.clone(),
                SyncMemberRecord {
                    shadow: value,
                    adopt_next: false,
                    applied_version: 2,
                },
            );
        }
        (install_key, settings_key)
    }

    #[tokio::test]
    async fn a_plugin_missing_without_a_removal_record_is_not_tombstoned() {
        let daemon = Arc::new(FakeDaemon::default());
        *daemon.plugins.lock().expect("plugins") = Some(Vec::new());
        let keys = Arc::new(StdMutex::new(None));
        let captured = keys.clone();
        let harness = harness("plugins_missing", &daemon, true, move |state| {
            *captured.lock().expect("keys") = Some(plugin_members(state));
        })
        .await;
        reconcile(&harness).await;
        let (install_key, settings_key) = keys.lock().expect("keys").clone().expect("keys set");
        let state = harness.state.lock().await;
        for key in [&install_key, &settings_key] {
            assert!(!state.sync_entries[key].deleted && !state.sync_entries[key].dirty);
        }
        drop(state);
        harness.finish().await;
    }

    #[tokio::test]
    async fn an_explicit_removal_record_tombstones_the_plugin_and_never_its_settings() {
        let daemon = Arc::new(FakeDaemon::default());
        *daemon.plugins.lock().expect("plugins") = Some(Vec::new());
        daemon
            .removals
            .lock()
            .expect("removals")
            .insert("a@b".to_owned(), 5);
        let keys = Arc::new(StdMutex::new(None));
        let captured = keys.clone();
        let harness = harness("plugins_removed", &daemon, true, move |state| {
            *captured.lock().expect("keys") = Some(plugin_members(state));
        })
        .await;
        reconcile(&harness).await;
        let (install_key, settings_key) = keys.lock().expect("keys").clone().expect("keys set");
        let state = harness.state.lock().await;
        assert!(state.sync_entries[&install_key].deleted && state.sync_entries[&install_key].dirty);
        assert!(
            !state.sync_entries[&settings_key].deleted && !state.sync_entries[&settings_key].dirty
        );
        drop(state);
        harness.finish().await;
    }

    #[tokio::test]
    async fn local_package_plugins_are_shown_but_never_synced() {
        let daemon = Arc::new(FakeDaemon::default());
        *daemon.plugins.lock().expect("plugins") = Some(vec![plugin_dto("dev@x", "local")]);
        let harness = harness("plugins_local", &daemon, true, |_| {}).await;
        reconcile(&harness).await;
        let state = harness.state.lock().await;
        assert!(
            state
                .sync_entries
                .keys()
                .all(|key| !key.starts_with("plugins."))
        );
        let view = state
            .sync_runtime
            .members
            .get(&member_key(PLUGINS_SCOPE, "dev@x"))
            .expect("local plugin shown in the scope view");
        assert_eq!(view.state, SyncScopeItemState::Unsyncable);
        drop(state);
        harness.finish().await;
    }

    #[tokio::test]
    async fn scope_tree_has_no_values_and_marks_oversized_entries() {
        let daemon = Arc::new(FakeDaemon::default());
        daemon.sources.lock().expect("sources").push(json!({
            "sourceId": "s9", "name": "Feed s9", "enabled": true,
            "url": "https://secret.example.com/feed.xml"
        }));
        let key = member_key(RSS_SOURCES_SCOPE, "s9");
        let entry_key = key.clone();
        let harness = harness("scope_tree", &daemon, true, move |state| {
            state.sync_entries.insert(
                entry_key,
                cloud_entry(
                    rss_wire("s9", Some("https://secret.example.com/feed.xml"), &[]),
                    2,
                ),
            );
            state.sync_entries.insert(
                "general.locale".to_owned(),
                PersistedSyncEntry {
                    value: json!("x".repeat(70_000)),
                    version: 1,
                    dirty: true,
                    deleted: false,
                    edited_at_ms: Some(1),
                    last_device: None,
                },
            );
        })
        .await;
        reconcile(&harness).await;
        let scope = harness.service.scope().await;
        let json = serde_json::to_string(&scope).expect("scope json");
        assert!(!json.contains("secret.example.com"));
        let rss = scope
            .groups
            .iter()
            .flat_map(|group| &group.items)
            .find(|item| item.key == RSS_SOURCES_SCOPE)
            .expect("rss collection");
        assert_eq!(rss.kind, SyncScopeItemKind::Collection);
        assert_eq!(rss.children.len(), 1);
        assert_eq!(rss.children[0].kind, SyncScopeItemKind::Member);
        let locale = scope
            .groups
            .iter()
            .flat_map(|group| &group.items)
            .find(|item| item.key == "general.locale")
            .expect("locale setting");
        assert_eq!(locale.state, SyncScopeItemState::TooLarge);
        harness.finish().await;
    }

    #[tokio::test]
    async fn collection_policy_rejects_non_collections_and_persists_for_collections() {
        let daemon = Arc::new(FakeDaemon::default());
        let harness = harness("policy", &daemon, true, |_| {}).await;
        assert!(
            harness
                .service
                .set_collection_policy("general.locale", SyncCollectionPolicyDto::default())
                .await
                .is_err()
        );
        let policy = SyncCollectionPolicyDto {
            incoming: SyncIncoming::Ask,
            rss_auto_download: false,
            ..SyncCollectionPolicyDto::default()
        };
        harness
            .service
            .set_collection_policy(RSS_SOURCES_SCOPE, policy)
            .await
            .expect("set policy");
        assert_eq!(
            harness.state.lock().await.collection_policies[RSS_SOURCES_SCOPE],
            policy
        );
        let requested = SyncCollectionPolicyDto {
            sync_credentials: true,
            ..policy
        };
        assert!(
            harness
                .service
                .set_collection_policy(PLUGINS_SCOPE, requested)
                .await
                .is_ok()
        );
        assert_eq!(
            harness.state.lock().await.collection_policies[PLUGINS_SCOPE],
            policy
        );
        harness.finish().await;
    }

    /// 仅本机的订阅也要清掉云端那份凭据:去凭据的是整拉得到的现值,不带上本机过时的内容,被别的设备
    /// 抢先改过就按新值再来一次;成员始终仅本机。
    #[tokio::test]
    async fn turning_credentials_off_clears_members_kept_on_this_device() {
        let daemon = Arc::new(FakeDaemon::default());
        let key = member_key(RSS_SOURCES_SCOPE, "s1");
        let wire = |url: &str| {
            let mut wire = rss_wire("s1", Some(url), &[]);
            wire["cookies"] = json!("sid=secret");
            wire
        };
        let item = |url: &str, version: u64| {
            json!({
                "key": member_key(RSS_SOURCES_SCOPE, "s1"), "value": wire(url), "deleted": false,
                "version": version, "deviceId": "device-2", "editedAt": 40 + version,
            })
        };
        let entry_key = key.clone();
        let stale = wire("https://example.com/old.xml");
        let harness = harness("purge_local", &daemon, true, move |state| {
            state.sync.revision = 12;
            state.sync_pulled = true;
            state.collection_policies.insert(
                RSS_SOURCES_SCOPE.to_owned(),
                SyncCollectionPolicyDto {
                    sync_credentials: true,
                    ..SyncCollectionPolicyDto::default()
                },
            );
            state
                .sync_entries
                .insert(entry_key.clone(), cloud_entry(stale, 3));
            state.sync_choices.insert(entry_key, false);
        })
        .await;
        *harness.mock.pull_items.lock().await = vec![item("https://example.com/new.xml", 5)];
        *harness.mock.push_conflicts.lock().await = vec![item("https://example.com/newer.xml", 6)];
        harness
            .service
            .set_collection_policy(RSS_SOURCES_SCOPE, SyncCollectionPolicyDto::default())
            .await
            .expect("stop sharing credentials");
        for (round, waiting) in [(1, true), (2, false), (3, false)] {
            assert_eq!(
                harness.service.status().await.dirty_keys.is_empty(),
                round == 3,
                "round {round}"
            );
            harness.service.sync_once().await.expect("sync once");
            harness.mock.push_conflicts.lock().await.clear();
            *harness.mock.pull_items.lock().await = vec![item("https://example.com/newer.xml", 6)];
            assert_eq!(
                !harness.service.status().await.dirty_keys.is_empty(),
                waiting,
                "round {round}"
            );
        }

        let pushes = harness.mock.pushes.lock().await.clone();
        let sent: Vec<&Value> = pushes
            .iter()
            .filter_map(|body| body["items"].as_array())
            .flatten()
            .filter(|item| item["key"] == json!(key))
            .collect();
        let summary: Vec<_> = sent
            .iter()
            .map(|item| {
                (
                    &item["value"]["url"],
                    &item["baseVersion"],
                    &item["editedAt"],
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                (&json!("https://example.com/new.xml"), &json!(5), &json!(45)),
                (
                    &json!("https://example.com/newer.xml"),
                    &json!(6),
                    &json!(46)
                ),
            ]
        );
        for item in sent {
            assert_eq!(item["value"]["needs"], json!(["cookies"]));
            assert!(!item.to_string().contains("sid=secret"));
        }
        assert!(harness.state.lock().await.sync_is_local(&key));
        assert!(daemon.called(method::DAEMON_RSS_CREATE_SOURCE).is_empty());
        harness.finish().await;
    }

    #[tokio::test]
    async fn status_counts_pending_items_and_dismiss_makes_the_member_local() {
        let daemon = Arc::new(FakeDaemon::default());
        let key = member_key(RSS_SOURCES_SCOPE, "s4");
        let entry_key = key.clone();
        let harness = harness("pending_count", &daemon, true, move |state| {
            state
                .sync_entries
                .insert(entry_key, cloud_entry(rss_wire("s4", None, &["url"]), 2));
        })
        .await;
        reconcile(&harness).await;
        assert_eq!(harness.service.status().await.pending_count, 1);
        let pending = harness.service.pending().await;
        harness
            .service
            .dismiss_pending(&pending[0].id)
            .await
            .expect("dismiss");
        assert_eq!(harness.service.status().await.pending_count, 0);
        assert!(harness.state.lock().await.sync_is_local(&key));
        harness.finish().await;
    }

    #[tokio::test]
    async fn history_revert_restores_the_previous_local_value_as_a_pending_upload() {
        let daemon = Arc::new(FakeDaemon::default());
        let harness = harness("history_revert", &daemon, true, |state| {
            state.sync_pulled = true;
            state
                .preferences
                .values
                .insert("general.locale".to_owned(), json!("zh"));
        })
        .await;
        {
            let mut state = harness.state.lock().await;
            let report = apply_pull(
                &mut state,
                "device-1",
                vec![item("general.locale", json!("en"), 5, "device-2")],
                &BTreeMap::new(),
            );
            assert!(report.prefs_changed);
            assert_eq!(state.preferences.values["general.locale"], json!("en"));
        }
        let history = harness.service.history().await;
        assert_eq!(history.len(), 1);
        assert!(history[0].revertible);
        assert!(
            !serde_json::to_string(&history)
                .expect("history json")
                .contains("zh")
        );
        harness
            .service
            .revert(&history[0].id)
            .await
            .expect("revert");
        let state = harness.state.lock().await;
        assert_eq!(state.preferences.values["general.locale"], json!("zh"));
        let entry = &state.sync_entries["general.locale"];
        assert!(entry.dirty && entry.value == json!("zh") && entry.edited_at_ms.is_some());
        assert!(!state.sync_collections.history[0].revertible);
        drop(state);
        assert!(harness.service.revert(&history[0].id).await.is_err());
        harness.finish().await;
    }

    #[tokio::test]
    async fn overwrite_and_restore_list_changes_first_and_dry_run_changes_nothing() {
        let daemon = Arc::new(FakeDaemon::default());
        let harness = harness("bulk_modes", &daemon, true, |state| {
            state
                .preferences
                .values
                .insert("general.locale".to_owned(), json!("zh"));
            state
                .sync_entries
                .insert("general.locale".to_owned(), cloud_entry(json!("en"), 3));
        })
        .await;
        let plan = harness
            .service
            .overwrite_cloud(true)
            .await
            .expect("overwrite dry run");
        assert!(!plan.applied);
        assert!(
            plan.changes
                .iter()
                .any(|c| c.key == "general.locale" && c.action == "upload")
        );
        let plan = harness
            .service
            .restore_from_cloud(true)
            .await
            .expect("restore dry run");
        assert!(
            plan.changes
                .iter()
                .any(|c| c.key == "general.locale" && c.action == "apply")
        );
        {
            let state = harness.state.lock().await;
            assert!(!state.sync_entries["general.locale"].dirty);
            assert!(!state.sync_runtime.overwrite && !state.sync_runtime.restore);
        }
        harness
            .service
            .overwrite_cloud(false)
            .await
            .expect("overwrite");
        let state = harness.state.lock().await;
        let entry = &state.sync_entries["general.locale"];
        assert!(entry.dirty && entry.value == json!("zh"));
        assert!(state.sync_runtime.overwrite);
        drop(state);
        harness
            .service
            .restore_from_cloud(false)
            .await
            .expect("restore");
        let state = harness.state.lock().await;
        assert!(state.sync_runtime.restore && !state.sync_runtime.overwrite);
        assert_eq!(state.sync.revision, 0);
        drop(state);
        harness.finish().await;
    }

    fn webhook_wire(id: &str) -> Value {
        json!({"v":1,"id":id,"name":format!("hook {id}"),"enabled":true,"events":["task.completed"],"needs":["url"]})
    }

    #[tokio::test]
    async fn webhook_member_is_appended_after_the_url_is_filled_in_and_retries_a_revision_conflict()
    {
        let daemon = Arc::new(FakeDaemon::default());
        *daemon.config.lock().expect("config") = (
            5,
            BTreeMap::from([(
                "webhook.endpoints".to_owned(),
                json!([{"id":"w0","name":"zero","url":"https://hook.example.com/a","signSecret":"s3cret"}]).to_string(),
            )]),
        );
        *daemon.conflicts.lock().expect("conflicts") = 1;
        let new_key = member_key(WEBHOOK_ENDPOINTS_SCOPE, "w1");
        let entry_key = new_key.clone();
        let harness = harness("webhooks", &daemon, true, move |state| {
            state
                .sync_entries
                .insert(entry_key, cloud_entry(webhook_wire("w1"), 2));
        })
        .await;
        reconcile(&harness).await;
        // 地址永远是凭据:新成员只留待补填草稿,本机已有端点的凭据不上云。
        let pending = harness.service.pending().await;
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].kind, SyncPendingKind::Credentials);
        assert_eq!(pending[0].missing_fields, vec!["url".to_owned()]);
        assert!(daemon.called(method::DAEMON_CONFIG_PATCH).is_empty());
        {
            let state = harness.state.lock().await;
            let local = &state.sync_entries[&member_key(WEBHOOK_ENDPOINTS_SCOPE, "w0")];
            assert!(local.dirty);
            let text = local.value.to_string();
            assert!(
                !text.contains("hook.example.com") && !text.contains("s3cret"),
                "{text}"
            );
        }
        let mut values = serde_json::Map::new();
        values.insert("url".to_owned(), json!("https://hook.example.com/b"));
        harness
            .service
            .accept_pending(SyncAcceptPendingParams {
                id: pending[0].id.clone(),
                values,
                action: None,
            })
            .await
            .expect("accept webhook url");
        let patches = daemon.called(method::DAEMON_CONFIG_PATCH);
        assert_eq!(patches.len(), 2, "one conflict, one retry");
        assert_eq!(patches[0]["expectedRevision"], json!(5));
        assert_eq!(patches[1]["expectedRevision"], json!(6));
        let (_, values) = daemon.config.lock().expect("config").clone();
        let endpoints: Vec<Value> =
            serde_json::from_str(&values["webhook.endpoints"]).expect("endpoints json");
        assert_eq!(endpoints.len(), 2);
        assert_eq!(endpoints[0]["id"], json!("w0"), "local order is kept");
        assert_eq!(endpoints[1]["id"], json!("w1"), "new members are appended");
        assert_eq!(endpoints[1]["url"], json!("https://hook.example.com/b"));
        assert!(endpoints[1].get("needs").is_none());
        harness.finish().await;
    }

    #[tokio::test]
    async fn unreadable_webhook_config_is_never_treated_as_no_endpoints() {
        let daemon = Arc::new(FakeDaemon::default());
        *daemon.config.lock().expect("config") = (
            5,
            BTreeMap::from([("webhook.endpoints".to_owned(), "{not an array".to_owned())]),
        );
        let key = member_key(WEBHOOK_ENDPOINTS_SCOPE, "w9");
        let entry_key = key.clone();
        let harness = harness("webhooks_bad", &daemon, true, move |state| {
            state
                .sync_entries
                .insert(entry_key.clone(), cloud_entry(webhook_wire("w9"), 2));
            state.sync_collections.members.insert(
                entry_key,
                SyncMemberRecord {
                    shadow: webhook_wire("w9"),
                    adopt_next: false,
                    applied_version: 2,
                },
            );
        })
        .await;
        reconcile(&harness).await;
        let state = harness.state.lock().await;
        assert!(
            state
                .sync_entries
                .values()
                .all(|entry| !entry.dirty && !entry.deleted)
        );
        assert!(state.sync_collections.pending.is_empty());
        drop(state);
        harness.finish().await;
    }

    fn market_entry(identity: &str, version: &str, min_app: &str) -> Value {
        json!({
            "pluginId": identity, "version": version, "sequence": 1, "contentHash": "h",
            "minAppVersion": min_app, "yanked": "none"
        })
    }

    fn plugin_cloud_entry(identity: &str, version: &str) -> (String, PersistedSyncEntry) {
        (
            member_key(PLUGINS_SCOPE, identity),
            cloud_entry(
                json!({"v":1,"identity":identity,"origin":"market","version":version,"enabled":true}),
                2,
            ),
        )
    }

    #[tokio::test]
    async fn new_market_plugin_is_auto_installed_and_enabled_with_a_history_record() {
        let daemon = Arc::new(FakeDaemon::default());
        *daemon.plugins.lock().expect("plugins") = Some(Vec::new());
        daemon
            .market
            .lock()
            .expect("market")
            .push(market_entry("a@b", "1.2.0", ""));
        let (key, entry) = plugin_cloud_entry("a@b", "1.2.0");
        let harness = harness("plugin_install", &daemon, true, move |state| {
            state.sync_entries.insert(key, entry);
        })
        .await;
        reconcile(&harness).await;
        let installs = daemon.called(method::DAEMON_PLUGIN_MARKET_INSTALL);
        assert_eq!(installs.len(), 1);
        assert_eq!(installs[0]["pluginId"], json!("a@b"));
        assert_eq!(installs[0]["version"], json!("1.2.0"));
        assert!(daemon.called(method::DAEMON_PLUGIN_SET_ENABLED).is_empty());
        let state = harness.state.lock().await;
        assert!(state.sync_collections.pending.is_empty());
        assert_eq!(state.sync_collections.history[0].change, "added");
        assert!(
            state
                .sync_collections
                .members
                .contains_key(&member_key(PLUGINS_SCOPE, "a@b"))
        );
        drop(state);
        harness.finish().await;
    }

    #[tokio::test]
    async fn auto_installed_plugin_awaiting_consent_stays_disabled_and_waits_for_the_user() {
        let daemon = Arc::new(FakeDaemon::default());
        *daemon.plugins.lock().expect("plugins") = Some(Vec::new());
        daemon
            .market
            .lock()
            .expect("market")
            .push(market_entry("a@b", "1.2.0", ""));
        *daemon.install_consent.lock().expect("consent") = vec!["network".to_owned()];
        let (key, entry) = plugin_cloud_entry("a@b", "1.2.0");
        let harness = harness("plugin_consent", &daemon, true, move |state| {
            state.sync_entries.insert(key, entry);
        })
        .await;
        reconcile(&harness).await;
        let toggles = daemon.called(method::DAEMON_PLUGIN_SET_ENABLED);
        assert_eq!(toggles.len(), 1);
        assert_eq!(
            toggles[0]["enabled"],
            json!(false),
            "consent is never inherited"
        );
        let plugins = daemon
            .plugins
            .lock()
            .expect("plugins")
            .clone()
            .expect("plugins");
        assert_eq!(plugins[0]["enabled"], json!(false));
        let pending = harness.service.pending().await;
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].kind, SyncPendingKind::Consent);
        harness.finish().await;
    }

    #[tokio::test]
    async fn plugin_needing_a_newer_app_is_unsupported_and_leaves_the_baseline_alone() {
        let daemon = Arc::new(FakeDaemon::default());
        *daemon.plugins.lock().expect("plugins") = Some(Vec::new());
        daemon
            .market
            .lock()
            .expect("market")
            .push(market_entry("a@b", "1.2.0", "999.0.0"));
        let (key, entry) = plugin_cloud_entry("a@b", "1.2.0");
        let view_key = key.clone();
        let harness = harness("plugin_min_app", &daemon, true, move |state| {
            state.sync_entries.insert(key, entry);
        })
        .await;
        reconcile(&harness).await;
        assert!(
            daemon
                .called(method::DAEMON_PLUGIN_MARKET_INSTALL)
                .is_empty()
        );
        let state = harness.state.lock().await;
        let view = &state.sync_runtime.members[&view_key];
        assert_eq!(view.state, SyncScopeItemState::Unsupported);
        assert_eq!(view.reason.as_deref(), Some("needsAppUpdate"));
        assert!(!state.sync_collections.members.contains_key(&view_key));
        assert!(
            state
                .sync_entries
                .values()
                .all(|entry| !entry.dirty && !entry.deleted)
        );
        drop(state);
        harness.finish().await;
    }

    #[tokio::test]
    async fn plugin_versions_never_downgrade_but_do_upgrade() {
        let daemon = Arc::new(FakeDaemon::default());
        *daemon.plugins.lock().expect("plugins") = Some(vec![{
            let mut plugin = plugin_dto("a@b", "market");
            plugin["version"] = json!("2.0.0");
            plugin
        }]);
        for version in ["1.0.0", "2.0.0", "3.0.0"] {
            daemon
                .market
                .lock()
                .expect("market")
                .push(market_entry("a@b", version, ""));
        }
        let harness = harness("plugin_versions", &daemon, true, |_| {}).await;
        let col = crate::sync::collections::collection(PLUGINS_SCOPE).expect("plugins collection");
        let url_safe = std::collections::BTreeSet::new();
        let ctx = harness
            .service
            .ctx(SyncCollectionPolicyDto::default(), &url_safe);
        let upsert = |version: &str| crate::sync::collections::Op::Upsert {
            key: member_key(PLUGINS_SCOPE, "a@b"),
            id: "a@b".to_owned(),
            wire:
                json!({"v":1,"identity":"a@b","origin":"market","version":version,"enabled":true})
                    .as_object()
                    .cloned()
                    .expect("wire object"),
            existing: true,
            credentials: serde_json::Map::new(),
        };
        let outcome = col.apply(&ctx, &upsert("1.0.0")).await;
        assert_eq!(
            outcome,
            crate::sync::collections::Outcome::Applied { changed: false }
        );
        assert!(
            daemon
                .called(method::DAEMON_PLUGIN_MARKET_INSTALL)
                .is_empty(),
            "no downgrade"
        );
        let outcome = col.apply(&ctx, &upsert("3.0.0")).await;
        assert_eq!(
            outcome,
            crate::sync::collections::Outcome::Applied { changed: true }
        );
        let installs = daemon.called(method::DAEMON_PLUGIN_MARKET_INSTALL);
        assert_eq!(installs.len(), 1);
        assert_eq!(installs[0]["version"], json!("3.0.0"));
        harness.finish().await;
    }

    fn rss_policy_off() -> SyncCollectionPolicyDto {
        SyncCollectionPolicyDto {
            rss_auto_download: false,
            ..SyncCollectionPolicyDto::default()
        }
    }

    #[tokio::test]
    async fn rss_auto_download_policy_off_creates_sources_with_auto_download_false() {
        let daemon = Arc::new(FakeDaemon::default());
        let key = member_key(RSS_SOURCES_SCOPE, "s5");
        let entry_key = key.clone();
        let harness = harness("rss_auto_off_create", &daemon, true, move |state| {
            state
                .collection_policies
                .insert(RSS_SOURCES_SCOPE.to_owned(), rss_policy_off());
            let mut wire = rss_wire("s5", Some("https://example.com/feed.xml"), &[]);
            wire["auto_download"] = json!(true);
            state.sync_entries.insert(entry_key, cloud_entry(wire, 2));
        })
        .await;
        reconcile(&harness).await;
        let created = daemon.called(method::DAEMON_RSS_CREATE_SOURCE);
        assert_eq!(created.len(), 1);
        assert_eq!(created[0]["autoDownload"], json!(false));
        harness.finish().await;
    }

    #[tokio::test]
    async fn rss_auto_download_policy_off_is_not_pushed_and_not_overwritten_by_the_cloud() {
        let daemon = Arc::new(FakeDaemon::default());
        daemon.sources.lock().expect("sources").push(json!({
            "sourceId": "s6", "name": "Feed s6", "enabled": true, "autoDownload": false,
            "url": "https://example.com/feed.xml"
        }));
        let key = member_key(RSS_SOURCES_SCOPE, "s6");
        let harness = harness("rss_auto_off_push", &daemon, true, |state| {
            state
                .collection_policies
                .insert(RSS_SOURCES_SCOPE.to_owned(), rss_policy_off());
        })
        .await;
        reconcile(&harness).await;
        {
            let state = harness.state.lock().await;
            let pushed = &state.sync_entries[&key];
            assert!(pushed.dirty);
            assert!(
                pushed.value.get("auto_download").is_none(),
                "{}",
                pushed.value
            );
        }
        // 云端值为 true 也不能把本机的「自动下载」改回去。
        let col = crate::sync::collections::collection(RSS_SOURCES_SCOPE).expect("rss collection");
        let url_safe = std::collections::BTreeSet::new();
        let ctx = harness.service.ctx(rss_policy_off(), &url_safe);
        let mut wire = rss_wire("s6", Some("https://example.com/feed.xml"), &[]);
        wire["auto_download"] = json!(true);
        wire["name"] = json!("Feed s6");
        // 只留与本机一致的字段:自动下载是唯一的差异。
        wire.as_object_mut()
            .expect("wire object")
            .remove("interval_minutes");
        let outcome = col
            .apply(
                &ctx,
                &crate::sync::collections::Op::Upsert {
                    key: key.clone(),
                    id: "s6".to_owned(),
                    wire: wire.as_object().cloned().expect("wire object"),
                    existing: true,
                    credentials: serde_json::Map::new(),
                },
            )
            .await;
        assert_eq!(
            outcome,
            crate::sync::collections::Outcome::Applied { changed: false }
        );
        assert!(daemon.called(method::DAEMON_RSS_UPDATE_SOURCE).is_empty());
        harness.finish().await;
    }

    /// 补填待处理项。
    async fn fill_in(
        harness: &Harness,
        id: &str,
        url: &str,
    ) -> Result<fluxdown_protocol::SyncStatusDto, crate::sync::SyncError> {
        let mut values = serde_json::Map::new();
        values.insert("url".to_owned(), json!(url));
        harness
            .service
            .accept_pending(SyncAcceptPendingParams {
                id: id.to_owned(),
                values,
                action: None,
            })
            .await
    }

    #[tokio::test]
    async fn pending_items_expose_the_draft_fields_but_never_the_stored_cloud_wire() {
        let daemon = Arc::new(FakeDaemon::default());
        let key = member_key(RSS_SOURCES_SCOPE, "s7");
        let entry_key = key.clone();
        let harness = harness("pending_dto", &daemon, true, move |state| {
            state.sync_entries.insert(
                entry_key,
                cloud_entry(rss_wire("s7", None, &["url", "cookies"]), 2),
            );
        })
        .await;
        reconcile(&harness).await;
        let pending = harness.service.pending().await;
        assert_eq!(pending.len(), 1);
        assert_eq!(
            pending[0].missing_fields,
            vec!["url".to_owned(), "cookies".to_owned()]
        );
        let json = serde_json::to_value(&pending[0]).expect("pending json");
        assert!(json.get("wire").is_none());
        let fields = json["fields"].as_object().expect("draft fields");
        assert!(!fields.contains_key("v") && !fields.contains_key("needs"));
        assert_eq!(fields["name"], json!("Feed s7"));
        harness.finish().await;
    }

    #[tokio::test]
    async fn a_credential_draft_is_created_from_the_current_cloud_value() {
        let daemon = Arc::new(FakeDaemon::default());
        let key = member_key(RSS_SOURCES_SCOPE, "s6");
        let entry_key = key.clone();
        let harness = harness("rss_draft_current", &daemon, true, move |state| {
            let mut wire = rss_wire("s6", None, &["url"]);
            wire["position"] = json!(5);
            state.sync_entries.insert(entry_key, cloud_entry(wire, 2));
        })
        .await;
        reconcile(&harness).await;
        let pending = harness.service.pending().await;
        assert_eq!(pending.len(), 1);
        // 草稿等待期间云端改了共享字段。
        {
            let mut state = harness.state.lock().await;
            let entry = state.sync_entries.get_mut(&key).expect("cloud entry");
            entry.value["name"] = json!("Renamed in the cloud");
            entry.value["position"] = json!(2);
            entry.version = 3;
        }
        fill_in(&harness, &pending[0].id, "https://example.com/feed.xml")
            .await
            .expect("accept the draft");
        let created = daemon.called(method::DAEMON_RSS_CREATE_SOURCE);
        assert_eq!(created.len(), 1);
        assert_eq!(created[0]["name"], json!("Renamed in the cloud"));
        assert_eq!(created[0]["syncedPosition"], json!(2));
        harness.finish().await;
    }

    #[tokio::test]
    async fn accepting_a_draft_whose_cloud_member_was_deleted_is_not_found_and_drops_the_draft() {
        let daemon = Arc::new(FakeDaemon::default());
        let key = member_key(RSS_SOURCES_SCOPE, "s6");
        let entry_key = key.clone();
        let harness = harness("rss_draft_deleted", &daemon, true, move |state| {
            state
                .sync_entries
                .insert(entry_key, cloud_entry(rss_wire("s6", None, &["url"]), 2));
        })
        .await;
        reconcile(&harness).await;
        let pending = harness.service.pending().await;
        assert_eq!(pending.len(), 1);
        {
            let mut state = harness.state.lock().await;
            let entry = state.sync_entries.get_mut(&key).expect("cloud entry");
            entry.value = Value::Null;
            entry.deleted = true;
            entry.version = 3;
        }
        let result = fill_in(&harness, &pending[0].id, "https://example.com/feed.xml").await;
        assert!(matches!(result, Err(crate::sync::SyncError::NotFound(_))));
        assert!(harness.service.pending().await.is_empty());
        assert!(daemon.called(method::DAEMON_RSS_CREATE_SOURCE).is_empty());
        harness.finish().await;
    }

    fn rss_member_changes(plan: &fluxdown_protocol::SyncBulkPlanDto) -> Vec<(String, String)> {
        plan.changes
            .iter()
            .filter(|change| change.key.starts_with("rss.sources."))
            .map(|change| (change.key.clone(), change.action.clone()))
            .collect()
    }

    #[tokio::test]
    async fn bulk_previews_list_only_the_members_that_really_differ() {
        let daemon = Arc::new(FakeDaemon::default());
        for index in 0..2 {
            daemon.sources.lock().expect("sources").push(json!({
                "sourceId": format!("s{index}"), "name": format!("Feed s{index}"),
                "enabled": true, "intervalMinutes": 30, "url": "https://example.com/feed.xml"
            }));
        }
        daemon.sources.lock().expect("sources")[1]["name"] = json!("Local name");
        let harness = harness("bulk_diff", &daemon, true, |state| {
            shadowed_members(state, 2)
        })
        .await;
        let different = member_key(RSS_SOURCES_SCOPE, "s1");
        let overwrite = harness
            .service
            .overwrite_cloud(true)
            .await
            .expect("overwrite preview");
        assert_eq!(
            rss_member_changes(&overwrite),
            vec![(different.clone(), "upload".to_owned())]
        );
        let restore = harness
            .service
            .restore_from_cloud(true)
            .await
            .expect("restore preview");
        assert_eq!(
            rss_member_changes(&restore),
            vec![(different, "apply".to_owned())]
        );
        harness.finish().await;
    }

    #[tokio::test]
    async fn bulk_execution_is_refused_while_the_collections_cannot_be_observed() {
        // daemon 快照未载入:预览只含设置,执行被拒绝,模式标记不留下。
        let daemon = Arc::new(FakeDaemon::default());
        let not_ready = harness("bulk_not_ready", &daemon, false, |_| {}).await;
        not_ready
            .service
            .restore_from_cloud(true)
            .await
            .expect("preview");
        for result in [
            not_ready.service.restore_from_cloud(false).await,
            not_ready.service.overwrite_cloud(false).await,
        ] {
            assert!(matches!(
                result,
                Err(crate::sync::SyncError::DaemonNotReady)
            ));
        }
        {
            let state = not_ready.state.lock().await;
            assert!(!state.sync_runtime.restore && !state.sync_runtime.overwrite);
        }
        not_ready.finish().await;

        // 某个集合本轮读不到:同样拒绝。
        let daemon = Arc::new(FakeDaemon::default());
        *daemon.failing.lock().expect("failing") = Some(method::DAEMON_RSS_LIST_SOURCES.to_owned());
        let unreadable = harness("bulk_unreadable", &daemon, true, |_| {}).await;
        assert!(matches!(
            unreadable.service.restore_from_cloud(false).await,
            Err(crate::sync::SyncError::DaemonNotReady)
        ));
        assert!(!unreadable.state.lock().await.sync_runtime.restore);
        unreadable.finish().await;
    }

    #[tokio::test]
    async fn confirming_an_inbound_bulk_delete_removes_members_that_have_no_shadow() {
        let daemon = Arc::new(FakeDaemon::default());
        for index in 0..4 {
            daemon.sources.lock().expect("sources").push(json!({
                "sourceId": format!("l{index}"), "name": format!("Local {index}"),
                "enabled": true, "intervalMinutes": 30, "url": "https://example.com/feed.xml"
            }));
        }
        let harness = harness("restore_follow", &daemon, true, |_| {}).await;
        harness
            .service
            .restore_from_cloud(false)
            .await
            .expect("restore");
        reconcile(&harness).await;
        let pending = harness.service.pending().await;
        let gate = pending
            .iter()
            .find(|item| item.kind == SyncPendingKind::BulkDelete)
            .expect("inbound bulk delete gate");
        assert_eq!(gate.members.len(), 4);
        assert!(daemon.called(method::DAEMON_RSS_DELETE_SOURCE).is_empty());
        harness
            .service
            .accept_pending(SyncAcceptPendingParams {
                id: gate.id.clone(),
                values: serde_json::Map::new(),
                action: Some("follow".to_owned()),
            })
            .await
            .expect("follow the cloud deletion");
        assert_eq!(daemon.called(method::DAEMON_RSS_DELETE_SOURCE).len(), 4);
        harness.finish().await;
    }

    #[tokio::test]
    async fn reverting_a_removed_member_reports_a_failed_recreation_and_stays_revertible() {
        let daemon = Arc::new(FakeDaemon::default());
        let key = member_key(RSS_SOURCES_SCOPE, "s8");
        let harness = harness("revert_member_fails", &daemon, true, move |state| {
            state.sync_collections.history.push(HistoryRecord {
                id: "h1".to_owned(),
                key,
                label: "Feed s8".to_owned(),
                change: "removed".to_owned(),
                device_name: None,
                at_unix_ms: 1,
                revertible: true,
                previous: Some(rss_wire("s8", Some("https://example.com/feed.xml"), &[])),
            });
        })
        .await;
        *daemon.failing.lock().expect("failing") =
            Some(method::DAEMON_RSS_CREATE_SOURCE.to_owned());
        assert!(harness.service.revert("h1").await.is_err());
        assert!(harness.service.history().await[0].revertible);
        *daemon.failing.lock().expect("failing") = None;
        harness.service.revert("h1").await.expect("revert");
        assert!(!harness.service.history().await[0].revertible);
        assert_eq!(daemon.called(method::DAEMON_RSS_CREATE_SOURCE).len(), 2);
        harness.finish().await;
    }

    #[tokio::test]
    async fn theme_rows_show_the_theme_name_from_the_theme_file() {
        let daemon = Arc::new(FakeDaemon::default());
        let ocean = fluxdown_protocol::custom_theme_key("ocean").expect("theme key");
        let entry_key = ocean.clone();
        let harness = harness("theme_label", &daemon, true, move |state| {
            state
                .sync_entries
                .insert(entry_key, cloud_entry(theme_text("Ocean Blue"), 3));
        })
        .await;
        let scope = harness.service.scope().await;
        let label = scope
            .groups
            .iter()
            .flat_map(|group| &group.items)
            .flat_map(|item| &item.children)
            .find(|child| child.key == ocean)
            .map(|child| child.label.clone());
        assert_eq!(label.as_deref(), Some("Ocean Blue"));
        harness.finish().await;
    }

    #[tokio::test]
    async fn the_first_collections_fingerprint_wakes_a_reconcile_round() {
        let daemon = Arc::new(FakeDaemon::default());
        let harness = harness("fingerprint_wake", &daemon, false, |_| {}).await;
        let cancel = CancellationToken::new();
        let observer = tokio::spawn(harness.service.clone().observe_daemon(cancel.clone()));
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        // daemon 快照载入:此前的那一轮同步没有对账集合,载入后必须补一轮。配置 revision 为 0
        // (从没改过设置)也算载入。
        harness
            .service
            .events
            .replace_daemon_snapshot(fluxdown_protocol::DaemonSnapshot::default());
        harness
            .service
            .events
            .publish(AgentEvent::DaemonConnectionChanged(true));
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            harness.service.wake.notified(),
        )
        .await
        .expect("a reconcile round is requested");
        cancel.cancel();
        observer.await.expect("join observer");
        harness.finish().await;
    }

    #[test]
    fn an_unloaded_daemon_snapshot_has_no_local_wire_value_instead_of_defaults() {
        let mut state = AgentState::default();
        assert_eq!(
            local_wire_value(&state, "download.default_segments", &BTreeMap::new()),
            None
        );
        mark_local_value(
            &mut state,
            "download.default_segments",
            &BTreeMap::new(),
            50,
        );
        assert!(state.sync_entries.is_empty());
        let loaded = BTreeMap::from([("default_segments".to_owned(), "8".to_owned())]);
        assert_eq!(
            local_wire_value(&state, "download.default_segments", &loaded),
            Some(json!(8))
        );
    }

    use std::collections::HashSet;

    use fluxdown_protocol::{DaemonConfigSnapshot, DaemonEvent, PluginDto, SyncPrefer};

    use crate::sync::observe::DATA_EPOCH_KEY;
    use crate::sync::reconcile::collections_fingerprint;
    use crate::sync::seed::{absent_theme_tombstones, local_wire_value};

    fn publish_daemon_config(harness: &Harness, revision: u64, values: &[(&str, &str)]) {
        harness
            .service
            .events
            .publish(AgentEvent::Daemon(DaemonEvent::ConfigChanged(
                DaemonConfigSnapshot {
                    revision,
                    values: values
                        .iter()
                        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                        .collect(),
                },
            )));
    }

    #[test]
    fn a_changed_daemon_data_epoch_discards_the_shadow_instead_of_marking_edits() {
        let values = |segments: &str, epoch: Option<&str>| {
            let mut map = BTreeMap::from([("default_segments".to_owned(), segments.to_owned())]);
            if let Some(epoch) = epoch {
                map.insert(DATA_EPOCH_KEY.to_owned(), epoch.to_owned());
            }
            map
        };
        let mut state = AgentState::default();
        assert!(!observe_daemon_config(
            &mut state,
            &values("4", Some("e1")),
            1
        ));
        assert_eq!(state.sync_data_epoch.as_deref(), Some("e1"));
        // 换库 / 重置数据目录:默认值不是本机编辑。
        assert!(!observe_daemon_config(
            &mut state,
            &values("8", Some("e2")),
            2
        ));
        assert!(state.sync_entries.is_empty());
        assert_eq!(state.sync_data_epoch.as_deref(), Some("e2"));
        assert_eq!(state.sync_collections.data_epoch.as_deref(), Some("e2"));
        // 新纪元内的编辑照常观察。
        assert!(observe_daemon_config(
            &mut state,
            &values("16", Some("e2")),
            3
        ));
        assert!(state.sync_entries["download.default_segments"].dirty);
        // 旧 daemon 没有纪元键:保留已记录的纪元,不丢基线。
        assert!(!observe_daemon_config(&mut state, &values("16", None), 4));
        assert_eq!(state.sync_data_epoch.as_deref(), Some("e2"));
    }

    #[tokio::test]
    async fn a_changed_daemon_data_epoch_never_turns_missing_members_into_deletions() {
        let daemon = Arc::new(FakeDaemon::default());
        let harness = harness("epoch_reset", &daemon, true, |state| {
            shadowed_members(state, 5);
            state.sync_collections.data_epoch = Some("e1".to_owned());
        })
        .await;
        publish_daemon_config(&harness, 1, &[(DATA_EPOCH_KEY, "e2")]);
        reconcile(&harness).await;
        let state = harness.state.lock().await;
        assert!(
            state.sync_collections.pending.is_empty(),
            "no bulk delete gate, no tombstones"
        );
        assert!(
            state
                .sync_entries
                .values()
                .all(|entry| !entry.dirty && !entry.deleted)
        );
        assert_eq!(state.sync_collections.data_epoch.as_deref(), Some("e2"));
        drop(state);
        assert_eq!(
            daemon.called(method::DAEMON_RSS_CREATE_SOURCE).len(),
            5,
            "the cloud members are merged into the fresh database"
        );
        harness.finish().await;
    }

    #[tokio::test]
    async fn restore_from_cloud_applies_a_cloud_deletion_instead_of_reseeding_the_local_value() {
        let daemon = Arc::new(FakeDaemon::default());
        let harness = harness("restore_deleted", &daemon, true, |state| {
            state
                .preferences
                .values
                .insert("general.locale".to_owned(), json!("zh"));
            state.sync_entries.insert(
                "general.locale".to_owned(),
                PersistedSyncEntry {
                    value: Value::Null,
                    version: 3,
                    dirty: false,
                    deleted: true,
                    edited_at_ms: Some(1),
                    last_device: Some("device-2".to_owned()),
                },
            );
        })
        .await;
        let plan = harness
            .service
            .restore_from_cloud(true)
            .await
            .expect("dry run");
        assert!(
            plan.changes
                .iter()
                .any(|change| change.key == "general.locale" && change.action == "apply")
        );
        assert!(
            harness
                .state
                .lock()
                .await
                .preferences
                .values
                .contains_key("general.locale"),
            "a dry run changes nothing"
        );
        harness
            .service
            .restore_from_cloud(false)
            .await
            .expect("restore");
        let state = harness.state.lock().await;
        assert!(!state.preferences.values.contains_key("general.locale"));
        let entry = &state.sync_entries["general.locale"];
        assert!(
            entry.deleted && !entry.dirty,
            "the deletion stays as a clean tombstone"
        );
        assert_eq!(state.sync.revision, 0);
        drop(state);
        harness.finish().await;
    }

    #[test]
    fn custom_theme_members_have_a_local_wire_value_for_the_bulk_and_prefer_local_paths() {
        let theme = fluxdown_protocol::custom_theme_key("ocean").expect("theme key");
        let mut state = AgentState::default();
        state
            .preferences
            .values
            .insert(theme.clone(), theme_text("Ocean"));
        assert_eq!(
            local_wire_value(&state, &theme, &BTreeMap::new()),
            Some(theme_text("Ocean"))
        );
        mark_local_value(&mut state, &theme, &BTreeMap::new(), 50);
        let entry = &state.sync_entries[&theme];
        assert!(entry.dirty && entry.edited_at_ms == Some(50));
    }

    #[tokio::test]
    async fn rejoining_a_collection_with_prefer_local_pushes_the_local_fields() {
        let daemon = Arc::new(FakeDaemon::default());
        daemon.sources.lock().expect("sources").push(json!({
            "sourceId": "s5", "name": "Local name", "enabled": true, "intervalMinutes": 30,
            "url": "https://example.com/feed.xml"
        }));
        let key = member_key(RSS_SOURCES_SCOPE, "s5");
        let entry_key = key.clone();
        let harness = harness("keep_local_collection", &daemon, true, move |state| {
            state
                .sync_choices
                .insert(RSS_SOURCES_SCOPE.to_owned(), false);
            let mut wire = rss_wire("s5", Some("https://example.com/feed.xml"), &[]);
            wire["name"] = json!("Cloud name");
            state.sync_entries.insert(entry_key, cloud_entry(wire, 3));
        })
        .await;
        harness
            .service
            .set_local_only(&[RSS_SOURCES_SCOPE.to_owned()], false, SyncPrefer::Local)
            .await
            .expect("rejoin the scope");
        reconcile(&harness).await;
        let state = harness.state.lock().await;
        let entry = &state.sync_entries[&key];
        assert!(entry.dirty);
        assert_eq!(entry.value["name"], json!("Local name"));
        assert!(entry.edited_at_ms.is_some_and(|at| at > 1));
        assert!(
            state.sync_collections.keep_local.is_empty(),
            "the preference only lasts one round"
        );
        drop(state);
        assert!(
            daemon.called(method::DAEMON_RSS_UPDATE_SOURCE).is_empty(),
            "the cloud value must not overwrite the local one"
        );
        harness.finish().await;
    }

    #[tokio::test]
    async fn a_local_daemon_edit_made_outside_the_agent_wins_over_a_pulled_cloud_value() {
        let daemon = Arc::new(FakeDaemon::default());
        let harness = harness("edit_before_pull", &daemon, true, |state| {
            state.sync_pulled = true;
            state.sync.revision = 3;
            // 影子里是 4:daemon 里现在的 8 是别的写入路径(daemon.config.patch / 停机期间)造成的。
            observe_daemon_config(
                state,
                &BTreeMap::from([("default_segments".to_owned(), "4".to_owned())]),
                1,
            );
            state.sync_entries.insert(
                "download.default_segments".to_owned(),
                PersistedSyncEntry {
                    value: json!(4),
                    version: 3,
                    ..PersistedSyncEntry::default()
                },
            );
        })
        .await;
        publish_daemon_config(&harness, 1, &[("default_segments", "8")]);
        *harness.mock.pull_items.lock().await = vec![json!({
            "key": "download.default_segments", "value": 16, "deleted": false,
            "version": 5, "deviceId": "device-2"
        })];
        // 云端值若先落地,daemon 写入会失败(断开的 daemon 客户端),本机编辑也会丢失。
        harness.service.sync_once().await.expect("sync once");
        let pushes = harness.mock.pushes.lock().await;
        assert_eq!(pushes.len(), 1);
        assert_eq!(
            pushes[0]["items"][0]["key"],
            json!("download.default_segments")
        );
        assert_eq!(pushes[0]["items"][0]["value"], json!(8));
        drop(pushes);
        harness.finish().await;
    }

    #[test]
    fn pulled_items_teach_the_source_device_name_for_history() {
        let mut state = AgentState {
            sync_pulled: true,
            ..AgentState::default()
        };
        let mut pulled = item("general.locale", json!("en"), 5, "device-2");
        pulled.device_name = Some("Laptop".to_owned());
        apply_pull(&mut state, "device-1", vec![pulled], &BTreeMap::new());
        assert_eq!(state.sync_runtime.device_names["device-2"], "Laptop");
        assert_eq!(
            state.sync_collections.history[0].device_name.as_deref(),
            Some("Laptop")
        );
    }

    #[test]
    fn a_compacted_resync_does_not_reupload_custom_themes_but_a_cleared_one_does() {
        let ocean = fluxdown_protocol::custom_theme_key("ocean").expect("theme key");
        let make = || {
            let mut state = AgentState {
                sync_ack_generation: fluxdown_protocol::SYNC_CATALOG_GENERATION,
                ..AgentState::default()
            };
            state
                .preferences
                .values
                .insert(ocean.clone(), theme_text("Ocean"));
            state
                .sync_entries
                .insert(ocean.clone(), cloud_entry(theme_text("Ocean"), 3));
            state
        };
        let none = HashSet::new();
        let mut compacted = make();
        seed_local_values(&mut compacted, &none, &BTreeMap::new(), true, true);
        assert!(!compacted.sync_entries[&ocean].dirty);
        // 云端存活清单里没有的主题是别处删除的:按远端删除处理,而不是重新上传。
        let gone = absent_theme_tombstones(&compacted, &none);
        assert_eq!(gone.len(), 1);
        assert!(gone[0].deleted);
        let mut cleared = make();
        seed_local_values(&mut cleared, &none, &BTreeMap::new(), true, false);
        assert!(cleared.sync_entries[&ocean].dirty);
    }

    #[tokio::test]
    async fn a_failed_daemon_write_while_reverting_never_marks_the_value_for_upload() {
        let daemon = Arc::new(FakeDaemon::default());
        let harness = harness("revert_daemon_fails", &daemon, true, |state| {
            state.sync_pulled = true;
        })
        .await;
        let records = {
            let mut state = harness.state.lock().await;
            let current = BTreeMap::from([("default_segments".to_owned(), "4".to_owned())]);
            let report = apply_pull(
                &mut state,
                "device-1",
                vec![item("download.default_segments", json!(16), 5, "device-2")],
                &current,
            );
            assert_eq!(report.daemon_changes.len(), 1);
            assert!(
                state.sync_collections.history.is_empty(),
                "a daemon-backed change is recorded only once the daemon took it"
            );
            report.daemon_history
        };
        assert_eq!(records.len(), 1);
        {
            // 一轮同步里 daemon 写入成功后才入账。
            let mut state = harness.state.lock().await;
            for record in records {
                crate::sync::collections::push_history(&mut state, record);
            }
        }
        let history = harness.service.history().await;
        assert_eq!(history.len(), 1);
        assert!(
            harness.service.revert(&history[0].id).await.is_err(),
            "the disconnected daemon refuses the write"
        );
        let state = harness.state.lock().await;
        let entry = &state.sync_entries["download.default_segments"];
        assert!(
            !entry.dirty,
            "the cloud would otherwise receive a value the daemon never took"
        );
        assert_eq!(entry.value, json!(16));
        drop(state);
        harness.finish().await;
    }

    #[test]
    fn the_collections_fingerprint_ignores_hash_map_iteration_order() {
        let fingerprint = || {
            let mut plugin: PluginDto =
                serde_json::from_value(plugin_dto("a@b", "market")).expect("plugin dto");
            plugin.settings_values = (0..16)
                .map(|index| (format!("key{index}"), format!("value{index}")))
                .collect();
            let mut snapshot = fluxdown_protocol::AgentSnapshot::default();
            snapshot.daemon.plugins = vec![plugin];
            collections_fingerprint(&crate::event_hub::AgentEventHub::new(snapshot))
        };
        let first = fingerprint();
        for _ in 0..20 {
            assert_eq!(fingerprint(), first);
        }
    }

    /// 一个有基线的自定义主题 + 一个有基线的 RSS 订阅;`reset` 时再模拟水位从 12 被重置为 0。
    fn reset_fixture(daemon: &FakeDaemon, state: &mut AgentState, reset: bool) -> (String, String) {
        daemon.sources.lock().expect("sources").push(json!({
            "sourceId": "s0", "name": "Feed s0", "enabled": true, "intervalMinutes": 30,
            "url": "https://example.com/feed.xml"
        }));
        let ocean = fluxdown_protocol::custom_theme_key("ocean").expect("theme key");
        state
            .preferences
            .values
            .insert(ocean.clone(), theme_text("Ocean"));
        state
            .sync_entries
            .insert(ocean.clone(), cloud_entry(theme_text("Ocean"), 3));
        shadowed_members(state, 1);
        if reset {
            state.sync.revision = 12;
            state.reset_sync_watermark();
            state.sync_pulled = false;
        }
        (ocean, member_key(RSS_SOURCES_SCOPE, "s0"))
    }

    async fn pushed_keys(harness: &Harness) -> Vec<String> {
        harness
            .mock
            .pushes
            .lock()
            .await
            .iter()
            .flat_map(|body| body["items"].as_array().cloned().unwrap_or_default())
            .filter_map(|item| item["key"].as_str().map(str::to_owned))
            .collect()
    }

    fn tombstone(key: &str) -> Value {
        json!({"key": key, "value": null, "deleted": true, "version": 5, "deviceId": "device-2"})
    }

    #[tokio::test]
    async fn a_watermark_reset_against_a_cleared_cloud_reseeds_instead_of_deleting() {
        let daemon = Arc::new(FakeDaemon::default());
        let keys = Arc::new(StdMutex::new(None));
        let captured = keys.clone();
        let fixture_daemon = daemon.clone();
        let harness = harness("reset_cleared", &daemon, true, move |state| {
            *captured.lock().expect("keys") = Some(reset_fixture(&fixture_daemon, state, true));
        })
        .await;
        let (ocean, rss) = keys.lock().expect("keys").clone().expect("fixture keys");
        // 旧水位已不可用(云端被清空):探测响应本身就是空的整拉。
        *harness.mock.probe_pull.lock().await = Some(json!({
            "revision": 20, "resync": true, "resyncReason": "cleared", "items": []
        }));
        harness.service.sync_once().await.expect("sync once");
        assert_eq!(*harness.mock.pull_since.lock().await, vec![12]);
        assert!(daemon.called(method::DAEMON_RSS_DELETE_SOURCE).is_empty());
        let state = harness.state.lock().await;
        assert!(state.preferences.values.contains_key(&ocean));
        assert!(state.sync_reset_from.is_none(), "cleared after the round");
        drop(state);
        let pushed = pushed_keys(&harness).await;
        assert!(
            pushed.contains(&ocean) && pushed.contains(&rss),
            "local values are reseeded: {pushed:?}"
        );
        harness.finish().await;
    }

    #[tokio::test]
    async fn a_watermark_reset_applies_deletions_from_other_devices_found_by_the_probe() {
        let daemon = Arc::new(FakeDaemon::default());
        let keys = Arc::new(StdMutex::new(None));
        let captured = keys.clone();
        let fixture_daemon = daemon.clone();
        let harness = harness("reset_deleted", &daemon, true, move |state| {
            *captured.lock().expect("keys") = Some(reset_fixture(&fixture_daemon, state, true));
        })
        .await;
        let (ocean, rss) = keys.lock().expect("keys").clone().expect("fixture keys");
        // 旧水位之后别处删除了主题和订阅:探测响应只带墓碑,整拉(since = 0)是空的存活清单。
        *harness.mock.probe_pull.lock().await = Some(json!({
            "revision": 14, "resync": false, "items": [tombstone(&ocean), tombstone(&rss)]
        }));
        harness.service.sync_once().await.expect("sync once");
        assert_eq!(*harness.mock.pull_since.lock().await, vec![12, 0]);
        let deleted = daemon.called(method::DAEMON_RSS_DELETE_SOURCE);
        assert_eq!(deleted.len(), 1);
        assert_eq!(deleted[0]["sourceId"], json!("s0"));
        let state = harness.state.lock().await;
        assert!(!state.preferences.values.contains_key(&ocean));
        assert!(state.sync_entries[&ocean].deleted);
        assert!(state.sync_reset_from.is_none());
        drop(state);
        harness.finish().await;
    }

    #[tokio::test]
    async fn a_compacted_probe_treats_absent_clean_members_as_deleted_elsewhere() {
        let daemon = Arc::new(FakeDaemon::default());
        let keys = Arc::new(StdMutex::new(None));
        let captured = keys.clone();
        let fixture_daemon = daemon.clone();
        let harness = harness("reset_compacted", &daemon, true, move |state| {
            *captured.lock().expect("keys") = Some(reset_fixture(&fixture_daemon, state, true));
        })
        .await;
        let (ocean, _) = keys.lock().expect("keys").clone().expect("fixture keys");
        *harness.mock.probe_pull.lock().await = Some(json!({
            "revision": 20, "resync": true, "resyncReason": "compacted", "items": []
        }));
        harness.service.sync_once().await.expect("sync once");
        assert_eq!(*harness.mock.pull_since.lock().await, vec![12]);
        assert_eq!(daemon.called(method::DAEMON_RSS_DELETE_SOURCE).len(), 1);
        let state = harness.state.lock().await;
        assert!(!state.preferences.values.contains_key(&ocean));
        drop(state);
        harness.finish().await;
    }

    #[tokio::test]
    async fn a_genuine_first_sync_against_an_empty_cloud_deletes_nothing() {
        let daemon = Arc::new(FakeDaemon::default());
        let keys = Arc::new(StdMutex::new(None));
        let captured = keys.clone();
        let fixture_daemon = daemon.clone();
        let harness = harness("first_sync_empty", &daemon, true, move |state| {
            *captured.lock().expect("keys") = Some(reset_fixture(&fixture_daemon, state, false));
        })
        .await;
        let (ocean, rss) = keys.lock().expect("keys").clone().expect("fixture keys");
        harness.service.sync_once().await.expect("sync once");
        assert_eq!(*harness.mock.pull_since.lock().await, vec![0]);
        assert!(daemon.called(method::DAEMON_RSS_DELETE_SOURCE).is_empty());
        let state = harness.state.lock().await;
        assert!(state.preferences.values.contains_key(&ocean));
        drop(state);
        let pushed = pushed_keys(&harness).await;
        assert!(pushed.contains(&rss), "{pushed:?}");
        harness.finish().await;
    }
}
