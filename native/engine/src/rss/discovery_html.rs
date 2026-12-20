use std::cell::RefCell;

use html5ever::tokenizer::states::RawKind;
use html5ever::tokenizer::{BufferQueue, Tag, Token, TokenSink, TokenSinkResult, Tokenizer};
use url::Url;

use super::PreviewFailure;

const MAX_CANDIDATES: usize = 16;
const MAX_TITLE_BYTES: usize = 512;
const MAX_URL_BYTES: usize = 4096;
const HTML_CHUNK_BYTES: usize = 4096;

/// Extract declared feeds from the document head, without interpreting body markup.
pub(super) fn discover(bytes: &[u8], base: &Url) -> Result<Vec<(String, String)>, PreviewFailure> {
    let mut document = base.clone();
    document.set_fragment(None);
    let html = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    // A base after a link still controls that link. Resolve only after locating it,
    // rather than storing an unbounded list of untrusted declarations.
    let mut head = tokenize(
        html,
        Head {
            base: Some(document.clone()),
            document,
            base_seen: false,
            base_only: true,
            suspend: true,
            closed: false,
            template_depth: 0,
            raw_tag: None,
            declared: false,
            candidates: Vec::new(),
        },
    );
    head.base_seen = true;
    head.base_only = false;
    head.suspend = true;
    head.closed = false;
    head.template_depth = 0;
    head.raw_tag = None;
    let head = tokenize(html, head);
    if !head.candidates.is_empty() {
        Ok(head.candidates)
    } else if head.declared {
        Err(PreviewFailure::Invalid)
    } else {
        Err(PreviewFailure::Missing)
    }
}

fn tokenize(mut html: &[u8], head: Head) -> Head {
    let input = BufferQueue::default();
    let tokenizer = Tokenizer::new(
        HeadSink(RefCell::new(head)),
        html5ever::tokenizer::TokenizerOpts {
            // Only the document prefix, not each feed chunk, may contain a BOM.
            discard_bom: false,
            ..Default::default()
        },
    );
    while !html.is_empty() {
        let mut end = html.len().min(HTML_CHUNK_BYTES);
        // At most three trailing UTF-8 continuation bytes can belong to a
        // valid scalar. Keep progressing even if the input is malformed.
        let floor = end.saturating_sub(3);
        while end > floor && html.get(end).is_some_and(|byte| byte & 0xc0 == 0x80) {
            end -= 1;
        }
        let (chunk, rest) = html.split_at(end);
        let decoded = String::from_utf8_lossy(chunk);
        input.push_back(decoded.as_ref().into());
        html = rest;
        match tokenizer.feed(&input) {
            html5ever::tokenizer::TokenizerResult::Script(()) => {
                return tokenizer.sink.0.into_inner();
            }
            html5ever::tokenizer::TokenizerResult::Done => {
                // Character tokens cannot suspend html5ever; stop at this chunk
                // if unwrapped body text implicitly closed the head.
                if tokenizer.sink.0.borrow().finished() {
                    return tokenizer.sink.0.into_inner();
                }
            }
        }
    }
    // EOF emission must not request suspension: html5ever::Tokenizer::end
    // requires its sink to finish processing the EOF token synchronously.
    tokenizer.sink.0.borrow_mut().suspend = false;
    tokenizer.end();
    tokenizer.sink.0.into_inner()
}

struct Head {
    document: Url,
    base: Option<Url>,
    base_seen: bool,
    base_only: bool,
    suspend: bool,
    closed: bool,
    template_depth: usize,
    raw_tag: Option<&'static str>,
    declared: bool,
    candidates: Vec<(String, String)>,
}

impl Head {
    fn finished(&self) -> bool {
        self.closed
            || (self.base_only && self.base_seen)
            || (!self.base_only && self.candidates.len() == MAX_CANDIDATES)
    }

    fn base(&mut self, tag: &Tag) {
        if self.base_seen {
            return;
        }
        let Some(href) = attribute(tag, "href") else {
            return;
        };
        self.base_seen = true;
        // An empty first base keeps the document URL and still wins over later bases.
        if !href.trim().is_empty() {
            // An unsafe base must not turn a relative external URL into a same-origin URL.
            self.base = resolve(href, Some(&self.document));
        }
    }

