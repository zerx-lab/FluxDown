//! A declaration is not a verified feed. Keep the page and its alternatives in the editor only.

use fluxdown_protocol::{
    RssFeedCandidate, RssSourceDto, RssValidateRequest, RssValidateResponse,
    download_diagnostics::{Finding, preview_guidance},
};
use gpui::{App, Context, SharedString, Window};

use super::{BUILTIN_PROVIDER_ID, Editor, Kind, Tab, ValidatedFeed, source::unchanged};

pub(super) struct Selection {
    page: String,
    pub(super) candidates: Vec<RssFeedCandidate>,
    pub(super) selected: Option<usize>,
}

pub(super) struct Preview {
    pub(super) selection: Option<Selection>,
    pub(super) validated: Option<ValidatedFeed>,
    // Existing, unchanged subscriptions can be edited without a fetch, but once a preview
    // is requested even that shortcut must not authorize a pending choice or failed retry.
    attempted: bool,
    credential_address: SharedString,
}

enum Outcome {
    Choose,
    Failed(Option<Finding>),
    Verified { clear_credentials: bool },
}

impl Preview {
    pub(super) fn new(address: SharedString) -> Self {
        Self {
            selection: None,
            validated: None,
            attempted: false,
            credential_address: address,
        }
    }

    pub(super) fn begin(&mut self, address: SharedString) {
        self.attempted = true;
        self.validated = None;
        self.bind_credentials(address);
    }

    pub(super) fn bind_credentials(&mut self, address: SharedString) {
        self.credential_address = address;
    }

    fn edit_address(&mut self, address: SharedString) -> bool {
        self.selection = None;
        self.validated = None;
        let bound = &self.credential_address;
        if bound.trim().is_empty() {
            if ordinary_http(&address) {
                self.bind_credentials(address);
            }
            return false;
        }
        (ordinary_http(bound) || ordinary_http(&address)) && !same_origin(bound, &address)
    }

    pub(super) fn needs_choice(&self) -> bool {
        self.selection
            .as_ref()
            .is_some_and(|s| s.selected.is_none())
    }

    pub(super) fn cross_origin(&self, address: &str) -> bool {
        self.selection.as_ref().is_some_and(|selection| {
            selection.selected.is_some_and(|index| {
                !selection.candidates[index].same_origin || !same_origin(&selection.page, address)
            })
        })
    }

    pub(super) fn discovery_page(&self) -> Option<&str> {
        let selection = self.selection.as_ref()?;
        selection.selected.map(|_| selection.page.as_str())
    }

    pub(super) fn eligible(
        &self,
        request: &RssValidateRequest,
        existing: Option<&RssSourceDto>,
    ) -> bool {
        self.validated
            .as_ref()
            .is_some_and(|feed| same_request(&feed.request, request))
            || (!self.attempted && existing.is_some_and(|source| unchanged(source, request)))
    }

    fn select(&mut self, index: usize, current: &str) -> Option<(String, bool)> {
        let selection = self.selection.as_mut()?;
        if selection.selected == Some(index) {
            return None;
        }
        let candidate = selection.candidates.get(index)?;
        let clear = !candidate.same_origin || !same_origin(current, &candidate.url);
        selection.selected = Some(index);
        self.validated = None;
        Some((candidate.url.clone(), clear))
    }

    fn finish(
        &mut self,
        mut request: RssValidateRequest,
        response: RssValidateResponse,
        filter: Option<serde_json::Value>,
    ) -> Outcome {
        if !response.error.is_empty() || response.finding.is_some() {
            return Outcome::Failed(response.finding);
        }
        if !response.candidates.is_empty() {
            if !request.discover || request.discovery_page.is_some() {
                return Outcome::Failed(None);
            }
            self.selection = Some(Selection {
                page: request.url,
                candidates: response.candidates,
                selected: None,
            });
            return Outcome::Choose;
        }
        let mut clear_credentials = false;
        if request.discover && request.url != response.url {
            if !ordinary_http(&response.url) {
                return Outcome::Failed(None);
            }
            clear_credentials = !same_origin(&request.url, &response.url);
            if clear_credentials {
                request.cookies.clear();
                request.provider_config.clear();
            }
            request.url = response.url;
        }
        self.validated = Some(ValidatedFeed {
            request,
            title: response.feed_title,
            items: response.items,
            filter,
        });
        Outcome::Verified { clear_credentials }
    }
}

// Only carry credentials when the HTTP authority is unambiguous. Unlike a hostname-only
// comparison this includes the scheme and port, and never treats userinfo as a host.
fn origin(address: &str) -> Option<(&str, &str)> {
    let address = address.trim();
    if Kind::detect(address, BUILTIN_PROVIDER_ID) != Kind::Feed {
        return None;
    }
    let (scheme, rest) = address.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.contains(['@', '\\']) {
        return None;
    }
    let default_port = if scheme.eq_ignore_ascii_case("https") {
        ":443"
    } else {
        ":80"
    };
    Some((
        scheme,
        authority.strip_suffix(default_port).unwrap_or(authority),
    ))
}

