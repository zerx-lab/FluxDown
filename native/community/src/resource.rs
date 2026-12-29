//! 一次下载能否进入社区。只要有一项不能确定是公开的，就按私有处理，不发出任何请求。
//!
//! 控制面只看得到最初的地址和参数名；重定向、实际连接的地址和路径里的随机秘密只能在这里排除。

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use fluxdown_engine::peer_source::PeerQuery;
use url::{Host, Url};

/// JSON 数字可以精确表示的最大整数。
const MAX_TOTAL: u64 = (1 << 53) - 1;
const MAX_URL: usize = 2048;
const MAX_ETAG: usize = 256;
/// 这么长的连续字母数字串视为随机标识。
const RANDOM_RUN: usize = 20;
/// 较短的一串在字母与数字、大小写之间反复切换时同样算。
const MIXED_RUN: usize = 10;
const MIXED_JUMPS: usize = 4;

/// 这么长的一串数字视为编号，例如聊天附件。日期与时间戳更短。
const DIGIT_RUN: usize = 15;
/// 凭链接访问的分享站点与内网穿透域名，包括子域名。它们的标识可以很短，看不出来是随机的。
/// 名单不可能完整；控制面另外要求多个互不相关的用户上报同一地址之后才放行。
const SHARING_HOSTS: &[&str] = &[
    "0x0.st",
    "115.com",
    "123pan.com",
    "1drv.ms",
    "api.telegram.org",
    "4shared.com",
    "aliyundrive.com",
    "alipan.com",
    "baidupcs.com",
    "bashupload.com",
    "box.com",
    "boxcloud.com",
    "catbox.moe",
    "cowtransfer.com",
    "ctfile.com",
    "discord.com",
    "discordapp.com",
    "docs.google.com",
    "docs.qq.com",
    "drive.google.com",
    "dropbox.com",
    "dropboxusercontent.com",
    "feishu.cn",
    "file.io",
    "ftn.qq.com",
    "gofile.io",
    "googleusercontent.com",
    "icloud.com",
    "icloud-content.com",
    "jianguoyun.com",
    "larksuite.com",
    "live.com",
    "loca.lt",
    "mediafire.com",
    "media.discordapp.net",
    "mega.nz",
    "ngrok-free.app",
    "ngrok-free.dev",
    "ngrok.app",
    "ngrok.dev",
    "ngrok.io",
    "onedrive.com",
    "pan.baidu.com",
    "pcloud.com",
    "pixeldrain.com",
    "quark.cn",
    "sendspace.com",
    "serveo.net",
    "sharepoint.com",
    "slack-files.com",
    "slack.com",
    "tmpfiles.org",
    "transfer.sh",
    "trycloudflare.com",
    "ts.net",
    "uguu.se",
    "we.tl",
    "wenshushu.cn",
    "weiyun.com",
    "wetransfer.com",
    "workupload.com",
];

/// 可以发给控制面的公开 HTTP 文件。只能由 [`Resource::admit`] 得到。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Resource {
    url: String,
    total_bytes: u64,
    etag: String,
}

impl Resource {
    #[must_use]
    pub fn admit(query: &PeerQuery) -> Option<Self> {
        let mut url = Url::parse(&query.url).ok()?;
        // 任务里的地址可能没有规范化，因此比较解析之后的。
        let mut whole = false;
        for hop in &query.route {
            let landed = Url::parse(&hop.url).ok()?;
            if !hop.address.is_some_and(is_public) || !is_open(&landed) {
                return None;
            }
            whole |= landed == url;
        }
        if !whole || !(1..=MAX_TOTAL).contains(&query.total_bytes) || !is_strong_etag(&query.etag) {
            return None;
        }
        url.set_fragment(None);
        (url.as_str().len() <= MAX_URL).then(|| Self {
            url: url.into(),
            total_bytes: query.total_bytes,
            etag: query.etag.clone(),
        })
    }

    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    #[must_use]
    pub const fn total_bytes(&self) -> u64 {
        self.total_bytes
    }

    /// 源站给出的文件名。用户在本机可能改过名，那个名字不得外传。
    pub(crate) fn file_name(&self) -> String {
        let url = Url::parse(&self.url).ok();
        let last = url
            .as_ref()
            .and_then(|url| url.path_segments()?.next_back())
            .and_then(decoded)
            .filter(|name| !name.is_empty());
        last.or_else(|| Some(url.as_ref()?.host_str()?.to_owned()))
            .unwrap_or_default()
    }

    #[must_use]
    pub fn etag(&self) -> &str {
        &self.etag
    }
}

