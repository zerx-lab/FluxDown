//! Pure editor decisions. An address is never evidence of a directory grant.

use fluxdown_protocol::{RssSourceDto, RssValidateRequest};
use serde_json::{Value, json};

use crate::provider::{
    BUILTIN_PROVIDER_ID, DAV, FOLDER, FTP, FTPS, SFTP, directory_provider, normalize_provider_id,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Kind {
    Feed,
    Folder,
    Share,
    Ftp,
    Dav,
    Davs,
    Sftp,
    Ftps,
    FtpsImplicit,
    Plugin,
    Invalid,
}

impl Kind {
    pub(super) fn detect(address: &str, provider: &str) -> Self {
        let kind = Self::classify(address, provider);
        if kind.directory() && !cfg!(target_os = "macos") {
            Self::Invalid
        } else {
            kind
        }
    }

    fn classify(address: &str, provider: &str) -> Self {
        let address = address.trim();
        if address.is_empty() {
            return Self::Invalid;
        }
        if provider != BUILTIN_PROVIDER_ID {
            return Self::Plugin;
        }
        if ["\\\\", "//", "/mnt/"]
            .into_iter()
            .any(|prefix| address.starts_with(prefix))
        {
            return Self::Share;
        }
        if address.starts_with('/')
            || matches!(address.as_bytes(), [drive, b':', b'/' | b'\\', ..] if drive.is_ascii_alphabetic())
        {
            return Self::Folder;
        }
        let Some((scheme, rest)) = address.split_once("://") else {
            return Self::Invalid;
        };
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        if authority.is_empty()
            || authority.contains(char::is_whitespace)
            || address.contains(char::is_control)
        {
            return Self::Invalid;
        }
        if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") {
            return Self::Feed;
        }
        if authority.contains('@') || rest.contains(['?', '#', '\\']) {
            return Self::Invalid;
        }
        let Some(port) = remote_port(authority) else {
            return Self::Invalid;
        };
        if scheme.eq_ignore_ascii_case("ftp") {
            Self::Ftp
        } else if scheme.eq_ignore_ascii_case("dav") {
            Self::Dav
        } else if scheme.eq_ignore_ascii_case("davs") {
            Self::Davs
        } else if scheme.eq_ignore_ascii_case("sftp") {
            Self::Sftp
        } else if scheme.eq_ignore_ascii_case("ftps") {
            if port == Some(990) {
                Self::FtpsImplicit
            } else {
                Self::Ftps
            }
        } else {
            Self::Invalid
        }
    }

    pub(super) fn local(self) -> bool {
        matches!(self, Self::Folder | Self::Share)
    }

    pub(super) fn directory(self) -> bool {
        self.local() || self.remote()
    }

    pub(super) fn remote(self) -> bool {
        matches!(
            self,
            Self::Ftp | Self::Dav | Self::Davs | Self::Sftp | Self::Ftps | Self::FtpsImplicit
        )
    }

    pub(super) fn optional_test(self) -> bool {
        cfg!(target_os = "macos") && self.remote()
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Feed => "rssSourceFeed",
            Self::Folder => "rssSourceFolder",
            Self::Share => "rssSourceShare",
            Self::Ftp => "rssSourceFtp",
            Self::Dav => "rssSourceDav",
            Self::Davs => "rssSourceDavs",
            Self::Sftp => "rssSourceSftp",
            Self::Ftps => "rssSourceFtpsExplicit",
            Self::FtpsImplicit => "rssSourceFtpsImplicit",
            Self::Plugin => "rssSourcePlugin",
            Self::Invalid => "rssSourceInvalid",
        }
    }
}

