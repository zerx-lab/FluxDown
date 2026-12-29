//! 把 FluxCloud 的 `/fluxlink/me` 与 `/fluxlink/config` 投影成账户页要显示的内容。
//!
//! 字段以 FluxLink `docs/11` 第 4.3 与 4.16 节为准。

use fluxdown_protocol::{
    CommunityAccelerationDto, CommunityAccountDto, CommunityBlockDto, CommunityMonthDto,
};
use serde::Deserialize;

use crate::cloud::{CloudApi, CloudError};

/// FluxDown 在 FluxCloud 登记的应用编号。
pub(super) const APP_ID: u32 = 1;
/// 本软件实现的 FluxLink 规范版本，与 `native/community` 的 `SPEC_HEADER` 一致。
const SPEC: u32 = 1;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Me {
    eligible: bool,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    ban: Option<Ban>,
    contribution_month: CommunityMonthDto,
    #[serde(default)]
    acceleration: Option<Acceleration>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Ban {
    reason: String,
    #[serde(default)]
    expires_at: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Acceleration {
    available: bool,
    #[serde(default)]
    basis: Option<String>,
    #[serde(default)]
    shared_minutes: u32,
    #[serde(default)]
    remaining_minutes: u32,
    #[serde(default)]
    device_limit: Option<u32>,
    #[serde(default)]
    devices: Vec<Device>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Device {
    app_id: i64,
    current: bool,
    sharing: bool,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct Config {
    #[serde(default)]
    spec: Spec,
    acceleration: Rule,
}

#[derive(Default, Deserialize)]
struct Spec {
    #[serde(default)]
    min: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Rule {
    #[serde(default)]
    enforce_at: Option<i64>,
    #[serde(default)]
    exchange_percent: Option<u32>,
}

pub(super) async fn account(
    cloud: &CloudApi,
    now_ms: i64,
) -> Result<CommunityAccountDto, CloudError> {
    let (me, config) = tokio::join!(cloud.fluxlink_me(APP_ID), cloud.fluxlink_config(APP_ID));
    // 规则只用来补充说明，读不到时其余照常显示。
    let config = config
        .inspect_err(|error| tracing::debug!(error = %error, "reading the community rule failed"))
        .ok();
    Ok(project(me?, config, now_ms))
}

fn project(me: Me, config: Option<Config>, now_ms: i64) -> CommunityAccountDto {
    let outdated = config.as_ref().is_some_and(|config| config.spec.min > SPEC);
    let rule = config.map(|config| config.acceleration);
    let blocked = (!me.eligible || outdated).then(|| CommunityBlockDto {
        // 账号本身不能使用时先说明那一项。
        reason: if me.eligible {
            "upgrade".to_owned()
        } else {
            me.reason.unwrap_or_default()
        },
        message: me.ban.as_ref().map(|ban| ban.reason.clone()),
        expires_at: me.ban.and_then(|ban| ban.expires_at),
    });
    let acceleration = me.acceleration.map(|own| {
        let device = own
            .devices
            .into_iter()
            .find(|device| device.current && device.app_id == i64::from(APP_ID));
        CommunityAccelerationDto {
            // 账号不能使用社区时，服务端仍按规则计算资格。
            available: own.available && blocked.is_none(),
            basis: own.basis,
            shared_minutes: own.shared_minutes,
            remaining_minutes: own.remaining_minutes,
            exchange_percent: rule.as_ref().and_then(|rule| rule.exchange_percent),
            device_limit: own.device_limit,
            enforce_at: rule
                .and_then(|rule| rule.enforce_at)
                .filter(|at| at.saturating_mul(1000) > now_ms),
            counted_as_sharing: device.as_ref().is_some_and(|device| device.sharing),
            not_counted_reason: device.and_then(|device| device.reason),
        }
    });
    CommunityAccountDto {
        updated_at_unix_ms: now_ms,
        blocked,
        acceleration,
        month: me.contribution_month,
    }
}
