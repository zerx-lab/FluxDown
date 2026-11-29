use std::{borrow::Cow, fmt, marker::PhantomData};

use fluxdown_protocol::daemon::{CreateGroupRequest, DownloadRequest, ResolvePreviewRequest};
use serde::de::value::{CowStrDeserializer, MapAccessDeserializer, SeqAccessDeserializer};
use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};

/// Ignore the NMH-only resolver hint at the public HTTP boundary. Stream all
/// other fields into the original DTO so it still validates them normally.
pub(crate) struct PublicRequest<T>(pub T);

pub(crate) trait ClearBrowserOriginalUrl {
    fn clear_browser_original_url(&mut self);
}

macro_rules! clear_browser_original_url {
    ($($ty:ty),+ $(,)?) => {$(
        impl ClearBrowserOriginalUrl for $ty {
            fn clear_browser_original_url(&mut self) {
                self.browser_original_url = None;
            }
        }
    )+};
}

clear_browser_original_url!(DownloadRequest, ResolvePreviewRequest, CreateGroupRequest);

impl<'de, T: Deserialize<'de> + ClearBrowserOriginalUrl> Deserialize<'de> for PublicRequest<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(PublicRequestVisitor(PhantomData))
    }
}

struct PublicRequestVisitor<T>(PhantomData<T>);

impl<'de, T: Deserialize<'de> + ClearBrowserOriginalUrl> Visitor<'de> for PublicRequestVisitor<T> {
    type Value = PublicRequest<T>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON object or positional request array")
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        T::deserialize(MapAccessDeserializer::new(WithoutBrowserOriginalUrl(map)))
            .map(PublicRequest)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
        let mut request = T::deserialize(SeqAccessDeserializer::new(seq))?;
        request.clear_browser_original_url();
        Ok(PublicRequest(request))
    }
}

#[derive(Deserialize)]
struct FieldName<'a>(#[serde(borrow)] Cow<'a, str>);

struct WithoutBrowserOriginalUrl<A>(A);

impl<'de, A: MapAccess<'de>> MapAccess<'de> for WithoutBrowserOriginalUrl<A> {
    type Error = A::Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Self::Error> {
        while let Some(FieldName(key)) = self.0.next_key::<FieldName<'de>>()? {
            if key == "browserOriginalUrl" {
                self.0.next_value::<IgnoredAny>()?;
            } else {
                return seed.deserialize(CowStrDeserializer::new(key)).map(Some);
            }
        }
        Ok(None)
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<V::Value, Self::Error> {
        self.0.next_value_seed(seed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_request_skips_only_the_private_top_level_field() {
        let body = r#"{
            "url":"https://example.com/download",
            "browserOriginalUrl":"ignore",
            "browserOriginal\u0055rl":{"nested":[false,123,null]},
            "unknown":42,
            "headers":{"browserOriginalUrl":"preserve"}
        }"#;
        let parsed = serde_json::from_str::<PublicRequest<DownloadRequest>>(body);
        assert!(matches!(parsed, Ok(PublicRequest(dl))
            if dl.browser_original_url.is_none()
                && dl.headers.as_ref().and_then(|h| h.get("browserOriginalUrl")).map(String::as_str)
                    == Some("preserve")));
    }

    #[test]
    fn public_request_still_checks_payload_shape_and_public_fields() {
        for body in [
            r#"42"#,
            r#"{"url":"a","url":"b","browserOriginalUrl":null}"#,
            r#"{"url":42,"browserOriginalUrl":null}"#,
            r#"{"url":"a","browserOriginalUrl":[1,]}"#,
        ] {
            assert!(serde_json::from_str::<PublicRequest<DownloadRequest>>(body).is_err());
        }
    }

    #[test]
    fn public_request_accepts_legacy_positional_payloads() {
        let download = serde_json::from_str::<PublicRequest<DownloadRequest>>(
            r#"["https://example.com/download"]"#,
        );
        assert!(
            matches!(download, Ok(PublicRequest(dl)) if dl.url == "https://example.com/download")
        );
        let preview = serde_json::from_str::<PublicRequest<ResolvePreviewRequest>>(
            r#"["https://example.com/download","session=1","https://example.com/"]"#,
        );
        assert!(matches!(preview, Ok(PublicRequest(req))
            if req.cookies == "session=1" && req.referrer == "https://example.com/"));
        let group = serde_json::from_str::<PublicRequest<CreateGroupRequest>>(
            r#"["https://example.com/download","my group"]"#,
        );
        assert!(matches!(group, Ok(PublicRequest(req)) if req.group_name == "my group"));
    }

    #[test]
    fn internal_requests_still_reject_non_string_browser_original_url() {
        let body = r#"{"url":"https://example.com/download","browserOriginalUrl":[]}"#;
        assert!(serde_json::from_str::<DownloadRequest>(body).is_err());
        assert!(serde_json::from_str::<ResolvePreviewRequest>(body).is_err());
        assert!(serde_json::from_str::<CreateGroupRequest>(body).is_err());
    }
}