pub(super) fn ordinary_http(address: &str) -> bool {
    origin(address).is_some()
}

fn same_origin(a: &str, b: &str) -> bool {
    matches!((origin(a), origin(b)), (Some((s, h)), Some((t, k)))
        if s.eq_ignore_ascii_case(t) && h.eq_ignore_ascii_case(k))
}

pub(super) fn same_request(a: &RssValidateRequest, b: &RssValidateRequest) -> bool {
    a.discover == b.discover
        && a.discovery_page == b.discovery_page
        && a.source_id == b.source_id
        && a.provider_id == b.provider_id
        && a.provider_config == b.provider_config
        && a.url == b.url
        && a.cookies == b.cookies
        && a.user_agent == b.user_agent
        && a.proxy_url == b.proxy_url
}

impl Editor {
    pub(super) fn clear_source_credentials(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !cfg!(target_os = "macos") {
            return;
        }
        for field in [&self.cookies, &self.provider_config] {
            if !field.read(cx).value().is_empty() {
                field.update(cx, |input, cx| input.set_value("", window, cx));
            }
        }
        self.preview.credential_address = SharedString::default();
    }

    pub(super) fn change_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !cfg!(target_os = "macos") {
            return;
        }
        if self.preview.edit_address(self.url.read(cx).value()) {
            self.clear_source_credentials(window, cx);
        }
    }

    pub(super) fn choose_feed(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.saving || self.validating {
            return;
        }
        let Some((url, clear)) = self.preview.select(index, &self.url.read(cx).value()) else {
            return;
        };
        if clear {
            self.clear_source_credentials(window, cx);
        }
        self.url
            .update(cx, |input, cx| input.set_value(url, window, cx));
        self.include_existing = false;
        self.invalidate();
        cx.notify();
    }

    pub(super) fn receive_preview(
        &mut self,
        request: RssValidateRequest,
        response: RssValidateResponse,
        filter: Option<serde_json::Value>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !request.discover && !response.error.is_empty() {
            if self.kind(cx).optional_test() {
                self.remote_failed(&response.error, super::Intent::Test, window, cx);
            } else if self.kind(cx).directory() {
                self.fail("rssDirectoryFailed", cx);
            } else {
                self.error = Some(response.error);
            }
            return;
        }
        match self.preview.finish(request, response, filter) {
            Outcome::Choose => self.tab = Tab::Basic,
            Outcome::Failed(finding) => {
                self.error = Some(self.preview_error(&finding.unwrap_or_default(), cx));
            }
            Outcome::Verified { clear_credentials } => {
                if clear_credentials {
                    self.clear_source_credentials(window, cx);
                }
                if let Some(feed) = &self.preview.validated
                    && feed.request.discover
                    && self.url.read(cx).value().trim() != feed.request.url
                {
                    self.url.update(cx, |input, cx| {
                        input.set_value(feed.request.url.clone(), window, cx)
                    });
                    self.preview.bind_credentials(self.url.read(cx).value());
                    self.include_existing = false;
                }
            }
        }
    }

    fn preview_error(&self, finding: &Finding, cx: &App) -> String {
        let (code, key) = preview_guidance(finding);
        let mut reason = self.t(&format!("downloadDiag_{code}"), cx).to_string();
        if let Some(value) = finding.value {
            reason = reason.replace("{value}", &value.to_string());
        }
        let step = self.t(&format!("guideStep_{key}"), cx);
        let check = self.t("guideCheck_feedPreview", cx);
        format!("{reason}\n{step}\n{check}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const PAGE: &str = "https://news.example/首页";
    const LOCAL: &str = "https://news.example/地方.xml";
    const OTHER: &str = "https://news.example:8443/all";

    fn request(url: &str) -> RssValidateRequest {
        RssValidateRequest {
            discover: true,
            discovery_page: None,
            source_id: None,
            provider_id: BUILTIN_PROVIDER_ID.into(),
            provider_config: String::new(),
            url: url.into(),
            cookies: "sid=page".into(),
            proxy_url: "http://proxy.example".into(),
            user_agent: String::new(),
        }
    }

    fn response(url: &str) -> RssValidateResponse {
        RssValidateResponse {
            candidates: Vec::new(),
            finding: None,
            url: url.into(),
            feed_title: "News".into(),
            items: Vec::new(),
            error: String::new(),
        }
    }

    #[test]
    fn failed_choice_and_reselection_cannot_save_an_existing_page_or_previous_feed()
    -> Result<(), serde_json::Error> {
        let original = request(PAGE);
        let existing = serde_json::from_value(json!({
            "url": PAGE, "cookies": original.cookies, "proxyUrl": original.proxy_url,
        }))?;
        let mut preview = Preview::new(PAGE.into());
        assert!(preview.eligible(&original, Some(&existing)));
        preview.begin(PAGE.into());
        let mut page = response(PAGE);
        page.candidates = [LOCAL, OTHER]
            .into_iter()
            .map(|url| RssFeedCandidate {
                url: url.into(),
                title: String::new(),
                same_origin: url == LOCAL,
            })
            .collect();
        assert!(matches!(
            preview.finish(original.clone(), page, None),
            Outcome::Choose
        ));
        assert!(preview.needs_choice());
        assert!(!preview.eligible(&original, Some(&existing)));
        let (url, clear) = preview.select(0, PAGE).expect("first choice");
        assert_eq!(url, LOCAL);
        assert!(!clear);
        let mut local = request(&url);
        local.discovery_page = preview.discovery_page().map(str::to_owned);
        assert_eq!(local.discovery_page.as_deref(), Some(PAGE));
        preview.begin(LOCAL.into());
        let mut failure = response(LOCAL);
        failure.error = "rejected".into();
        assert!(matches!(
            preview.finish(local.clone(), failure, None),
            Outcome::Failed(_)
        ));
        assert!(!preview.eligible(&local, None));
        assert!(!preview.eligible(&original, Some(&existing)));
        preview.begin(LOCAL.into());
        assert!(matches!(
            preview.finish(local.clone(), response(LOCAL), None),
            Outcome::Verified {
                clear_credentials: false
            }
        ));
        assert!(preview.eligible(&local, None));
        assert!(!preview.eligible(&request(LOCAL), None));
        let (url, clear) = preview.select(1, LOCAL).expect("alternate");
        assert_eq!(url, OTHER);
        assert!(clear);
        assert!(preview.cross_origin(OTHER));
        assert!(!preview.eligible(&local, None));
        assert_eq!(preview.discovery_page(), Some(PAGE));
        assert!(preview.select(0, OTHER).expect("return to first").1);
        assert!(preview.edit_address(OTHER.into()));
        assert!(!preview.needs_choice());
        assert!(preview.discovery_page().is_none());
        assert!(!preview.eligible(&local, None));
        Ok(())
    }

    #[test]
    fn verified_destination_replaces_page_and_never_carries_cross_origin_credentials() {
        for (destination, cross_origin) in [(LOCAL, false), (OTHER, true)] {
            let mut preview = Preview::new(PAGE.into());
            let mut page = request(PAGE);
            page.provider_config = "private".into();
            preview.begin(PAGE.into());
            let outcome = preview.finish(page.clone(), response(destination), None);
            assert!(
                matches!(outcome, Outcome::Verified { clear_credentials } if clear_credentials == cross_origin)
            );
            assert!(!preview.eligible(&page, None));
            page.url = destination.into();
            if cross_origin {
                assert!(!preview.eligible(&page, None));
                page.cookies.clear();
                page.provider_config.clear();
            }
            assert!(preview.eligible(&page, None));
            page.proxy_url.clear();
            assert!(!preview.eligible(&page, None));
        }
    }

    #[test]
    fn credentials_entered_before_the_address_bind_to_the_first_http_source() {
        let mut draft = Preview::new(SharedString::default());
        draft.bind_credentials(SharedString::default());
        assert!(!draft.edit_address("https://".into()));
        assert!(!draft.edit_address(PAGE.into()));
        assert!(!draft.edit_address(LOCAL.into()));
        assert!(draft.edit_address(OTHER.into()));
    }

    #[test]
    fn failed_non_discovery_retry_requires_success_before_saving() -> Result<(), serde_json::Error>
    {
        let mut request = request(PAGE);
        request.discover = false;
        request.provider_id = "plugin.news".into();
        let existing = serde_json::from_value(json!({
            "providerId": request.provider_id, "url": PAGE,
            "cookies": request.cookies, "proxyUrl": request.proxy_url,
        }))?;
        let mut preview = Preview::new(PAGE.into());
        assert!(preview.eligible(&request, Some(&existing)));
        preview.begin(PAGE.into());
        let mut failure = response(PAGE);
        failure.error = "unavailable".into();
        assert!(matches!(
            preview.finish(request.clone(), failure, None),
            Outcome::Failed(_)
        ));
        assert!(!preview.eligible(&request, Some(&existing)));
        preview.begin(PAGE.into());
        assert!(matches!(
            preview.finish(request.clone(), response(PAGE), None),
            Outcome::Verified { .. }
        ));
        assert!(preview.eligible(&request, Some(&existing)));
        Ok(())
    }

    #[test]
    fn provider_switch_keeps_only_ordinary_http_and_compares_the_full_authority() {
        assert!(same_origin(PAGE, "HTTPS://NEWS.EXAMPLE:443/channel"));
        for address in [
            OTHER,
            "http://news.example/首页",
            "https://news.example.evil.invalid/feed",
            "https://news.example@evil.invalid/",
        ] {
            assert!(!same_origin(PAGE, address));
        }
        assert!(ordinary_http(PAGE));
        for address in [
            "https://user:password@example.org/",
            "ftp://host/in/",
            "plugin:channel",
            r"D:\下载\in",
        ] {
            assert!(!ordinary_http(address));
        }
    }
}