fn is_strong_etag(raw: &str) -> bool {
    raw.len() <= MAX_ETAG
        && raw
            .strip_prefix('"')
            .and_then(|rest| rest.strip_suffix('"'))
            .is_some_and(|tag| !tag.is_empty() && !tag.chars().any(|c| c == '"' || c.is_control()))
}

/// 地址本身不含任何可能的秘密。参数名认不全，因此带查询参数的一律不算。
fn is_open(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none_or(str::is_empty)
        && url.host().is_some_and(|host| is_public_host(&host))
        && url
            .host_str()
            .is_some_and(|host| !host.split('.').any(is_random))
        && is_open_path(url.path())
}

fn is_open_path(path: &str) -> bool {
    let (mut shared, mut own_cloud) = (false, false);
    for segment in path.split('/') {
        // 解不开或反复编码的，看不出里面是什么。
        let Some(segment) = decoded(segment) else {
            return false;
        };
        if segment.contains([':', '=', ';', '/', '?']) || is_random(&segment) {
            return false;
        }
        // 分享链接的标识可以很短，靠它前面的路由识别。
        let short_id = |c: char| c.is_ascii_digit() || c.is_ascii_uppercase();
        if shared && segment.contains(short_id) {
            return false;
        }
        let route = segment.to_ascii_lowercase();
        // `/s/<任意名称>/download` 是自建网盘的分享链接。
        if own_cloud && route == "download" {
            return false;
        }
        own_cloud = shared;
        if matches!(route.as_str(), "share" | "shared" | "sharing" | "invite") {
            return false;
        }
        shared = matches!(
            route.as_str(),
            "s" | "d" | "f" | "t" | "u" | "attachment" | "attachments" | "sh"
        );
    }
    true
}

/// 百分号解码到不再变化；非 UTF-8 的字节替换掉，不影响对 ASCII 的判断。
fn decoded(segment: &str) -> Option<String> {
    let mut text = segment.to_owned();
    for _ in 0..3 {
        if !text.contains('%') {
            return Some(text);
        }
        let mut bytes = Vec::with_capacity(text.len());
        let mut rest = text.as_bytes();
        while let Some((&first, tail)) = rest.split_first() {
            let pair = tail
                .get(..2)
                .and_then(|pair| std::str::from_utf8(pair).ok());
            let pair = pair.filter(|pair| pair.bytes().all(|byte| byte.is_ascii_hexdigit()));
            match pair.and_then(|pair| u8::from_str_radix(pair, 16).ok()) {
                Some(byte) if first == b'%' => {
                    bytes.push(byte);
                    rest = &tail[2..];
                }
                _ => {
                    bytes.push(first);
                    rest = tail;
                }
            }
        }
        text = String::from_utf8_lossy(&bytes).into_owned();
    }
    None
}

/// 含有可能是随机标识的一串：分享链接、UUID、令牌。宁可错判，错判只是不加速。
fn is_random(text: &str) -> bool {
    let long = text.split(|c: char| !c.is_ascii_alphanumeric()).any(|run| {
        run.len() >= RANDOM_RUN
            || run.len() >= DIGIT_RUN && run.bytes().all(|byte| byte.is_ascii_digit())
            || (run.len() >= MIXED_RUN && jumps(run) >= MIXED_JUMPS)
    });
    // base64 与带分隔符的十六进制。
    let grouped = text
        .split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '+')))
        .any(|run| {
            let has = |test: fn(&u8) -> bool| run.as_bytes().iter().any(test);
            let digits = run.bytes().filter(|byte| byte.is_ascii_hexdigit()).count();
            let separators = run
                .bytes()
                .filter(|byte| !byte.is_ascii_alphanumeric())
                .count();
            has(u8::is_ascii_digit)
                && (run.len() >= RANDOM_RUN
                    && has(u8::is_ascii_uppercase)
                    && has(u8::is_ascii_lowercase)
                    || digits >= RANDOM_RUN
                        && digits + separators == run.len()
                        && has(u8::is_ascii_alphabetic))
        });
    long || grouped
}

/// 相邻字符在小写、大写、数字之间切换的次数。
fn jumps(run: &str) -> usize {
    let class = |byte: u8| (byte.is_ascii_digit(), byte.is_ascii_uppercase());
    let pairs = run.as_bytes().windows(2);
    pairs
        .filter(|pair| matches!(pair, [a, b] if class(*a) != class(*b)))
        .count()
}