    fn link(&mut self, tag: &Tag) {
        if self.base_only {
            return;
        }
        let alternate = attribute(tag, "rel").is_some_and(|rel| {
            rel.split_ascii_whitespace()
                .any(|part| part.eq_ignore_ascii_case("alternate"))
        });
        if !alternate || !attribute(tag, "type").is_some_and(feed_mime) {
            return;
        }
        self.declared = true;
        if self.candidates.len() == MAX_CANDIDATES {
            return;
        }
        let Some(href) = attribute(tag, "href") else {
            return;
        };
        let Some(url) = resolve(href, self.base.as_ref()) else {
            return;
        };
        if url == self.document || self.candidates.iter().any(|(_, old)| old == url.as_str()) {
            return;
        }
        let title = attribute(tag, "title").map(str::trim).unwrap_or_default();
        let mut end = title.len().min(MAX_TITLE_BYTES);
        while !title.is_char_boundary(end) {
            end -= 1;
        }
        let title = title.get(..end).unwrap_or_default();
        self.candidates.push((title.to_owned(), url.into()));
    }
}

struct HeadSink(RefCell<Head>);

impl TokenSink for HeadSink {
    type Handle = ();

    fn process_token(&self, token: Token, _: u64) -> TokenSinkResult<()> {
        let mut head = self.0.borrow_mut();
        // html5ever accepts suspension only from emit_current_tag.
        let can_suspend = head.suspend && matches!(&token, Token::TagToken(_));
        let result = head.process(token);
        if can_suspend && head.finished() {
            TokenSinkResult::Script(())
        } else {
            result
        }
    }
}

impl Head {
    fn process(&mut self, token: Token) -> TokenSinkResult<()> {
        let head = self;
        if head.closed {
            return TokenSinkResult::Continue;
        }
        let tag = match token {
            Token::TagToken(tag) => tag,
            Token::CharacterTokens(text)
                if head.raw_tag.is_none()
                    && head.template_depth == 0
                    && !text.chars().all(|ch| ch.is_ascii_whitespace()) =>
            {
                head.closed = true;
                return TokenSinkResult::Continue;
            }
            _ => return TokenSinkResult::Continue,
        };
        let name = tag.name.as_ref();
        if let Some(raw_tag) = head.raw_tag {
            if tag.kind == html5ever::tokenizer::EndTag && name == raw_tag {
                head.raw_tag = None;
            }
            return TokenSinkResult::Continue;
        }
        if name == "template" {
            if tag.kind == html5ever::tokenizer::StartTag {
                head.template_depth = head.template_depth.saturating_add(1);
            } else {
                head.template_depth = head.template_depth.saturating_sub(1);
            }
            return TokenSinkResult::Continue;
        }
        if tag.kind == html5ever::tokenizer::EndTag {
            if head.template_depth == 0 && matches!(name, "head" | "body" | "html") {
                head.closed = true;
            }
            return TokenSinkResult::Continue;
        }
        let raw = match name {
            "script" => Some(("script", RawKind::ScriptData)),
            "style" => Some(("style", RawKind::Rawtext)),
            "noframes" => Some(("noframes", RawKind::Rawtext)),
            "noscript" => Some(("noscript", RawKind::Rawtext)),
            "title" => Some(("title", RawKind::Rcdata)),
            // These may occur inside a template, whose content is never discovery input.
            "textarea" => Some(("textarea", RawKind::Rcdata)),
            "xmp" => Some(("xmp", RawKind::Rawtext)),
            "iframe" => Some(("iframe", RawKind::Rawtext)),
            "noembed" => Some(("noembed", RawKind::Rawtext)),
            _ => None,
        };
        if head.template_depth != 0 {
            if name == "plaintext" {
                return TokenSinkResult::Plaintext;
            }
            if let Some((name, kind)) = raw {
                head.raw_tag = Some(name);
                return TokenSinkResult::RawData(kind);
            }
            return TokenSinkResult::Continue;
        }
        match name {
            "html" | "head" | "meta" | "basefont" | "bgsound" => {}
            "base" => head.base(&tag),
            "link" => head.link(&tag),
            "script" | "style" | "noframes" | "noscript" | "title" => {
                if let Some((name, kind)) = raw {
                    head.raw_tag = Some(name);
                    return TokenSinkResult::RawData(kind);
                }
            }
            _ => head.closed = true,
        }
        TokenSinkResult::Continue
    }
}