// Parse only the authority for editor feedback. The daemon validates and binds the canonical root.
fn remote_port(authority: &str) -> Option<Option<u16>> {
    let port = if let Some(literal) = authority.strip_prefix('[') {
        let (host, tail) = literal.split_once(']')?;
        host.parse::<std::net::Ipv6Addr>().ok()?;
        if tail.is_empty() {
            return Some(None);
        }
        tail.strip_prefix(':')?
    } else {
        if authority.starts_with(':') || authority.contains(['[', ']', '%']) {
            return None;
        }
        let Some((_, port)) = authority.split_once(':') else {
            return Some(None);
        };
        port
    };
    if !port.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    port.parse::<std::num::NonZeroU16>()
        .ok()
        .map(|port| Some(port.get()))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Folder {
    pub id: String,
    pub path: String,
    pub output: String,
}

impl Folder {
    pub(super) fn parse(value: &Value) -> Option<Self> {
        let text = |key: &str| {
            value
                .get(key)?
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned)
        };
        Some(Self {
            id: text("id")?,
            path: text("path")?,
            output: text("saveDir")?,
        })
    }
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(super) enum Auth {
    Anonymous,
    Stored,
    Account,
}

impl Auth {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Anonymous => "rssFtpAnonymous",
            Self::Stored => "rssFtpStored",
            Self::Account => "rssFtpAccount",
        }
    }
}

pub(super) struct Directory {
    pub selected: Option<String>,
    pub folders: Vec<Folder>,
    pub temporary: Option<String>,
    pub loading: bool,
    pub confirming_revoke: bool,
    pub revoked: bool,
    pub allow_bt: bool,
    pub recursive: bool,
    pub watch: bool,
    pub auth: Auth,
    pub credential: Option<String>,
}

impl Directory {
    pub(super) fn new(source: Option<&RssSourceDto>) -> Self {
        let directory = source.filter(|s| directory_provider(&s.provider_id));
        let config = directory.and_then(|s| serde_json::from_str::<Value>(&s.provider_config).ok());
        let field = |key: &str| config.as_ref()?.get(key);
        let selected = directory
            .filter(|s| s.provider_id == FOLDER)
            .and_then(|s| s.url.strip_prefix("folder://"))
            .map(str::to_owned);
        let credential = directory
            .filter(|s| s.provider_id != FOLDER)
            .and_then(|_| field("credentialRef")?.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        Self {
            selected,
            folders: Vec::new(),
            temporary: None,
            loading: false,
            confirming_revoke: false,
            revoked: false,
            allow_bt: field("allowBt").and_then(Value::as_bool).unwrap_or(false),
            recursive: field("recursive").and_then(Value::as_bool).unwrap_or(false),
            watch: field("watch").and_then(Value::as_bool).unwrap_or(true),
            auth: if credential.is_some() {
                Auth::Stored
            } else if directory.is_some_and(|s| s.provider_id == SFTP) {
                Auth::Account
            } else {
                Auth::Anonymous
            },
            credential,
        }
    }

    pub(super) fn folder(&self) -> Option<&Folder> {
        let id = self.selected.as_deref()?;
        self.folders.iter().find(|f| f.id == id)
    }

    // Cancel, changing source and releasing the dialog may all run; only the
    // provisional grant belongs to this editor, and only while not saving.
    pub(super) fn take_temporary(&mut self) -> Option<String> {
        let id = self.temporary.take()?;
        self.folders.retain(|folder| folder.id != id);
        if self.selected.as_ref() == Some(&id) {
            self.selected = None;
        }
        Some(id)
    }

    pub(super) fn request(
        &self,
        kind: Kind,
        address: &str,
        source_id: Option<String>,
    ) -> RssValidateRequest {
        let (provider, url) = if kind.local() {
            (
                FOLDER,
                self.folder()
                    .map_or_else(String::new, |f| format!("folder://{}", f.id)),
            )
        } else {
            let provider = match kind {
                Kind::Dav | Kind::Davs => DAV,
                Kind::Sftp => SFTP,
                Kind::Ftps | Kind::FtpsImplicit => FTPS,
                Kind::Ftp => FTP,
                _ => unreachable!("directory request requires a directory address"),
            };
            (provider, address.trim().to_owned())
        };
        RssValidateRequest {
            discover: false,
            discovery_page: None,
            source_id,
            provider_id: provider.to_owned(),
            provider_config: self.config(kind),
            url,
            cookies: String::new(),
            user_agent: String::new(),
            proxy_url: String::new(),
        }
    }

    pub(super) fn config(&self, kind: Kind) -> String {
        let mut config = json!({"recursive": self.recursive});
        if kind.local() || kind == Kind::Ftp {
            config["allowBt"] = json!(kind.local() && self.allow_bt);
            config["watch"] = json!(kind == Kind::Folder && self.watch);
        }
        if kind.remote()
            && self.auth == Auth::Stored
            && let Some(reference) = &self.credential
        {
            config["credentialRef"] = json!(reference);
        }
        config.to_string()
    }
}

// Match the engine's runtime_reset_on_update: directory configuration changes scope
// or access, but a non-directory provider can use its configuration to select a feed.
pub(super) fn same_history(source: &RssSourceDto, request: &RssValidateRequest) -> bool {
    normalize_provider_id(&source.provider_id) == request.provider_id
        && source.url == request.url
        && (directory_provider(&request.provider_id)
            || source.provider_config == request.provider_config)
}

pub(super) fn initial_history(source: &RssSourceDto) -> bool {
    source.include_existing
        && match normalize_provider_id(&source.provider_id) {
            id if directory_provider(id) => true,
            BUILTIN_PROVIDER_ID => source.provider_config.is_empty(),
            _ => source.provider_config == source.provider_config.trim(),
        }
}

pub(super) fn unchanged(source: &RssSourceDto, request: &RssValidateRequest) -> bool {
    if !source.last_error.is_empty()
        || normalize_provider_id(&source.provider_id) != request.provider_id
        || source.url != request.url
        || source.cookies != request.cookies
        || source.user_agent != request.user_agent
        || source.proxy_url != request.proxy_url
    {
        return false;
    }
    match request.provider_id.as_str() {
        id if directory_provider(id) => {
            Directory::new(Some(source)).config(if id == FOLDER {
                Kind::Folder
            } else {
                Kind::classify(&request.url, BUILTIN_PROVIDER_ID)
            }) == request.provider_config
                || source.provider_config == request.provider_config
        }
        BUILTIN_PROVIDER_ID => true,
        _ => source.provider_config == request.provider_config,
    }
}

#[cfg(test)]
mod tests {
    use super::{Auth, Directory, Folder, Kind, unchanged};
    use serde_json::json;

