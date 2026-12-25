//! Where the browser may navigate. Follows upstream's `DomainRules`
//! (`browser_use/domains.py`).
//!
//! | pattern | matches |
//! |---|---|
//! | `example.com` | that host and `www.` (one-dot names only), http and https, any port; as a prohibited domain also every subdomain |
//! | `*.example.com` | `example.com` and every subdomain, http and https |
//! | `localhost:3000` | that host on that port |
//! | `https://example.com` | that scheme and host on the default port (prohibited: every port) |
//! | `https://example.com/docs`, `example.com/docs` | that path and what is below it; prohibited: every path and query that starts with it, so `/docs-old` and `/docs?x` too |
//! | `http*://*.example.com/*`, `http://localhost:*` | globs on scheme, host, port and path |
//! | `app*.example.com` | a `*` inside a host stays within one label: `app1.example.com`, not `app1.eu.example.com`. Only `*` alone and `*.example.com` span several; with a scheme the latter leaves out `example.com` itself |

use std::net::IpAddr;

use url::{Host, Position, Url};

/// Domain/IP access policy applied to every navigation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UrlPolicy {
    /// Disable all navigation security checks when explicitly requested.
    pub disable_security: bool,
    /// Allowlist patterns; empty means "no allow restriction".
    pub allowed_domains: Vec<String>,
    /// Denylist patterns; consulted only when `allowed_domains` is empty.
    pub prohibited_domains: Vec<String>,
    /// Reject navigations to bare IP literals (SSRF hardening).
    pub block_ip_addresses: bool,
}

impl UrlPolicy {
    /// Loads a base policy from the environment:
    /// `BROWSER_USE_ALLOWED_DOMAINS` / `BROWSER_USE_PROHIBITED_DOMAINS`
    /// (comma-separated) and `BROWSER_USE_BLOCK_IP_ADDRESSES` (truthy).
    pub fn from_env() -> Self {
        Self {
            disable_security: truthy_env("BROWSER_USE_DISABLE_SECURITY"),
            allowed_domains: csv_env("BROWSER_USE_ALLOWED_DOMAINS"),
            prohibited_domains: csv_env("BROWSER_USE_PROHIBITED_DOMAINS"),
            block_ip_addresses: truthy_env("BROWSER_USE_BLOCK_IP_ADDRESSES"),
        }
    }

    /// True when the policy imposes no restriction at all (fast path).
    pub fn is_unrestricted(&self) -> bool {
        self.disable_security
            || (self.allowed_domains.is_empty()
                && self.prohibited_domains.is_empty()
                && !self.block_ip_addresses)
    }

    /// Whether the browser may open `url`.
    pub fn is_url_allowed(&self, url: &str) -> bool {
        self.blocked(url).is_none()
    }

    /// Why the browser may not open `url`, in one line; `None` when it may.
    pub fn blocked(&self, url: &str) -> Option<String> {
        if self.is_unrestricted() || is_always_allowed(url) {
            return None;
        }
        // Reads a URL as Chrome does: controls stripped, `\` as `/`, `..` resolved.
        let parsed = Url::parse(url)
            .ok()
            .filter(|parsed| parsed.scheme() != "file");
        let host = parsed
            .as_ref()
            .and_then(Url::host_str)
            .map(canonical_host)
            .filter(|host| !host.is_empty());
        // Chrome opens file://<any host>/path from the local disk.
        let (Some(parsed), Some(host)) = (parsed, host) else {
            return Some(format!(
                "blocked: {:?} is a file: URL or has no host, and the browser is limited to {}",
                url.chars().take(100).collect::<String>(),
                self.scope()
            ));
        };

        if self.block_ip_addresses && host.parse::<IpAddr>().is_ok() {
            return Some(format!(
                "blocked: {host} is an IP address (block_ip_addresses=True)"
            ));
        }
        let matches = |patterns: &[String], prohibited| {
            patterns
                .iter()
                .any(|pattern| pattern_matches(pattern, &parsed, &host, prohibited))
        };
        if !self.allowed_domains.is_empty() {
            return (!matches(&self.allowed_domains, false)).then(|| {
                format!(
                    "blocked: {host} is not in allowed_domains ({})",
                    list(&self.allowed_domains)
                )
            });
        }
        matches(&self.prohibited_domains, true).then(|| {
            format!(
                "blocked: {host} is in prohibited_domains ({})",
                list(&self.prohibited_domains)
            )
        })
    }

