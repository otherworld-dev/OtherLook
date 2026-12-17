//! Guessing whether an address is a Microsoft 365 / Outlook.com or a Google mailbox, so the
//! account dialog can offer "Sign in with Microsoft" or "Sign in with Google": first from the
//! domain itself, then from its MX records (Exchange Online's `*.mail.protection.outlook.com`
//! or `*.mx.microsoft`, Google's `aspmx.l.google.com` family), then from an `autodiscover`
//! CNAME to `autodiscover.outlook.com` (organisations that put a mail filter in front of
//! Exchange Online, as many universities do, keep that one).

use std::time::Duration;

use hickory_resolver::proto::rr::RecordType;
use hickory_resolver::TokioResolver;

use crate::model::OAuthProvider;

/// Time allowed for the DNS lookups together.
const DNS_TIMEOUT: Duration = Duration::from_secs(5);

/// The provider of a well-known consumer domain.
pub fn by_domain(domain: &str) -> Option<OAuthProvider> {
    let d = normalise(domain);
    let first = d.split('.').next().unwrap_or("");
    if d.ends_with(".onmicrosoft.com") || d == "msn.com" || d == "passport.com" {
        return Some(OAuthProvider::Microsoft);
    }
    // outlook.com, hotmail.co.uk, live.fr, ... (two labels, or three with a country's "co").
    let labels = d.split('.').count();
    if matches!(first, "outlook" | "hotmail" | "live" | "windowslive") && (2..=3).contains(&labels) {
        return Some(OAuthProvider::Microsoft);
    }
    if d == "gmail.com" || d == "googlemail.com" {
        return Some(OAuthProvider::Google);
    }
    None
}

/// The provider behind an MX host name.
pub fn by_mx(host: &str) -> Option<OAuthProvider> {
    let h = normalise(host);
    if h.ends_with(".mail.protection.outlook.com") || h.ends_with(".mx.microsoft") || h.ends_with(".olc.protection.outlook.com") {
        return Some(OAuthProvider::Microsoft);
    }
    if h == "smtp.google.com"
        || h == "aspmx.l.google.com"
        || h.ends_with(".aspmx.l.google.com")
        || h.ends_with(".googlemail.com")
        || h == "googlemail.com"
    {
        return Some(OAuthProvider::Google);
    }
    None
}

/// Microsoft 365, if `autodiscover.<domain>` points at Exchange Online.
pub fn by_autodiscover(target: &str) -> Option<OAuthProvider> {
    let t = normalise(target);
    (t == "autodiscover.outlook.com" || t.ends_with(".autodiscover.outlook.com")).then_some(OAuthProvider::Microsoft)
}

fn normalise(name: &str) -> String {
    name.trim().trim_end_matches('.').to_ascii_lowercase()
}

/// The last word of a record's text: the host of an MX ("10 host."), the target of a CNAME.
fn host_of(rdata: &str) -> String {
    normalise(rdata.split_whitespace().last().unwrap_or(""))
}

/// The provider an email address most likely belongs to, or `None`. Looks the domain up in
/// DNS when it isn't a well-known one; a DNS failure just means `None`.
pub async fn detect(email: &str) -> Option<OAuthProvider> {
    let domain = normalise(email.rsplit_once('@').map(|(_, d)| d)?);
    if domain.is_empty() || !domain.contains('.') {
        return None;
    }
    if let Some(p) = by_domain(&domain) {
        return Some(p);
    }
    match tokio::time::timeout(DNS_TIMEOUT, lookup(&domain)).await {
        Ok(found) => found,
        Err(_) => {
            log::info!("oauth: DNS lookups for {domain} timed out");
            None
        }
    }
}

async fn lookup(domain: &str) -> Option<OAuthProvider> {
    let resolver = match TokioResolver::builder_tokio() {
        Ok(b) => b.build().ok()?,
        Err(e) => {
            log::info!("oauth: no DNS resolver ({e})");
            return None;
        }
    };
    let fqdn = format!("{domain}.");
    let mx = resolver.lookup(fqdn.as_str(), RecordType::MX).await;
    match &mx {
        Ok(found) => log::info!("oauth: {} MX record(s) for {domain}", found.answers().len()),
        Err(e) => log::info!("oauth: no MX records for {domain} ({e})"),
    }
    if let Ok(mx) = mx {
        for r in mx.answers() {
            if r.record_type() == RecordType::MX {
                if let Some(p) = by_mx(&host_of(&r.data.to_string())) {
                    return Some(p);
                }
            }
        }
    }
    let autodiscover = format!("autodiscover.{domain}.");
    if let Ok(cname) = resolver.lookup(autodiscover.as_str(), RecordType::CNAME).await {
        for r in cname.answers() {
            if r.record_type() == RecordType::CNAME {
                if let Some(p) = by_autodiscover(&host_of(&r.data.to_string())) {
                    return Some(p);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oauth_detect_by_domain() {
        for d in ["outlook.com", "Hotmail.com", "hotmail.co.uk", "live.com", "live.fr", "msn.com", "school.onmicrosoft.com"] {
            assert_eq!(by_domain(d), Some(OAuthProvider::Microsoft), "{d}");
        }
        for d in ["gmail.com", "googlemail.com."] {
            assert_eq!(by_domain(d), Some(OAuthProvider::Google), "{d}");
        }
        for d in ["example.com", "outlook.example.com.au.test", "student.example.ac.uk", "livemail.example"] {
            assert_eq!(by_domain(d), None, "{d}");
        }
    }

    #[test]
    fn oauth_detect_by_mx_and_autodiscover() {
        assert_eq!(by_mx("example-ac-uk.mail.protection.outlook.com."), Some(OAuthProvider::Microsoft));
        assert_eq!(by_mx("example-org.a1b2c3.mx.microsoft"), Some(OAuthProvider::Microsoft));
        assert_eq!(by_mx("ASPMX.L.GOOGLE.COM."), Some(OAuthProvider::Google));
        assert_eq!(by_mx("alt1.aspmx.l.google.com"), Some(OAuthProvider::Google));
        assert_eq!(by_mx("smtp.google.com"), Some(OAuthProvider::Google));
        assert_eq!(by_mx("mx.example.net"), None);
        assert_eq!(by_mx("outlook.com.example.net"), None);
        assert_eq!(host_of("10 example-org.mail.protection.outlook.com."), "example-org.mail.protection.outlook.com");
        assert_eq!(by_autodiscover("autodiscover.outlook.com."), Some(OAuthProvider::Microsoft));
        assert_eq!(by_autodiscover("autodiscover.example.net"), None);
    }

    #[tokio::test]
    async fn oauth_detect_needs_a_domain() {
        assert_eq!(detect("no-at-sign").await, None);
        assert_eq!(detect("user@localhost").await, None);
        assert_eq!(detect("someone@Outlook.com").await, Some(OAuthProvider::Microsoft));
    }
}
