//! Web addresses for sending clip text elsewhere: a web search, a
//! translation, a QR code site or a new mail, as original Ditto does.

/// Original Ditto's default `WebSearchUrl`.
pub const DEFAULT_WEB_SEARCH_URL: &str = "https://www.google.com/search?q=%s";
/// Original Ditto's default `TranslateUrl`.
pub const DEFAULT_TRANSLATE_URL: &str = "https://translate.google.com/?text=%s";
/// Original Ditto's Gmail compose address.
pub const GMAIL_URL: &str = "https://mail.google.com/mail/u/0/?view=cm&body=%s";

/// Percent-encodes `text` as UTF-8, keeping only RFC 3986's unreserved
/// characters, so it can go anywhere in a query.
pub fn url_encode(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// Puts the encoded `text` where `template` has `%s`, or after it when it
/// has none (original Ditto's QR code address works that way). Returns
/// `None` unless the result is a web address, so a changed setting can't
/// make Ditto start a program.
pub fn fill_url(template: &str, text: &str) -> Option<String> {
    let template = template.trim();
    let encoded = url_encode(text);
    let url = match template.find("%s") {
        Some(at) => format!("{}{encoded}{}", &template[..at], &template[at + 2..]),
        None => format!("{template}{encoded}"),
    };
    is_web_url(&url).then_some(url)
}

/// A `mailto:` address that opens a new mail with `text` as its body.
pub fn mailto_body(text: &str) -> String {
    // Mail programs expect CRLF line breaks in a mailto body.
    let text = text.replace("\r\n", "\n").replace('\n', "\r\n");
    format!("mailto:?body={}", url_encode(&text))
}

fn is_web_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    (lower.starts_with("https://") || lower.starts_with("http://"))
        && url.len() > "https://".len()
        && !url.chars().any(char::is_whitespace)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_everything_but_unreserved_characters() {
        assert_eq!(url_encode("a b&c=d/é~"), "a%20b%26c%3Dd%2F%C3%A9~");
        assert_eq!(url_encode("line\r\nnext"), "line%0D%0Anext");
    }

    #[test]
    fn fills_the_placeholder_or_appends() {
        assert_eq!(
            fill_url(DEFAULT_WEB_SEARCH_URL, "rust gpui").as_deref(),
            Some("https://www.google.com/search?q=rust%20gpui")
        );
        assert_eq!(
            fill_url(DEFAULT_TRANSLATE_URL, "안녕").as_deref(),
            Some("https://translate.google.com/?text=%EC%95%88%EB%85%95")
        );
        assert_eq!(
            fill_url("https://qr.example/?data=", "hi").as_deref(),
            Some("https://qr.example/?data=hi")
        );
        assert_eq!(
            fill_url(GMAIL_URL, "a\nb").as_deref(),
            Some("https://mail.google.com/mail/u/0/?view=cm&body=a%0Ab")
        );
    }

    #[test]
    fn opens_only_web_addresses() {
        assert_eq!(fill_url("", "text"), None);
        assert_eq!(fill_url("C:\\Windows\\notepad.exe %s", "x"), None);
        assert_eq!(fill_url("file:///C:/%s", "x"), None);
        assert_eq!(fill_url("https:// bad/%s", "x"), None);
    }

    #[test]
    fn mail_bodies_use_crlf() {
        assert_eq!(mailto_body("a\nb"), "mailto:?body=a%0D%0Ab");
        assert_eq!(mailto_body("a\r\nb"), "mailto:?body=a%0D%0Ab");
    }
}