    /// What to tell the user who wrote the prohibited patterns that block less than they seem to.
    pub fn warnings(&self) -> Vec<String> {
        if self.disable_security || !self.allowed_domains.is_empty() {
            return Vec::new();
        }
        let narrow = |pattern: &&String| has_inner_star(pattern);
        let patterns = self.prohibited_domains.iter().filter(narrow);
        patterns
            .map(|pattern| {
                let parts = host_of(pattern).split('.').count();
                format!(
                    "BROWSER_USE_PROHIBITED_DOMAINS: {pattern:?} blocks only hosts with as many \
                     dot-separated parts as it has ({parts}): a * inside a host stays within one part. \
                     Write *.example.com to block a domain with all its subdomains, or set \
                     BROWSER_USE_BLOCK_IP_ADDRESSES=true to block addresses"
                )
            })
            .collect()
    }

    fn scope(&self) -> String {
        if !self.allowed_domains.is_empty() {
            format!("allowed_domains ({})", list(&self.allowed_domains))
        } else if !self.prohibited_domains.is_empty() {
            format!(
                "sites outside prohibited_domains ({})",
                list(&self.prohibited_domains)
            )
        } else {
            "hosts that are not IP addresses".to_owned()
        }
    }
}

/// Blank and new-tab pages, and URLs that carry their own content.
fn is_always_allowed(url: &str) -> bool {
    let scheme = url.split(':').next().unwrap_or_default().trim();
    matches!(
        url,
        "about:blank" | "chrome://new-tab-page/" | "chrome://new-tab-page" | "chrome://newtab/"
    ) || url.starts_with("about:blank#")
        || scheme.eq_ignore_ascii_case("data")
        || scheme.eq_ignore_ascii_case("blob")
}

fn list(patterns: &[String]) -> String {
    let shown = patterns[..patterns.len().min(10)].join(", ");
    if patterns.len() > 10 {
        format!("{shown}, ... ({} patterns)", patterns.len())
    } else {
        shown
    }
}

/// A host as Chrome requests it: lowercase punycode, IPv4 in dotted decimal, no
/// IPv6 brackets, no trailing dot.
fn canonical_host(host: &str) -> String {
    let bare = host.trim().trim_start_matches('[').trim_end_matches(']');
    let parsed = if bare.contains(':') {
        Host::parse(&format!("[{bare}]"))
    } else {
        Host::parse(bare)
    };
    match parsed {
        Ok(Host::Ipv4(ip)) => ip.to_string(),
        Ok(Host::Ipv6(ip)) => ip.to_string(),
        Ok(Host::Domain(domain)) => domain.strip_suffix('.').unwrap_or(&domain).to_owned(),
        Err(_) => bare.to_ascii_lowercase(),
    }
}

/// Scheme, host with port, and what follows from the first `/` on.
fn split_pattern(pattern: &str) -> (Option<&str>, &str, &str) {
    let pattern = pattern.trim();
    // `://` can also stand in a path.
    let (scheme, rest) = match pattern.split_once("://") {
        Some((scheme, rest)) if !scheme.contains('/') => (Some(scheme), rest),
        _ => (None, pattern),
    };
    let (authority, tail) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    (scheme, authority, tail)
}

fn host_of(pattern: &str) -> &str {
    split_port(split_pattern(pattern).1).0
}

/// Whether the host of a pattern has a `*` that stays within one label: neither `*` alone nor the
/// one of `*.example.com`.
pub fn has_inner_star(pattern: &str) -> bool {
    let host = host_of(pattern);
    host != "*" && host.strip_prefix("*.").unwrap_or(host).contains('*')
}

