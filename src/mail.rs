//! Turning an email into what the learner looks at ("features"): sender address and
//! domain, List-Id, subject words and the first part of the plain text.

use mail_parser::MessageParser;
use std::collections::HashMap;

pub const BODY_CHARS: usize = 3000;
pub const AI_SNIPPET_CHARS: usize = 1500;

const SENDER_WEIGHT: f64 = 3.0;
const SUBJECT_WEIGHT: f64 = 2.0;
const BODY_WEIGHT: f64 = 1.0;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ParsedMail {
    /// Exactly as in the header, e.g. "<abc@example.com>".
    pub message_id: Option<String>,
    pub from_addr: String,
    pub from_name: String,
    pub subject: String,
    pub list_id: Option<String>,
    /// Plain text (HTML stripped), at most BODY_CHARS characters.
    pub body: String,
}

impl ParsedMail {
    pub fn sender_domain(&self) -> String {
        domain_of(&self.from_addr)
    }

    pub fn snippet(&self) -> String {
        self.body.chars().take(AI_SNIPPET_CHARS).collect()
    }
}

pub type Features = HashMap<String, f64>;

/// Parse the header block plus the first part of the body (as fetched with BODY.PEEK).
pub fn parse(header: &[u8], text: &[u8]) -> ParsedMail {
    let mut raw = Vec::with_capacity(header.len() + text.len() + 2);
    raw.extend_from_slice(header);
    if !header.ends_with(b"\r\n\r\n") && !header.ends_with(b"\n\n") {
        raw.extend_from_slice(b"\r\n");
    }
    raw.extend_from_slice(text);

    let mut out = ParsedMail {
        message_id: raw_header(header, "Message-ID").filter(|v| !v.is_empty()),
        list_id: raw_header(header, "List-Id").map(|v| clean_list_id(&v)),
        ..Default::default()
    };
    match MessageParser::default().parse(&raw) {
        Some(msg) => {
            if let Some(addr) = msg.from().and_then(|a| a.first()) {
                out.from_addr = addr.address().unwrap_or_default().trim().to_lowercase();
                out.from_name = addr.name().unwrap_or_default().trim().to_string();
            }
            out.subject = msg.subject().unwrap_or_default().trim().to_string();
            let body = match msg.body_text(0) {
                Some(t) if !looks_like_html(&t) => t.to_string(),
                Some(t) => html_to_text(&t),
                None => msg
                    .body_html(0)
                    .map(|h| html_to_text(&h))
                    .unwrap_or_default(),
            };
            out.body = squash_space(&body).chars().take(BODY_CHARS).collect();
        }
        None => {
            out.body = squash_space(&html_to_text(&String::from_utf8_lossy(text)))
                .chars()
                .take(BODY_CHARS)
                .collect();
        }
    }
    out
}

/// Read one header's raw value (unfolded). Used for Message-ID so we can search for the
/// exact same text later.
pub fn raw_header(header: &[u8], name: &str) -> Option<String> {
    let text = String::from_utf8_lossy(header);
    let mut value: Option<String> = None;
    for line in text.split('\n') {
        let line = line.trim_end_matches('\r');
        if let Some(v) = value.as_mut() {
            if line.starts_with(' ') || line.starts_with('\t') {
                if !v.is_empty() {
                    v.push(' ');
                }
                v.push_str(line.trim());
                continue;
            }
            break;
        }
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case(name)
        {
            value = Some(v.trim().to_string());
        }
    }
    value
}

fn clean_list_id(v: &str) -> String {
    match (v.rfind('<'), v.rfind('>')) {
        (Some(a), Some(b)) if b > a => v[a + 1..b].trim().to_lowercase(),
        _ => v.trim().to_lowercase(),
    }
}

pub fn domain_of(addr: &str) -> String {
    addr.rsplit_once('@')
        .map(|(_, d)| d.trim().to_lowercase())
        .unwrap_or_default()
}

fn looks_like_html(s: &str) -> bool {
    let head: String = s.chars().take(2000).collect::<String>().to_lowercase();
    head.contains("<html")
        || head.contains("<div")
        || head.contains("<table")
        || head.contains("<p>")
}

fn squash_space(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Very small HTML-to-text: drop script/style blocks and tags, decode common entities.
pub fn html_to_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len() / 2);
    // ASCII-only lower-casing keeps byte offsets identical to `html`.
    let lower = html.to_ascii_lowercase();
    let mut i = 0;
    let bytes = html.as_bytes();
    while i < bytes.len() {
        if bytes[i] == b'<' {
            // Skip whole <script>...</script> and <style>...</style> blocks.
            let mut skipped = false;
            for tag in ["script", "style", "head"] {
                if lower[i..].starts_with(&format!("<{tag}")) {
                    let close = format!("</{tag}");
                    if let Some(end) = lower[i..].find(&close) {
                        let after = i + end;
                        i = lower[after..]
                            .find('>')
                            .map(|p| after + p + 1)
                            .unwrap_or(bytes.len());
                        skipped = true;
                        break;
                    }
                }
            }
            if skipped {
                out.push(' ');
                continue;
            }
            match html[i..].find('>') {
                Some(p) => {
                    i += p + 1;
                    out.push(' ');
                }
                None => break,
            }
        } else {
            let next = html[i..].find('<').map(|p| i + p).unwrap_or(bytes.len());
            out.push_str(&html[i..next]);
            i = next;
        }
    }
    decode_entities(&out)
}

