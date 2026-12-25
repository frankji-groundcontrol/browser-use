//! The matcher tables of upstream's `tests/ci/test_domains.py`.

use super::UrlPolicy;

fn owned(patterns: &[&str]) -> Vec<String> {
    patterns.iter().map(|pattern| pattern.to_string()).collect()
}

fn allow(patterns: &[&str]) -> UrlPolicy {
    UrlPolicy {
        allowed_domains: owned(patterns),
        ..Default::default()
    }
}

fn prohibit(patterns: &[&str]) -> UrlPolicy {
    UrlPolicy {
        prohibited_domains: owned(patterns),
        ..Default::default()
    }
}

fn block_ips() -> UrlPolicy {
    UrlPolicy {
        block_ip_addresses: true,
        ..Default::default()
    }
}

#[track_caller]
fn check(policy: &UrlPolicy, open: &[&str], closed: &[&str]) {
    for url in open {
        assert_eq!(policy.blocked(url), None, "{url} under {policy:?}");
    }
    for url in closed {
        assert!(policy.blocked(url).is_some(), "{url} under {policy:?}");
    }
}

#[test]
fn no_rules_restrict_nothing() {
    check(
        &UrlPolicy::default(),
        &[
            "file:///tmp/a.html",
            "file://localhost/etc/hosts",
            "data:text/html,<script>'\\n'</script>",
            "https://x.test/?q=a\\b",
            "not a url",
        ],
        &[],
    );
}

#[test]
fn a_backslash_is_a_slash_as_in_chrome() {
    check(
        &allow(&["example.com"]),
        &[
            "data:text/html,<script>'\\n'</script>",
            "https://example.com/?q=a\\b",
            "https://example.com\\path",
        ],
        &[
            "https://evil.com\\@example.com/",
            "https://evil.com\\.example.com/",
            "\u{1}https://evil.com\\@example.com/",
        ],
    );
}

#[test]
fn userinfo_cannot_bypass_the_allowlist() {
    check(
        &allow(&["example.com"]),
        &["https://user:password@example.com"],
        &[
            "https://example.com:password@malicious.com",
            "https://example.com@malicious.com",
            "https://example.com%20@malicious.com",
            "https://example.com%3A@malicious.com",
        ],
    );
}

#[test]
fn glob_patterns() {
    check(
        &allow(&[
            "*.google.com",
            "https://wiki.org",
            "https://good.com",
            "https://*.test.com",
            "chrome://version",
            "brave://*",
        ]),
        &[
            "https://google.com",
            "https://www.google.com",
            "https://wiki.org",
            "chrome://version",
            "brave://anything/",
            "about:blank",
            "chrome://new-tab-page",
            "https://www.test.com",
        ],
        &[
            "https://evilgood.com",
            "http://wiki.org",
            "https://www.google.evil.com",
            "https://mygoogle.company.com",
            // No scheme in a pattern means http and https.
            "chrome://google.com",
            "chrome://abc.google.com",
            "chrome://settings",
            "chrome-extension://version/",
            "https://anygoogle.com@evil.org",
            "https://www.testx.com",
        ],
    );
}

#[test]
fn a_star_inside_a_host_stays_within_one_label() {
    for (pattern, inside, outside) in [
        (
            "https://good.com*",
            "https://good.common/",
            "https://good.com.extra.test/",
        ),
        ("goo*.com", "https://good.com/", "https://good.extra.com/"),
        (
            "https://sub*.example.com",
            "https://sub1.example.com/",
            "https://sub1.extra.example.com/",
        ),
        ("*.goo*.com", "https://a.good.com/", "https://a.b.good.com/"),
        ("10.0.*.*", "http://10.0.0.7/", "http://10.0.0.evil.test/"),
        (
            "ex?mpl*.com",
            "https://example.com/",
            "https://a.example.com/",
        ),
        ("*", "https://a.b.example.com/", "chrome://settings"),
        (
            "https://*.example.com",
            "https://a.b.example.com/",
            "https://example.com/",
        ),
    ] {
        check(&allow(&[pattern]), &[inside], &[outside]);
        check(&prohibit(&[pattern]), &[outside], &[inside]);
    }
}