/// `prohibited` widens a pattern so that a denylist does not fail open: a bare host
/// covers its subdomains, a scheme pattern without a port covers every port, and a path
/// covers everything that starts with it.
fn pattern_matches(pattern: &str, url: &Url, host: &str, prohibited: bool) -> bool {
    let (scheme, authority, tail) = split_pattern(pattern);
    if pattern.contains('\\') || authority.contains('@') {
        return false;
    }
    let (host_pattern, port) = split_port(authority);
    let port_matches = || {
        let shown = url.port_or_known_default();
        glob_match(
            port,
            &shown.map(|port| port.to_string()).unwrap_or_default(),
        )
    };
    let site_matches = if let Some(scheme) = scheme {
        glob_match(&scheme.to_ascii_lowercase(), url.scheme())
            && host_matches(host_pattern, host, false)
            && if port.is_empty() {
                prohibited || url.port().is_none()
            } else {
                port_matches()
            }
    } else {
        matches!(url.scheme(), "http" | "https")
            && (port.is_empty() || port_matches())
            && (host_matches(host_pattern, host, true) || {
                let domain = canonical_host(host_pattern);
                if prohibited {
                    is_or_is_under(host, &domain)
                } else {
                    // `www.` is implied for `a.b` only, not for `mail.a.b` or `a.co.uk`.
                    domain.matches('.').count() == 1
                        && host.strip_prefix("www.") == Some(domain.as_str())
                }
            })
    };
    site_matches && tail_matches(tail, url, prohibited)
}

fn is_or_is_under(host: &str, domain: &str) -> bool {
    host.strip_suffix(domain)
        .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
}

/// Splits `localhost:8080`. A bare IPv6 address (`::1`) has no port.
fn split_port(authority: &str) -> (&str, &str) {
    let bare_ipv6 = !authority.starts_with('[') && authority.matches(':').count() > 1;
    if bare_ipv6 || authority.ends_with(']') {
        return (authority, "");
    }
    authority.rsplit_once(':').unwrap_or((authority, ""))
}

/// `apex`: `*.example.com` covers `example.com` too.
fn host_matches(pattern: &str, host: &str, apex: bool) -> bool {
    if pattern == "*" {
        return true;
    }
    if !pattern.contains('*') {
        return canonical_host(pattern) == host;
    }
    if let Some(domain) = pattern
        .strip_prefix("*.")
        .filter(|domain| !domain.contains('*'))
    {
        let domain = canonical_host(domain);
        return is_or_is_under(host, &domain) && (apex || host != domain);
    }
    let labels = host.split('.');
    let parts = pattern.split('.');
    labels.clone().count() == parts.clone().count()
        && labels.zip(parts).all(|(label, part)| {
            if part.is_ascii() || part.contains('*') {
                glob_match(&part.to_ascii_lowercase(), label)
            } else {
                canonical_host(part) == label
            }
        })
}

/// Path, query and fragment of a pattern.
fn tail_matches(tail: &str, url: &Url, prohibited: bool) -> bool {
    let Ok(expected) = Url::parse(&format!("http://pattern{tail}")) else {
        return false;
    };
    // `chrome://version` has none.
    let path = match url.path() {
        "" => "/",
        path => path,
    };
    if prohibited {
        // Upstream's rule for both lists. A fragment never reaches the server.
        let expected = &expected[Position::BeforePath..Position::AfterQuery];
        let shown = format!("{path}{}", &url[Position::AfterPath..Position::AfterQuery]);
        return if expected.contains('*') {
            glob_match(expected, &shown)
        } else {
            shown.starts_with(expected)
        };
    }
    if expected.query().is_some_and(|q| Some(q) != url.query())
        || expected
            .fragment()
            .is_some_and(|f| Some(f) != url.fragment())
    {
        return false;
    }
    if expected.path().contains('*') {
        return glob_match(expected.path(), path);
    }
    let expected = expected.path().trim_end_matches('/');
    path == expected || path.starts_with(&format!("{expected}/"))
}