fn attribute<'a>(tag: &'a Tag, name: &str) -> Option<&'a str> {
    tag.attrs
        .iter()
        .find(|attr| attr.name.ns.is_empty() && attr.name.local.as_ref() == name)
        .map(|attr| attr.value.as_ref())
}

fn feed_mime(value: &str) -> bool {
    let mime = value.split(';').next().unwrap_or_default().trim();
    [
        "application/rss+xml",
        "application/atom+xml",
        "application/rdf+xml",
        "text/rss+xml",
        "text/atom+xml",
        "application/xml",
        "text/xml",
        "application/feed+json",
        "application/json",
    ]
    .iter()
    .any(|supported| mime.eq_ignore_ascii_case(supported))
}

fn resolve(value: &str, base: Option<&Url>) -> Option<Url> {
    let value = value.trim();
    if value.is_empty() || value.len() > MAX_URL_BYTES {
        return None;
    }
    let mut url = Url::options().base_url(base).parse(value).ok()?;
    if !matches!(url.scheme(), "https" | "http")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    url.set_fragment(None);
    (url.as_str().len() <= MAX_URL_BYTES).then_some(url)
}

#[cfg(test)]
mod tests {
    use super::{HTML_CHUNK_BYTES, MAX_TITLE_BYTES, discover};
    use crate::rss::PreviewFailure;
    use url::Url;

    fn feeds(html: &str) -> Result<Vec<(String, String)>, PreviewFailure> {
        discover(
            html.as_bytes(),
            &Url::parse("https://example.org/page").unwrap(),
        )
    }

    #[test]
    fn resolves_base_entities_rel_and_mime_parameters() {
        let result = feeds(
            r#"<!doctype html><html><head><base href="https://feeds.example.net/blog/">
            <link rel="stylesheet ALTERNATE" type="Application/Atom+XML; charset=utf-8"
                  href="feed?a=1&amp;b=2#part" title="News &amp; updates">
            <base href="https://ignored.example/"></head>"#,
        )
        .unwrap();
        assert_eq!(
            result,
            vec![(
                "News & updates".into(),
                "https://feeds.example.net/blog/feed?a=1&b=2".into()
            )]
        );
    }

    #[test]
    fn late_base_applies_to_earlier_links_and_bom_is_ignored() {
        let result = feeds(
            "\u{feff}<link rel=alternate type=text/xml href=feed><base href='https://other.example/rss/'>",
        )
        .unwrap();
        assert_eq!(
            result,
            vec![(String::new(), "https://other.example/rss/feed".into())]
        );
    }

    #[test]
    fn empty_first_base_keeps_document_and_does_not_allow_empty_feed_href() {
        for href in ["", "  "] {
            let html = format!(
                "<base href='{href}'><base href='https://other.example/'>\
                 <link rel=alternate type=text/xml href=''>\
                 <link rel=alternate type=text/xml href='feed'>"
            );
            assert_eq!(
                feeds(&html).unwrap(),
                vec![(String::new(), "https://example.org/feed".into())]
            );
        }
    }

    #[test]
    fn omitted_head_ends_at_body_content() {
        let result = feeds(
            r#"<html><meta charset=utf-8><link rel=alternate type=text/xml href=/feed>
            <main><link rel=alternate type=text/xml href=/body></main>"#,
        )
        .unwrap();
        assert_eq!(
            result,
            vec![(String::new(), "https://example.org/feed".into())]
        );
        assert!(matches!(
            feeds("text<link rel=alternate type=text/xml href=/feed>"),
            Err(PreviewFailure::Missing)
        ));
    }

    #[test]
    fn ignores_script_comments_templates_and_body() {
        let html = r#"<head><!-- <link rel=alternate type=text/xml href=/comment> -->
        <script>const html = '<link rel=alternate type=text/xml href=/script>'; </script>
        <style>body:after { content: '<link rel=alternate type=text/xml href=/style>'; }</style>
        <title>&lt;link rel=alternate type=text/xml href=/title&gt;</title>
        <template><template></head><link rel=alternate type=text/xml href=/nested></template>
        <script>'</template><link rel=alternate type=text/xml href=/fake>'</script></template>
        </head><body><link rel=alternate type=text/xml href=/body>"#;
        assert!(matches!(feeds(html), Err(PreviewFailure::Missing)));
        assert!(matches!(
            feeds("<template><plaintext></template><link rel=alternate type=text/xml href=/fake>"),
            Err(PreviewFailure::Missing)
        ));
    }