/// An upgrade narrowed these; what blocks less than it seems to has to be said.
#[test]
fn a_prohibited_star_that_blocks_little_is_told_to_the_user() {
    let whole = ["*", "*.example.com", "http*://*:80*/*", "example.com/*/x"];
    let inner = [
        "192.168.*",
        "*ads*",
        "https://*.goo*.com/*",
        "*example.com:80",
    ];
    assert_eq!(prohibit(&whole).warnings(), Vec::<String>::new());
    let warnings = prohibit(&inner).warnings();
    assert_eq!(warnings.len(), inner.len(), "{warnings:?}");
    assert_eq!(
        warnings[0],
        "BROWSER_USE_PROHIBITED_DOMAINS: \"192.168.*\" blocks only hosts with as many \
         dot-separated parts as it has (3): a * inside a host stays within one part. Write \
         *.example.com to block a domain with all its subdomains, or set \
         BROWSER_USE_BLOCK_IP_ADDRESSES=true to block addresses"
    );
    check(&prohibit(&["192.168.*"]), &["http://192.168.1.1/"], &[]);
    let ignored = UrlPolicy {
        prohibited_domains: owned(&inner),
        ..allow(&["example.com"])
    };
    assert_eq!(ignored.warnings(), Vec::<String>::new());
}

#[test]
fn a_path_works_without_a_scheme() {
    for (pattern, matching, other) in [
        (
            "example.test/",
            "https://example.test/any",
            "https://other.test/",
        ),
        (
            "example.test/docs",
            "http://www.example.test:8080/docs/1",
            "https://example.test/news",
        ),
        (
            "*.example.test/docs",
            "http://a.b.example.test/docs/1",
            "https://example.test/news",
        ),
        (
            "localhost:8080/*/edit",
            "http://localhost:8080/a/edit",
            "http://localhost:8081/a/edit",
        ),
        (
            "example.test/redirect://next",
            "https://example.test/redirect://next",
            "https://example.test/",
        ),
    ] {
        check(&allow(&[pattern]), &[matching], &[other]);
        check(&prohibit(&[pattern]), &[other], &[matching]);
    }
    // As with a scheme: a prohibited path covers all that starts with it, an allowed one does not.
    let url = "https://a.example.test/docs-old";
    check(&prohibit(&["example.test/docs"]), &[], &[url]);
    check(&allow(&["*.example.test/docs"]), &[], &[url]);
}

#[test]
fn a_browser_page_has_a_path_even_when_the_url_shows_none() {
    for pattern in [
        "chrome://version",
        "chrome*://version/*",
        "chrome://version/",
    ] {
        let urls = ["chrome://version", "chrome://version/"];
        check(&prohibit(&[pattern]), &["chrome://settings"], &urls);
        check(&allow(&[pattern]), &urls, &["chrome://settings"]);
    }
}

/// As upstream, which ends the host only at a `/`.
#[test]
fn a_query_right_after_the_host_matches_nothing() {
    let url = "https://example.com/?a=1";
    check(&allow(&["example.com?a=1"]), &[], &[url]);
    check(&prohibit(&["example.com?a=1"]), &[url], &[]);
}

#[test]
fn www_is_added_only_for_one_dot_domains() {
    check(
        &allow(&["example.com", "example.co.uk", "mail.example.org"]),
        &[
            "https://example.com",
            "https://www.example.com",
            "https://example.co.uk",
            "https://mail.example.org",
        ],
        &[
            "https://mail.example.com",
            "https://www.notexample.com",
            "https://www.example.co.uk",
            "https://www.mail.example.org",
            "https://example.org",
        ],
    );
    check(
        &allow(&["https://example.com"]),
        &[],
        &["https://www.example.com"],
    );
}

