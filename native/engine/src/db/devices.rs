//! 局域网互联设备与站点登录资料。

use sqlx::Row;
use sqlx::any::AnyRow;

/// 已配对设备的持久化行（link 名册）。`candidates` 为 JSON 数组文本；上层
/// （`link::store`）负责反序列化为强类型 `PeerRecord`。
pub struct LinkDeviceRow {
    pub fingerprint: String,
    pub identity_pub: Vec<u8>,
    pub name: String,
    pub platform: String,
    pub link_secret: Vec<u8>,
    pub candidates_json: String,
    pub paired_at: i64,
    pub last_seen_at: i64,
}

pub(super) fn link_device_from_row(row: &AnyRow) -> Result<LinkDeviceRow, sqlx::Error> {
    Ok(LinkDeviceRow {
        fingerprint: row.try_get("fingerprint")?,
        identity_pub: row.try_get("identity_pub")?,
        name: row.try_get("name")?,
        platform: row.try_get("platform")?,
        link_secret: row.try_get("link_secret")?,
        candidates_json: row.try_get("candidates")?,
        paired_at: row.try_get("paired_at")?,
        last_seen_at: row.try_get("last_seen_at")?,
    })
}