/// fnmatch-style glob supporting `*` (any run, including `/`) and `?` (one char).
fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut star_ti = 0usize;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn csv_env(key: &str) -> Vec<String> {
    std::env::var(key)
        .ok()
        .map(|value| {
            value
                .split(',')
                .map(|item| item.trim().to_owned())
                .filter(|item| !item.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn truthy_env(key: &str) -> bool {
    std::env::var(key)
        .map(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes"
            )
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod domain_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(allowed: &[&str]) -> UrlPolicy {
        UrlPolicy {
            allowed_domains: allowed.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn internal_targets_and_data_urls_always_allowed() {
        let p = policy(&["example.com"]);
        assert!(p.is_url_allowed("about:blank"));
        assert!(p.is_url_allowed("chrome://new-tab-page/"));
        assert!(p.is_url_allowed("data:text/html,<h1>x</h1>"));
    }

    #[test]
    fn empty_policy_allows_everything() {
        assert!(UrlPolicy::default().is_url_allowed("https://anything.example/"));
    }

    #[test]
    fn allowlist_blocks_off_domain_and_allows_www_variant() {
        let p = policy(&["example.com"]);
        assert!(p.is_url_allowed("https://example.com/path"));
        assert!(p.is_url_allowed("https://www.example.com/path"));
        assert!(!p.is_url_allowed("https://evil.com/"));
    }

    #[test]
    fn wildcard_subdomain_matches_sub_and_apex_http_only() {
        let p = policy(&["*.example.com"]);
        assert!(p.is_url_allowed("https://app.example.com/"));
        assert!(p.is_url_allowed("https://example.com/"));
        assert!(!p.is_url_allowed("https://example.com.evil.com/"));
    }

    #[test]
    fn full_url_prefix_pattern() {
        let p = policy(&["https://example.com/safe"]);
        assert!(p.is_url_allowed("https://example.com/safe/page"));
        assert!(!p.is_url_allowed("https://example.com/other"));
        assert!(!p.is_url_allowed("https://example.com.evil/safe"));
        assert!(!p.is_url_allowed("https://example.com@evil/safe"));
    }

    #[test]
    fn full_url_components_cannot_be_omitted_or_reinterpreted() {
        let scoped = policy(&["https://example.com/safe?scope=a#part"]);
        assert!(scoped.is_url_allowed("https://user:secret@example.com/safe?scope=a#part"));
        assert!(scoped.is_url_allowed("https://example.com/safe?scope=a#part"));
        for url in [
            "https://example.com/safe",
            "https://example.com/safe?scope=b#part",
            "https://example.com/safe?scope=a#other",
            "https://example.com/safe/%2e%2e/private?scope=a#part",
        ] {
            assert!(!scoped.is_url_allowed(url), "accepted {url}");
        }
        assert!(
            !policy(&["https://user@example.com/safe"]).is_url_allowed("https://example.com/safe")
        );
    }

    #[test]
    fn prohibited_list_blocks_only_matches() {
        let p = UrlPolicy {
            prohibited_domains: vec!["evil.com".into()],
            ..Default::default()
        };
        assert!(!p.is_url_allowed("https://evil.com/"));
        assert!(p.is_url_allowed("https://good.com/"));
    }

    #[test]
    fn block_ip_addresses_rejects_literals_and_ssrf() {
        let p = UrlPolicy {
            block_ip_addresses: true,
            ..Default::default()
        };
        assert!(!p.is_url_allowed("http://169.254.169.254/latest/meta-data/"));
        assert!(!p.is_url_allowed("http://127.0.0.1/"));
        assert!(!p.is_url_allowed("http://[::1]/"));
        // decimal-packed form of 127.0.0.1
        assert!(!p.is_url_allowed("http://2130706433/"));
        // hostnames are not IPs
        assert!(p.is_url_allowed("https://example.com/"));
    }

    #[test]
    fn invalid_url_is_rejected_under_a_policy() {
        let p = policy(&["example.com"]);
        assert!(!p.is_url_allowed("not a url"));
    }

    #[test]
    fn full_url_globs_cannot_cross_authority() {
        let policy = UrlPolicy {
            allowed_domains: vec!["http*://*.example.com/safe/*".into()],
            ..Default::default()
        };
        assert!(policy.is_url_allowed("https://sub.example.com/safe/page"));
        for url in [
            "https://evil.test/?next=.example.com/safe/page",
            "https://sub.example.com:8443/safe/page",
            "https://sub.example.com/safe/../private",
        ] {
            assert!(!policy.is_url_allowed(url), "{url}");
        }
    }

    #[test]
    fn glob_matcher_basics() {
        assert!(glob_match("brave://*", "brave://settings"));
        assert!(glob_match(
            "http*://example.com/*",
            "https://example.com/a/b"
        ));
        assert!(!glob_match("http://example.com/*", "https://example.com/a"));
    }

    #[test]
    fn ip_detection_handles_exotic_unicode_forms() {
        let p = UrlPolicy {
            block_ip_addresses: true,
            ..Default::default()
        };
        // Fullwidth digits (１２７) + ideographic full stops (。) for 127.0.0.1 —
        // the url crate's IDNA/UTS46 host processing should canonicalize these to
        // ASCII before is_ip_address sees them, so the literal must be blocked.
        let exotic = "http://\u{FF11}\u{FF12}\u{FF17}\u{3002}0\u{3002}0\u{3002}1/";
        assert!(
            !p.is_url_allowed(exotic),
            "exotic-Unicode IP literal must be blocked"
        );
    }
}