    #[test]
    fn removes_fragments_duplicates_and_self_references() {
        let result = feeds(
            r#"<link rel=alternate type=application/rss+xml href=/page#self>
            <link rel=alternate type=application/rss+xml href=/feed#one title=first>
            <link rel=alternate type=application/rss+xml href=/feed#two title=second>"#,
        )
        .unwrap();
        assert_eq!(
            result,
            vec![("first".into(), "https://example.org/feed".into())]
        );
    }

    #[test]
    fn rejects_credentials_unsafe_urls_and_unsafe_relative_base() {
        for href in [
            "https://user:pass@example.org/feed",
            "//user@example.org/feed",
            "javascript:alert(1)",
            "data:text/xml,feed",
            "/page#self",
            "",
        ] {
            let html = format!("<link rel=alternate type=text/xml href='{href}'>");
            assert!(matches!(feeds(&html), Err(PreviewFailure::Invalid)));
        }
        assert!(matches!(
            feeds(
                "<base href='javascript:bad'><base href='/safe/'><link rel=alternate type=text/xml href=feed>"
            ),
            Err(PreviewFailure::Invalid)
        ));
        assert!(feeds("<base href='javascript:bad'><link rel=alternate type=text/xml href=https://example.net/feed>").is_ok());
    }

    #[test]
    fn distinguishes_missing_from_invalid_declarations() {
        assert!(matches!(
            feeds("<link rel=alternate type=text/html href=/page>"),
            Err(PreviewFailure::Missing)
        ));
        assert!(matches!(
            feeds("<link rel=alternate type=application/rss+xml>"),
            Err(PreviewFailure::Invalid)
        ));
        assert!(matches!(
            feeds("<body><link rel=alternate type=application/rss+xml href=/feed>"),
            Err(PreviewFailure::Missing)
        ));
    }

    #[test]
    fn feeds_across_scalar_tag_entity_and_raw_text_boundaries() {
        for (before, after) in [
            ("<title>", "界</title>"),
            ("<script>'</scr", "ipture>';</script>"),
            ("<!-- ignored -", "->"),
            (
                "<template><link rel=alter",
                "nate type=text/xml href=/fake></template>",
            ),
        ] {
            let padding = " ".repeat(HTML_CHUNK_BYTES - before.len() - 1);
            let html =
                format!("{padding}{before}{after}<link rel=alternate type=text/xml href=/feed>");
            assert_eq!(
                feeds(&html).unwrap(),
                vec![(String::new(), "https://example.org/feed".into())]
            );
        }
        let prefix = "<link rel=alternate type=application/rss+xml title='A &am";
        let padding = " ".repeat(HTML_CHUNK_BYTES - prefix.len());
        let html =
            format!("{padding}{prefix}p; B' href=feed><base href=https://feeds.example.org/>");
        assert_eq!(
            feeds(&html).unwrap(),
            vec![("A & B".into(), "https://feeds.example.org/feed".into())]
        );
    }

    #[test]
    fn stops_at_head_end_even_when_the_body_spans_many_chunks() {
        let body = "x".repeat(HTML_CHUNK_BYTES * 4);
        for boundary in ["</head>", "<body>", "body text"] {
            let html = format!(
                "<link rel=alternate type=text/xml href=feed>{boundary}{body}\
                 <base href=https://other.example/><link rel=alternate type=text/xml href=/fake>"
            );
            assert_eq!(
                feeds(&html).unwrap(),
                vec![(String::new(), "https://example.org/feed".into())]
            );
        }
    }

    #[test]
    fn bounds_candidates_titles_and_urls() {
        let title = "界".repeat(MAX_TITLE_BYTES);
        let mut html =
            format!("<link rel=alternate type=application/feed+json href='/json' title='{title}'>");
        for index in 0..20 {
            html.push_str(&format!(
                "<link rel=alternate type=text/xml href='/feed/{index}'>"
            ));
        }
        let result = feeds(&html).unwrap();
        assert_eq!(result.len(), 16);
        assert_eq!(result.first().unwrap().0.len(), 510);
        assert!(
            result
                .iter()
                .all(|(title, _)| title.len() <= MAX_TITLE_BYTES)
        );
        let html = format!(
            "<link rel=alternate type=text/xml href='/{}'>",
            "x".repeat(4096)
        );
        assert!(matches!(feeds(&html), Err(PreviewFailure::Invalid)));
    }
}