    #[test]
    fn recognition_keeps_plugin_opt_in_and_rejects_embedded_ftp_credentials() {
        for (text, kind) in [
            ("HTTPS://feed.example/列表.json", Kind::Feed),
            ("ftp://alice:secret@host/", Kind::Invalid),
            ("ftp://host/?password=secret", Kind::Invalid),
            ("folder://unlisted", Kind::Invalid),
            ("channel:science", Kind::Invalid),
        ] {
            assert_eq!(Kind::detect(text, "rss"), kind, "{text}");
        }
        assert_eq!(Kind::detect("channel:science", "plugin"), Kind::Plugin);
        assert_eq!(Kind::detect("ftp://host/", "plugin"), Kind::Plugin);
    }

    #[test]
    fn directory_addresses_require_a_macos_desktop() {
        for (text, kind) in [
            ("/Users/名字/  inbox", Kind::Folder),
            (r"D:\下载 2024\  深层\Programs", Kind::Folder),
            (r"\\nas\共享\inbox", Kind::Share),
            ("//nas/share", Kind::Share),
            ("/mnt/共享目录", Kind::Share),
            ("FTP://[::1]:2121/dir/", Kind::Ftp),
        ] {
            let expected = if cfg!(target_os = "macos") {
                kind
            } else {
                Kind::Invalid
            };
            assert_eq!(Kind::detect(text, "rss"), expected, "{text}");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn remote_schemes_choose_the_right_backend_and_never_forward_http_credentials()
    -> Result<(), serde_json::Error> {
        for (url, kind, provider) in [
            ("dav://files/一  二/\u{1F5C2}/", Kind::Dav, "fluxdown.dav"),
            ("DAVS://nas.example:8443/共享/", Kind::Davs, "fluxdown.dav"),
            (
                "sftp://[2001:db8::1]:2222/文件/",
                Kind::Sftp,
                "fluxdown.sftp",
            ),
            ("ftps://host:21/990/", Kind::Ftps, "fluxdown.ftps"),
            ("ftps://host/", Kind::Ftps, "fluxdown.ftps"),
            (
                "ftps://[::1]:990/root/",
                Kind::FtpsImplicit,
                "fluxdown.ftps",
            ),
        ] {
            assert_eq!(Kind::detect(url, "rss"), kind);
            assert_eq!(Kind::detect(url, "custom"), Kind::Plugin);
            let source = serde_json::from_value(json!({
                "providerId": provider, "url": url,
                "providerConfig": r#"{"recursive":true,"credentialRef":"saved"}"#,
                "cookies": "private", "userAgent": "private", "proxyUrl": "private",
            }))?;
            let mut draft = Directory::new(Some(&source));
            assert_eq!(draft.auth, Auth::Stored);
            let request = draft.request(kind, url, None);
            assert_eq!(request.provider_id, provider);
            assert_eq!(request.url, url);
            assert!(
                request.cookies.is_empty()
                    && request.user_agent.is_empty()
                    && request.proxy_url.is_empty()
            );
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&request.provider_config)?,
                json!({"recursive": true, "credentialRef": "saved"})
            );
            draft.credential = Some("new".into());
            assert!(super::same_history(
                &source,
                &draft.request(kind, url, None)
            ));
            assert!(!super::same_history(
                &source,
                &draft.request(kind, "sftp://other/", None)
            ));
        }
        Ok(())
    }