#[test]
fn a_bare_prohibited_domain_covers_its_subdomains() {
    check(
        &prohibit(&["wikipedia.org", "mail.example.com"]),
        &[
            "https://wikipedia.org.evil.com/",
            "https://notwikipedia.org/",
            "https://example.com/",
            "https://www.example.com/",
        ],
        &[
            "https://en.wikipedia.org/wiki/X",
            "https://m.en.wikipedia.org/",
            "https://www.wikipedia.org/",
            "https://a.mail.example.com/",
            "https://mail.example.com/",
        ],
    );
    check(
        &allow(&["wikipedia.org"]),
        &["https://www.wikipedia.org/"],
        &["https://de.wikipedia.org/"],
    );
}

#[test]
fn a_prohibited_scheme_pattern_without_a_port_blocks_every_port() {
    check(
        &prohibit(&["http://evil.test"]),
        &["http://good.test:8080/", "https://evil.test/"],
        &["http://evil.test:8080/x", "http://evil.test/"],
    );
    check(
        &allow(&["http://ok.test"]),
        &["http://ok.test/", "http://ok.test:80/"],
        &["http://ok.test:8080/"],
    );
}

#[test]
fn a_prohibited_path_covers_everything_that_starts_with_it() {
    check(
        &prohibit(&[
            "https://site.test/admin",
            "https://site.test/find?q=",
            "https://glob.test/x?*",
            "https://glob.test/*/private",
            "https://all.test/",
            "https://mark.test/a#b",
        ]),
        &[
            "https://site.test/",
            "https://site.test/find",
            "https://site.test/find?p=1",
            "https://glob.test/",
            "https://glob.test/private",
        ],
        &[
            "https://site.test/admin",
            "https://site.test/admin/x",
            "https://site.test/admin.php",
            "https://site.test/admin-panel?a=1",
            "https://site.test/x/../admin.php",
            "https://site.test/find?q=abc",
            "https://glob.test/x?a=1",
            "https://glob.test/a/b/private",
            "https://all.test",
            "https://all.test/any?x",
            "https://mark.test/a",
        ],
    );
    // An allowlist keeps the strict reading.
    check(
        &allow(&["https://site.test/admin", "https://site.test/find?q="]),
        &["https://site.test/admin/x", "https://site.test/find?q="],
        &[
            "https://site.test/admin.php",
            "https://site.test/find?q=abc",
        ],
    );
}

#[test]
fn prohibited_is_ignored_when_an_allowlist_is_set() {
    let policy = UrlPolicy {
        prohibited_domains: owned(&["https://example.com"]),
        ..allow(&["*.example.com"])
    };
    check(
        &policy,
        &["https://example.com", "https://api.example.com"],
        &["https://notexample.com"],
    );
}

#[test]
fn internal_pages_stay_reachable_when_everything_is_prohibited() {
    check(
        &prohibit(&["*"]),
        &["about:blank", "about:blank#x", "chrome://newtab/"],
        &["https://example.com"],
    );
}

#[test]
fn ports_and_hostless_urls() {
    check(
        &allow(&["localhost"]),
        &["http://localhost:8080/", "http://localhost:3000/"],
        &[],
    );
    check(
        &allow(&["localhost:8080", "secure.test:443"]),
        &["http://localhost:8080/", "https://secure.test/"],
        &["http://localhost:3000/", "http://secure.test/"],
    );
    check(
        &allow(&["http://localhost:8080"]),
        &["http://localhost:8080/x"],
        &["http://localhost:80801/", "http://localhost/"],
    );
    check(
        &allow(&["http://localhost:*"]),
        &["http://localhost:3000/", "http://localhost/"],
        &["https://localhost:3000/"],
    );
    check(
        &allow(&["example.com", "localhost"]),
        &["about:blank#x", "blob:https://evil.com/0b1d"],
        &[
            "javascript:alert(1)",
            "view-source:https://example.com/",
            "ftp://example.com/",
            "",
            "http://",
            "http://example.com:99999/",
        ],
    );
}