fn decode_entities(s: &str) -> String {
    s.replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&zwnj;", "")
        .replace("&#8203;", "")
}

/// Lower-case words; numbers become "#num"; drop tokens shorter than 2 or longer than
/// 30 characters.
pub fn tokenize(s: &str) -> Vec<String> {
    s.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| {
            if w.chars().all(|c| c.is_ascii_digit()) {
                "#num".to_string()
            } else {
                w.to_string()
            }
        })
        .filter(|w| {
            let n = w.chars().count();
            (2..=30).contains(&n)
        })
        .collect()
}

pub fn features(m: &ParsedMail) -> Features {
    let mut f = Features::new();
    let mut add = |tok: String, w: f64| *f.entry(tok).or_insert(0.0) += w;
    if !m.from_addr.is_empty() {
        add(format!("from:{}", m.from_addr), SENDER_WEIGHT);
        let d = m.sender_domain();
        if !d.is_empty() {
            add(format!("dom:{d}"), SENDER_WEIGHT);
        }
    }
    if let Some(l) = &m.list_id {
        add(format!("list:{l}"), SENDER_WEIGHT);
    }
    for t in tokenize(&m.subject) {
        add(t, SUBJECT_WEIGHT);
    }
    for t in tokenize(&m.body) {
        add(t, BODY_WEIGHT);
    }
    f
}

#[cfg(test)]
mod tests {
    use super::*;

    const HDR: &str = "From: \"Shop Co\" <Orders@Shop.Example>\r\n\
To: me@proton.me\r\n\
Subject: Your receipt #12345\r\n\
Message-ID:\r\n <abc.123@shop.example>\r\n\
List-Id: Shop news <news.shop.example>\r\n\
Content-Type: text/plain; charset=utf-8\r\n\r\n";

    #[test]
    fn parses_headers_and_body() {
        let m = parse(HDR.as_bytes(), b"Thanks for your order of 2 items.\r\n");
        assert_eq!(m.message_id.as_deref(), Some("<abc.123@shop.example>"));
        assert_eq!(m.from_addr, "orders@shop.example");
        assert_eq!(m.from_name, "Shop Co");
        assert_eq!(m.sender_domain(), "shop.example");
        assert_eq!(m.subject, "Your receipt #12345");
        assert_eq!(m.list_id.as_deref(), Some("news.shop.example"));
        assert!(m.body.starts_with("Thanks for your order"));
    }

    #[test]
    fn encoded_subject_and_html_body() {
        let hdr = "From: a@b.example\r\nSubject: =?UTF-8?B?Q2Fmw6kgbWVudQ==?=\r\n\
Content-Type: text/html; charset=utf-8\r\n\r\n";
        let body = "<html><head><style>p{color:red}</style></head><body><p>Hello &amp; welcome</p>\
<script>evil()</script></body></html>";
        let m = parse(hdr.as_bytes(), body.as_bytes());
        assert_eq!(m.subject, "Caf\u{e9} menu");
        assert_eq!(m.body, "Hello & welcome");
        assert!(m.message_id.is_none());
    }

    #[test]
    fn tokenizer_rules() {
        assert_eq!(
            tokenize("Your ORDER #12345 is a go-go! x"),
            vec!["your", "order", "#num", "is", "go", "go"]
        );
        let long = "a".repeat(31);
        assert!(tokenize(&long).is_empty());
        assert_eq!(
            tokenize("caf\u{e9} na\u{ef}ve"),
            vec!["caf\u{e9}", "na\u{ef}ve"]
        );
    }

    #[test]
    fn feature_weights() {
        let m = parse(HDR.as_bytes(), b"receipt");
        let f = features(&m);
        assert_eq!(f["from:orders@shop.example"], 3.0);
        assert_eq!(f["dom:shop.example"], 3.0);
        assert_eq!(f["list:news.shop.example"], 3.0);
        // "receipt" is in the subject (x2) and the body (x1).
        assert_eq!(f["receipt"], 3.0);
    }

    #[test]
    fn body_is_capped() {
        let m = parse(b"From: a@b.c\r\n\r\n", "word ".repeat(2000).as_bytes());
        assert!(m.body.chars().count() <= BODY_CHARS);
        assert_eq!(m.snippet().chars().count(), AI_SNIPPET_CHARS);
    }

    #[test]
    fn raw_header_is_case_insensitive_and_unfolds() {
        let h = b"message-id: <x@y>\r\nX-Long: a\r\n\tb\r\n";
        assert_eq!(raw_header(h, "Message-ID").as_deref(), Some("<x@y>"));
        assert_eq!(raw_header(h, "x-long").as_deref(), Some("a b"));
        assert!(raw_header(h, "Subject").is_none());
    }
}