fn is_public_host(host: &Host<&str>) -> bool {
    match host {
        Host::Domain(name) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            name.contains('.')
                && ![
                    ".localhost",
                    ".local",
                    ".internal",
                    ".localdomain",
                    ".lan",
                    ".home.arpa",
                ]
                .iter()
                .any(|suffix| name.ends_with(suffix))
                && !SHARING_HOSTS.iter().any(|shared| {
                    let label = name.strip_suffix(shared);
                    label.is_some_and(|label| label.is_empty() || label.ends_with('.'))
                })
        }
        Host::Ipv4(ip) => is_public_v4(*ip),
        Host::Ipv6(ip) => is_public_v6(*ip),
    }
}

/// 代理软件的假地址（198.18.0.0/15）不算公网，经 TUN 代理的下载因此被排除。
fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => is_public_v4(ip),
        IpAddr::V6(ip) => is_public_v6(ip),
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_documentation()
        || a == 0
        || a >= 224
        || (a == 100 && (64..128).contains(&b))
        || (a == 192 && b == 0 && c == 0)
        || (a == 198 && matches!(b, 18 | 19)))
}

/// 只认全球单播地址，以及能看出里面是公网 IPv4 的各种转换地址。
fn is_public_v6(ip: Ipv6Addr) -> bool {
    let join = |high: u16, low: u16| Ipv4Addr::from((u32::from(high) << 16) | u32::from(low));
    match ip.segments() {
        // 映射、NAT64、6to4。
        [0, 0, 0, 0, 0, 0xffff, high, low]
        | [0x64, 0xff9b, 0, 0, 0, 0, high, low]
        | [0x2002, high, low, ..] => is_public_v4(join(high, low)),
        // Teredo 等协议专用地址与文档地址。
        [0x2001, second, ..] => second >= 0x200 && second != 0x0db8,
        [first, ..] => (0x2000..0x4000).contains(&first),
    }
}

#[cfg(test)]
mod tests {
    use fluxdown_engine::peer_source::OriginHop;

    use super::*;

    fn query(hops: &[(&str, Option<&str>)]) -> PeerQuery {
        PeerQuery {
            task_id: "t".into(),
            url: hops
                .first()
                .map(|(url, _)| (*url).to_owned())
                .unwrap_or_default(),
            total_bytes: 10,
            etag: "\"v1\"".into(),
            last_modified: String::new(),
            route: hops
                .iter()
                .map(|(url, address)| OriginHop {
                    url: (*url).to_owned(),
                    address: address.and_then(|ip| ip.parse().ok()),
                })
                .collect(),
        }
    }

    const PUBLIC: Option<&str> = Some("1.1.1.1");

    #[test]
    fn ordinary_public_files_are_admitted() {
        for url in [
            "https://releases.ubuntu.com/24.04/ubuntu-24.04.1-desktop-amd64.iso",
            "https://dl.google.com/go/go1.23.4.linux-amd64.tar.gz",
            "http://mirror.example.org/debian/pool/main/l/linux/linux-image-6.12.6-amd64_6.12.6-1_amd64.deb",
            "https://cdn.example.org/%E4%B8%AD%E6%96%87.zip",
            "https://github.com/BurntSushi/ripgrep/releases/download/14.1.1/ripgrep-14.1.1.zip",
            "https://download.mozilla.org/pub/firefox/releases/133.0/win64/zh-CN/Firefox%20Setup%20133.0.exe",
            "https://deb.debian.org/debian/pool/main/s/systemd/systemd_257.1-3_amd64.deb",
            "https://dldir1.qq.com/qqfile/qq/QQNT/Windows/QQ_9.9.17_x64.exe",
            "https://td.telegram.org/tx64/tsetup-x64.5.10.3.exe",
            "https://example.com/builds/20261229123456/app.zip",
            "https://notbox.com/files/app.zip",
        ] {
            let admitted = Resource::admit(&query(&[(url, PUBLIC)]));
            assert_eq!(admitted.as_ref().map(Resource::url), Some(url));
        }
        let hops = [
            ("https://example.com/a.iso#top", PUBLIC),
            ("https://cdn.example.net/a.iso", Some("2606:4700::1111")),
        ];
        let admitted = Resource::admit(&query(&hops));
        assert_eq!(
            admitted.as_ref().map(Resource::url),
            Some("https://example.com/a.iso")
        );
    }

    #[test]
    fn a_task_url_need_not_be_normalized() {
        let mut query = query(&[("https://cdn.example.org/%E4%B8%AD%E6%96%87.zip", PUBLIC)]);
        query.url = "https://CDN.example.org/中文.zip".into();
        let admitted = Resource::admit(&query).unwrap();
        assert_eq!(admitted.url(), query.route[0].url);
    }