#[test]
fn hosts_convert_as_chrome_does() {
    check(
        &prohibit(&["faß.de", "https://*.bücher.de", "evil.com"]),
        &["https://fass.de/", "https://evil.co/"],
        &[
            "https://xn--fa-hia.de/",
            "https://faß.de/",
            "https://www.xn--bcher-kva.de/",
            "https://evil.com./",
            "http://evil。com/",
        ],
    );
    check(
        &allow(&[
            "xn--mnchen-3ya.de",
            "*.münchen.de",
            "Example.COM",
            "a.test.",
        ]),
        &[
            "https://münchen.de/",
            "https://WWW.MÜNCHEN.de/",
            "https://example.com./",
            "https://ex%61mple.com/",
            "https://a.test/",
        ],
        &["https://xn--mnchen-3ya.de.evil/"],
    );
}

#[test]
fn ipv6_patterns_are_not_read_as_host_and_port() {
    check(
        &prohibit(&["::1"]),
        &["http://[::2]/"],
        &["http://[::1]/", "http://[::1]:8080/"],
    );
    check(
        &allow(&["[::1]:8080", "2001:db8::1"]),
        &["http://[::1]:8080/", "http://[2001:db8::1]/"],
        &["http://[::1]:9/", "http://[2001:db8::2]/"],
    );
}

#[test]
fn dot_segments_cannot_escape_a_path_prefix() {
    check(
        &allow(&["https://example.com/docs"]),
        &[
            "https://example.com/docs/a/../b",
            "https://example.com/x/../docs/a",
        ],
        &[
            "https://example.com/docs/../admin",
            "https://example.com/docs/%2e%2E/admin",
            "https://example.com/docs\\..\\admin",
        ],
    );
}

#[test]
fn ip_literals_in_every_form_chrome_reads() {
    check(
        &block_ips(),
        &[
            "https://example.com",
            "http://localhost:8080/api",
            "https://123example.com",
        ],
        &[
            "http://1.1.1.1:8080/api",
            "http://[2001:db8::1]/",
            "http://0x7f.1/",
            "http://0177.0.0.1/",
            "http://127.1/",
            "http://0x7f。1/",
            "http://%31%32%37.0.0.1/",
        ],
    );
    let both = UrlPolicy {
        block_ip_addresses: true,
        ..allow(&["192.168.1.1", "example.com"])
    };
    check(&both, &["https://example.com"], &["http://192.168.1.1/"]);
}

#[test]
fn file_urls_are_blocked_under_every_rule() {
    for policy in [
        allow(&["example.com"]),
        prohibit(&["evil.com"]),
        block_ips(),
        allow(&["file://*", "localhost"]),
    ] {
        for url in [
            "file:///etc/passwd",
            "file://localhost/etc/hosts",
            "FILE://LOCALHOST/proc/self/environ",
            " file://h/x",
        ] {
            let why = policy.blocked(url).expect("blocked");
            assert!(why.contains("is a file: URL or has no host"), "{why}");
        }
    }
}

#[test]
fn a_refusal_names_the_host_and_the_rule_but_not_the_url() {
    for (policy, url, want) in [
        (
            allow(&["example.com", "*.example.org"]),
            "https://evil.com/x?token=secret",
            "blocked: evil.com is not in allowed_domains (example.com, *.example.org)",
        ),
        (
            prohibit(&["evil.com"]),
            "https://evil.com",
            "blocked: evil.com is in prohibited_domains (evil.com)",
        ),
        (
            block_ips(),
            "http://10.0.0.1/",
            "blocked: 10.0.0.1 is an IP address (block_ip_addresses=True)",
        ),
        (
            prohibit(&["evil.com"]),
            "javascript:x",
            "blocked: \"javascript:x\" is a file: URL or has no host, and the browser is limited to \
             sites outside prohibited_domains (evil.com)",
        ),
    ] {
        assert_eq!(policy.blocked(url).as_deref(), Some(want));
    }
    let many: Vec<String> = (0..12).map(|n| format!("d{n}.com")).collect();
    let many = UrlPolicy {
        allowed_domains: many,
        ..Default::default()
    };
    let why = many.blocked("https://evil.com").expect("blocked");
    assert!(why.ends_with("d9.com, ... (12 patterns))"), "{why}");
}
