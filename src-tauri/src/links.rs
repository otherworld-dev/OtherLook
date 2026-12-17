//! Which URLs may be opened outside the app, and which the app's own webviews may load.

use tauri::Url;

/// Web and mail links only; never file:, javascript:, custom protocol handlers and so on.
pub fn is_external(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https" | "mailto")
}

/// Parses a link the user clicked and checks it's one we'll hand to the system.
pub fn parse_external(url: &str) -> Result<Url, String> {
    let parsed = Url::parse(url.trim()).map_err(|_| "That link isn't a valid web address.".to_string())?;
    if !is_external(&parsed) {
        return Err(format!("OtherLook only opens web and email links, not {}: links.", parsed.scheme()));
    }
    Ok(parsed)
}

/// True for the app's own pages: the bundled frontend (tauri://localhost on Linux/macOS,
/// http(s)://tauri.localhost on Windows) or, in development, the dev server.
pub fn is_app_url(url: &Url, dev_url: Option<&Url>) -> bool {
    if url.scheme() == "tauri" || url.scheme() == "about" {
        return true;
    }
    if matches!(url.scheme(), "http" | "https") && url.host_str() == Some("tauri.localhost") {
        return true;
    }
    match dev_url {
        Some(dev) => url.scheme() == dev.scheme() && url.host_str() == dev.host_str() && url.port_or_known_default() == dev.port_or_known_default(),
        None => false,
    }
}

/// Recipients of a mailto: link ("mailto:a@x.example,b@y.example?subject=..."), percent-decoded.
pub fn mailto_recipients(url: &Url) -> Vec<String> {
    if url.scheme() != "mailto" {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    let mut add = |s: &str| {
        for part in percent_decode(s).split([',', ';']) {
            let e = part.trim();
            if e.contains('@') && !out.iter().any(|x| x.eq_ignore_ascii_case(e)) {
                out.push(e.to_string());
            }
        }
    };
    add(url.path());
    for (k, v) in url.query_pairs() {
        if k.eq_ignore_ascii_case("to") {
            add(&v);
        }
    }
    out
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Some(b) = std::str::from_utf8(&bytes[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn links_only_web_and_mail_are_external() {
        assert!(parse_external("https://example.com/x?y=1").is_ok());
        assert!(parse_external("http://example.com").is_ok());
        assert!(parse_external("mailto:a@b.example").is_ok());
        assert!(parse_external("file:///C:/Windows/system32/calc.exe").is_err());
        assert!(parse_external("javascript:alert(1)").is_err());
        assert!(parse_external("ms-settings:privacy").is_err());
        assert!(parse_external("not a url").is_err());
    }

    #[test]
    fn links_app_urls() {
        let dev = u("http://localhost:1420");
        assert!(is_app_url(&u("http://tauri.localhost/index.html#compose=1"), None));
        assert!(is_app_url(&u("tauri://localhost/"), None));
        assert!(is_app_url(&u("about:blank"), None));
        assert!(is_app_url(&u("http://localhost:1420/"), Some(&dev)));
        assert!(!is_app_url(&u("http://localhost:1420/"), None));
        assert!(!is_app_url(&u("http://localhost:8080/"), Some(&dev)));
        assert!(!is_app_url(&u("https://evil.example/"), Some(&dev)));
        assert!(!is_app_url(&u("http://tauri.localhost.evil.example/"), None));
    }

    #[test]
    fn links_mailto_recipients() {
        assert_eq!(mailto_recipients(&u("mailto:a@b.example")), vec!["a@b.example"]);
        assert_eq!(
            mailto_recipients(&u("mailto:a@b.example,%20c@d.example?subject=Hi&to=e@f.example")),
            vec!["a@b.example", "c@d.example", "e@f.example"]
        );
        assert_eq!(mailto_recipients(&u("mailto:?subject=x")), Vec::<String>::new());
        assert!(mailto_recipients(&u("https://x.example")).is_empty());
    }
}