    #[test]
    fn invalid_remote_authorities_do_not_enable_credential_entry() {
        for url in [
            "dav://user:pass@host/",
            "davs://host/path?secret",
            "sftp://host:0/",
            "sftp://host:65536/",
            "ftps://[bad]:990/",
            "ftps://:990/files/",
            "ftps://host:abc/files/",
            "sftp://host/#token",
        ] {
            assert_eq!(Kind::detect(url, "rss"), Kind::Invalid, "{url}");
        }
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn other_desktops_do_not_enable_new_remote_schemes() {
        for url in ["dav://nas/", "davs://nas/", "sftp://nas/", "ftps://nas/"] {
            assert_eq!(Kind::detect(url, "rss"), Kind::Invalid);
        }
        assert!(!Kind::Ftp.optional_test());
    }

    #[test]
    fn changing_plugin_channel_reopens_history_scope_but_directory_auth_does_not()
    -> Result<(), serde_json::Error> {
        for (provider, directory) in [("plugin.news", false), ("fluxdown.ftp", true)] {
            let mut source = serde_json::from_value::<fluxdown_protocol::RssSourceDto>(json!({
                "url": "https://example.org/news", "providerId": provider,
                "providerConfig": r#"{"channel":"a"}"#, "includeExisting": true,
            }))?;
            let mut request = serde_json::from_value::<fluxdown_protocol::RssValidateRequest>(
                serde_json::to_value(&source)?,
            )?;
            assert!(super::initial_history(&source));
            assert!(super::same_history(&source, &request));
            request.cookies = "changed".into();
            assert!(super::same_history(&source, &request));
            request.provider_config = r#"{"channel":"b"}"#.into();
            assert_eq!(super::same_history(&source, &request), directory);
            source.provider_config.push(' ');
            assert_eq!(super::initial_history(&source), directory);
            request.url.push_str("/other");
            assert!(!super::same_history(&source, &request));
        }
        Ok(())
    }

    #[test]
    fn changing_ftp_identity_or_credentials_requires_a_new_preview() -> Result<(), serde_json::Error>
    {
        let source = serde_json::from_value(json!({
            "url": "ftp://example.org/downloads/",
            "providerId": "fluxdown.ftp",
            "providerConfig": r#"{"credentialRef":"previous","watch":false,"allowBt":false}"#,
        }))?;
        let mut draft = Directory::new(Some(&source));
        let original = draft.request(Kind::Ftp, &source.url, None);
        assert!(unchanged(&source, &original));
        assert!(!unchanged(
            &source,
            &draft.request(Kind::Ftp, "ftp://elsewhere.example/", None)
        ));
        draft.auth = Auth::Anonymous;
        assert!(!unchanged(
            &source,
            &draft.request(Kind::Ftp, &source.url, None)
        ));
        draft.auth = Auth::Stored;
        draft.credential = Some("replacement".into());
        assert!(!unchanged(
            &source,
            &draft.request(Kind::Ftp, &source.url, None)
        ));
        Ok(())
    }

    #[test]
    fn recursion_is_opt_in_and_changing_scope_invalidates_preview() -> Result<(), serde_json::Error>
    {
        for (kind, provider, url) in [
            (Kind::Folder, "fluxdown.folder", "folder://approved"),
            (Kind::Share, "fluxdown.folder", "folder://approved"),
            (Kind::Ftp, "fluxdown.ftp", "ftp://example.org/in/"),
        ] {
            let mut source = serde_json::from_value::<fluxdown_protocol::RssSourceDto>(json!({
                "sourceId": "saved", "url": url, "providerId": provider,
                "providerConfig": r#"{"watch":false}"#,
            }))?;
            let mut draft = Directory::new(Some(&source));
            if kind.local() {
                draft.folders.push(Folder {
                    id: "approved".into(),
                    path: "/in".into(),
                    output: "/out".into(),
                });
            }
            let request = |draft: &Directory| draft.request(kind, url, Some("saved".into()));
            let shallow = request(&draft);
            assert!(unchanged(&source, &shallow));
            assert!(!draft.recursive);
            draft.recursive = true;
            let recursive = request(&draft);
            assert!(!unchanged(&source, &recursive));
            assert!(!super::super::same_request(&shallow, &recursive));
            let wire = serde_json::to_value(&recursive)?;
            assert_eq!(wire["sourceId"], "saved");
            assert_eq!(wire["url"], url);
            source.provider_config = recursive.provider_config;
            assert!(Directory::new(Some(&source)).recursive);
            assert!(!unchanged(&source, &shallow));
        }
        Ok(())
    }

    #[test]
    fn cancellation_releases_only_the_unsaved_grant_once() {
        let mut draft = Directory::new(None);
        for id in ["existing", "provisional"] {
            draft.folders.push(Folder {
                id: id.to_owned(),
                path: format!("/in/{id}"),
                output: "/downloads".into(),
            });
        }
        draft.selected = Some("existing".into());
        assert_eq!(draft.take_temporary(), None);
        assert_eq!(
            draft.request(Kind::Folder, "", None).url,
            "folder://existing"
        );

        draft.selected = Some("provisional".into());
        draft.temporary = draft.selected.clone();
        assert_eq!(draft.take_temporary().as_deref(), Some("provisional"));
        assert_eq!(draft.take_temporary(), None);
        assert!(
            draft
                .request(Kind::Folder, "/in/provisional", None)
                .url
                .is_empty()
        );
        draft.selected = Some("existing".into());
        assert_eq!(
            draft.request(Kind::Folder, "", None).url,
            "folder://existing"
        );
    }

    #[test]
    fn only_a_listed_grant_supplies_output_and_ftp_secrets_never_follow_a_folder()
    -> Result<(), serde_json::Error> {
        let mut draft = Directory::new(None);
        draft.selected = Some("other".into());
        let grant = json!({"id":"approved", "path":"/in", "saveDir":"/out"});
        draft.folders = Folder::parse(&grant).into_iter().collect();
        assert!(draft.folder().is_none());
        assert!(
            draft
                .request(Kind::Folder, "/private/path", None)
                .url
                .is_empty()
        );
        draft.selected = Some("approved".into());
        assert_eq!(draft.folder().map(|f| f.output.as_str()), Some("/out"));
        let request = draft.request(Kind::Folder, "/private/path", None);
        assert_eq!(request.source_id, None);
        assert_eq!(request.url, "folder://approved");
        assert!(!request.provider_config.contains("/private/path"));
        draft.auth = Auth::Stored;
        draft.credential = Some("private-reference".into());
        draft.allow_bt = true;
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&draft.config(Kind::Share))?,
            json!({"allowBt":true,"watch":false,"recursive":false})
        );
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&draft.config(Kind::Ftp))?,
            json!({"allowBt":false,"watch":false,"recursive":false,"credentialRef":"private-reference"})
        );
        draft.auth = Auth::Anonymous;
        assert!(!draft.config(Kind::Ftp).contains("credentialRef"));
        Ok(())
    }
}
