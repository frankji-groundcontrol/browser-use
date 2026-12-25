//! The one-line reason a URL is refused, worded for the model. The rules themselves are `UrlPolicy`'s.

use bu_actor::{has_inner_star, BrowserUrlPolicy};

/// `None` when the policy lets the browser open `url`.
pub(crate) fn blocked(policy: &BrowserUrlPolicy, url: &str) -> Option<String> {
    if policy.is_unrestricted() {
        return None;
    }
    // Chrome opens file://any-host/path from the local disk, whatever host is allowed.
    let file = url.trim_start().to_ascii_lowercase().starts_with("file:");
    // "" is a tab before its first navigation commits.
    let blank = url.is_empty() || url.starts_with("about:blank#");
    if blank || (!file && policy.is_url_allowed(url)) {
        return None;
    }
    let host = reqwest::Url::parse(url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned));
    let Some(host) = host.filter(|_| !file) else {
        let shown: String = url.chars().take(100).collect();
        return Some(format!(
            "blocked: {shown:?} is a file: URL or has no host, and the browser is limited to {}",
            scope(policy)
        ));
    };
    let by_address = BrowserUrlPolicy {
        block_ip_addresses: policy.block_ip_addresses,
        ..Default::default()
    };
    Some(if !by_address.is_url_allowed(url) {
        format!("blocked: {host} is an IP address (block_ip_addresses=True)")
    } else if !policy.allowed_domains.is_empty() {
        format!(
            "blocked: {host} is not in allowed_domains ({})",
            listed(&policy.allowed_domains)
        )
    } else {
        format!(
            "blocked: {host} is in prohibited_domains ({})",
            listed(&policy.prohibited_domains)
        )
    })
}

fn scope(policy: &BrowserUrlPolicy) -> String {
    if !policy.allowed_domains.is_empty() {
        format!("allowed_domains ({})", listed(&policy.allowed_domains))
    } else if !policy.prohibited_domains.is_empty() {
        format!(
            "sites outside prohibited_domains ({})",
            listed(&policy.prohibited_domains)
        )
    } else {
        "hosts that are not IP addresses".to_owned()
    }
}

/// To add to what the policy blocks where the browser is somebody else's.
pub const ONLY_IN_OUR_TABS: &str =
    ", but only in tabs you open (new_tab): in a tab the user opened, \
    a link or redirect can still lead there, and the tab stays on that page";

/// [`listed`] for a model that is told the rules and nothing else about them.
pub fn explained(patterns: &[String]) -> String {
    let mut text = listed(patterns);
    if patterns.iter().any(|pattern| has_inner_star(pattern)) {
        text.push_str(" (a * inside a host stays within one part between dots)");
    }
    text
}

/// At most ten patterns: a list can hold thousands.
fn listed(patterns: &[String]) -> String {
    let shown = patterns[..patterns.len().min(10)].join(", ");
    match patterns.len() {
        0..=10 => shown,
        count => format!("{shown}, ... ({count} patterns)"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_names_the_host_and_the_rule() {
        let allow = BrowserUrlPolicy {
            allowed_domains: vec!["example.com".into()],
            ..Default::default()
        };
        assert_eq!(blocked(&allow, "https://example.com/a"), None);
        assert_eq!(blocked(&allow, "about:blank"), None);
        assert_eq!(blocked(&allow, ""), None);
        assert_eq!(
            blocked(&allow, "https://blocked.example.org/").unwrap(),
            "blocked: blocked.example.org is not in allowed_domains (example.com)"
        );
        assert_eq!(
            blocked(&allow, "file:///etc/passwd").unwrap(),
            "blocked: \"file:///etc/passwd\" is a file: URL or has no host, and the browser is limited to allowed_domains (example.com)"
        );
        assert!(blocked(&allow, "file://example.com/etc/passwd").is_some());
        let deny = BrowserUrlPolicy {
            prohibited_domains: (0..12).map(|n| format!("site{n}.com")).collect(),
            block_ip_addresses: true,
            ..Default::default()
        };
        let reason = blocked(&deny, "http://site3.com/").unwrap();
        assert!(reason.starts_with("blocked: site3.com is in prohibited_domains (site0.com, "));
        assert!(
            reason.ends_with("site9.com, ... (12 patterns))"),
            "{reason}"
        );
        assert_eq!(
            blocked(&deny, "http://127.0.0.1/").unwrap(),
            "blocked: 127.0.0.1 is an IP address (block_ip_addresses=True)"
        );
        assert_eq!(blocked(&BrowserUrlPolicy::default(), "file:///x"), None);
    }
}