    #[test]
    fn anything_that_may_be_private_is_refused() {
        for url in [
            "https://store.example.com/download/3f2a9c81-d04e-4b77-a6aa-01bc23de45f6/a.zip",
            "https://store.example.com/download/3F2A9C81-D04E-4B77-A6AA-01BC23DE45F6/a.zip",
            "https://example.com/s/abc123def456ghi/a.zip",
            "https://example.com/get/abc123def456ghi/a.zip",
            "https://example.com/s/x7Kq2/a.zip",
            "https://example.com/share/holiday/a.zip",
            "https://example.com/dl/qwertyuiopasdfghjklzxcv/a.zip",
            "https://example.com/dl/83920183746501928374/a.zip",
            "https://example.com/dl/aB3+dE6+gH9+jK2+mN5+pQ8/a.zip",
            "https://example.com/dl/aB3%2BdE6%2BgH9%2BjK2%2BmN5%2BpQ8/a.zip",
            "https://example.com/dl/%61%62c123def456ghi/a.zip",
            "https://example.com/hdnts%253dexp/a.iso",
            "https://example.com/a%2525252541.iso",
            "https://pub-0123456789abcdef0123456789abcdef.r2.dev/a.iso",
            "https://user:pw@example.com/a.iso",
            "https://pixeldrain.com/api/file/AbC12xYz",
            "https://files.catbox.moe/a1b2c3.zip",
            "https://Transfer.SH./AbC123/a.zip",
            "https://cdn.discordapp.com/attachments/1190000000/1190000001/a.zip",
            "https://chat.example.com/files/1190123456789012345/a.zip",
            "https://cloud.example.com/s/holiday/download",
            "https://ab12-34-56.ngrok-free.app/a.iso",
            "https://example.com/a.iso?token=x",
            "https://example.com/a.iso?k=8f3c",
            "https://example.com/hdnts=exp/a.iso",
            "https://example.com/hdnts%3Dexp/a.iso",
            "https://api.telegram.org/file/bot123:AAAAAAAAAAAAAAAAAAAAAAAA/a.iso",
            "https://example.com/s/1AbC_dEfGhIjKlMnOpQrSt/a.iso",
            "https://example.com/d/3f2a9c81d04e5b7766aa01bc/a.iso",
            "https://nas/a.iso",
            "https://files.lan/a.iso",
            "https://192.168.1.2/a.iso",
            "https://[fd00::1]/a.iso",
            "ftp://example.com/a.iso",
        ] {
            assert_eq!(Resource::admit(&query(&[(url, PUBLIC)])), None, "{url}");
        }
    }

    #[test]
    fn every_hop_and_every_connected_address_counts() {
        let start = "https://example.com/a.iso";
        for hops in [
            // 公开地址重定向到临时签名的地址。
            &[(start, PUBLIC), ("https://cdn.example.com/a?sig=1", PUBLIC)][..],
            &[
                (start, PUBLIC),
                ("https://192.168.1.2/a.iso", Some("192.168.1.2")),
            ],
            // 域名解析到内网、代理的假地址，或不知道连到了哪里。
            &[(start, Some("10.0.0.8"))],
            &[(start, Some("198.18.0.5"))],
            &[(start, Some("::ffff:127.0.0.1"))],
            &[(start, Some("fec0::1"))],
            &[(start, Some("64:ff9b:1::1"))],
            &[(start, Some("::ffff:0:192.168.1.2"))],
            &[(start, Some("2001:0:4136:e378::1"))],
            &[(start, None)],
            &[],
        ] {
            assert_eq!(Resource::admit(&query(hops)), None, "{hops:?}");
        }
        let mut other = query(&[(start, PUBLIC)]);
        other.url = "https://example.com/b.iso".into();
        assert_eq!(Resource::admit(&other), None);
    }

    #[test]
    fn size_and_etag_must_identify_one_version() {
        let valid = query(&[("https://example.com/a.iso", PUBLIC)]);
        for total_bytes in [0, MAX_TOTAL + 1] {
            let query = PeerQuery {
                total_bytes,
                ..valid.clone()
            };
            assert_eq!(Resource::admit(&query), None);
        }
        for etag in ["", "W/\"v1\"", "v1", "\"\"", "\"a\"b\""] {
            let query = PeerQuery {
                etag: etag.into(),
                ..valid.clone()
            };
            assert_eq!(Resource::admit(&query), None, "{etag}");
        }
        assert!(Resource::admit(&valid).is_some());
    }
}
