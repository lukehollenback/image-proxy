//! The source allowlist: parsing `ALLOWED_SOURCES` and matching source URLs (spec §2.3, §4.1).

use url::{Host, Url};

use crate::error::{ProxyError, excerpt};

/// The deployment variable that holds the allowlist (spec §2.3).
pub const ALLOWED_SOURCES: &str = "ALLOWED_SOURCES";

/// Why the allowlist configuration is unusable. Every request but `GET /` fails with it (AC-C1, AC-C2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    /// `ALLOWED_SOURCES` is missing or empty (AC-C1).
    Missing,
    /// An entry is malformed (AC-C2).
    Malformed { entry: String, reason: &'static str },
}

impl ConfigError {
    /// The 500 error that every request but `GET /` returns.
    pub fn to_proxy_error(&self) -> ProxyError {
        ProxyError::Misconfigured(match self {
            Self::Missing => {
                format!("{ALLOWED_SOURCES} is not configured; set it to a comma-separated list of allowed source hosts")
            }
            Self::Malformed { entry, reason } => {
                format!("{ALLOWED_SOURCES} entry {} is malformed: {reason}", excerpt(entry))
            }
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum HostPattern {
    /// `host` → exactly this host.
    Exact(String),
    /// `*.domain` → any subdomain of `domain`, not `domain` itself.
    Subdomains(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    host: HostPattern,
    /// `/prefix/` → the URL path must start with it. It always ends in `/`.
    path_prefix: Option<String>,
}

/// A parsed, valid allowlist (spec §4.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllowList {
    entries: Vec<Entry>,
}

fn malformed(entry: &str, reason: &'static str) -> ConfigError {
    ConfigError::Malformed {
        entry: entry.to_string(),
        reason,
    }
}

fn parse_entry(entry: &str) -> Result<Entry, ConfigError> {
    if entry.is_empty() {
        return Err(malformed(entry, "it is empty"));
    }
    if entry.contains("://") {
        return Err(malformed(
            entry,
            "it contains a scheme; list hosts only, such as example.com",
        ));
    }
    if entry.contains('?') || entry.contains('#') {
        return Err(malformed(entry, "it contains a query or fragment"));
    }
    let (host, path) = match entry.split_once('/') {
        Some((host, path)) => (host, Some(format!("/{path}"))),
        None => (entry, None),
    };
    if host.contains(':') {
        return Err(malformed(entry, "it contains a port"));
    }
    let (subdomains, bare_host) = match host.strip_prefix("*.") {
        Some(rest) => (true, rest),
        None => (false, host),
    };
    if bare_host.contains('*') || path.as_deref().is_some_and(|p| p.contains('*')) {
        return Err(malformed(entry, "a wildcard is only allowed as a leading `*.`"));
    }
    let host_ok = !bare_host.is_empty()
        && bare_host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-');
    if !host_ok {
        return Err(malformed(
            entry,
            "its host may contain only letters, digits, dots, and hyphens",
        ));
    }
    if path.as_deref().is_some_and(|p| !p.ends_with('/')) {
        return Err(malformed(entry, "its path prefix must end in `/`"));
    }
    let host = bare_host.to_ascii_lowercase();
    Ok(Entry {
        host: if subdomains {
            HostPattern::Subdomains(host)
        } else {
            HostPattern::Exact(host)
        },
        path_prefix: path,
    })
}

impl AllowList {
    /// Parses the value of `ALLOWED_SOURCES`, which is `None` when the variable is unset (spec §2.3).
    pub fn parse(raw: Option<&str>) -> Result<Self, ConfigError> {
        let raw = raw.map(str::trim).unwrap_or_default();
        if raw.is_empty() {
            return Err(ConfigError::Missing);
        }
        let entries = raw
            .split(',')
            .map(|entry| parse_entry(entry.trim()))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self { entries })
    }

    /// Allows the source, or explains why it is forbidden (spec §4.1).
    ///
    /// `own_host` is the proxy request's host, which is never fetched, so the proxy can't loop
    /// through itself (AC-S5).
    pub fn check(&self, source: &Url, own_host: &str) -> Result<(), ProxyError> {
        let host = match source.host() {
            Some(Host::Domain(domain)) => domain.to_ascii_lowercase(),
            // AC-S6: IP literals never match.
            Some(Host::Ipv4(_) | Host::Ipv6(_)) => {
                return Err(ProxyError::Forbidden(
                    "sources must use a host name, not an IP address".to_string(),
                ));
            }
            None => return Err(ProxyError::BadRequest("the source URL has no host".to_string())),
        };
        if host.eq_ignore_ascii_case(own_host) {
            return Err(ProxyError::Forbidden("the proxy won't fetch from itself".to_string()));
        }
        let path = source.path();
        let allowed = self.entries.iter().any(|entry| {
            let host_matches = match &entry.host {
                HostPattern::Exact(exact) => host == *exact,
                HostPattern::Subdomains(domain) => host
                    .strip_suffix(domain.as_str())
                    .is_some_and(|sub| sub.len() > 1 && sub.ends_with('.')),
            };
            host_matches
                && entry
                    .path_prefix
                    .as_deref()
                    .is_none_or(|prefix| path.starts_with(prefix))
        });
        if allowed {
            Ok(())
        } else {
            Err(ProxyError::Forbidden(format!(
                "source host {} (at this path) is not in this deployment's allowed sources",
                excerpt(&host)
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWN_HOST: &str = "proxy.example";

    fn allow(raw: &str) -> AllowList {
        AllowList::parse(Some(raw)).unwrap_or_else(|e| panic!("{raw} should parse: {e:?}"))
    }

    fn check(list: &AllowList, url: &str) -> Result<(), ProxyError> {
        list.check(&Url::parse(url).unwrap(), OWN_HOST)
    }

    // AC-C1: missing or empty configuration.
    #[test]
    fn missing_or_empty_config_is_an_error_ac_c1() {
        assert_eq!(AllowList::parse(None), Err(ConfigError::Missing));
        assert_eq!(AllowList::parse(Some("  ")), Err(ConfigError::Missing));
        let error = ConfigError::Missing.to_proxy_error();
        assert_eq!(error.status(), 500);
        assert!(error.message().contains(ALLOWED_SOURCES));
    }

    // AC-C2: each kind of malformed entry, quoted in the message.
    #[test]
    fn malformed_entries_are_errors_ac_c2() {
        for entry in [
            "https://example.com",
            "example.com:8080",
            "example.com/a?b/",
            "example.com/a#b/",
            "ex*ample.com",
            "*.*.example.com",
            "example.com/*/",
            "exa_mple.com",
            "example.com/no-trailing-slash",
            "*.",
        ] {
            let error = AllowList::parse(Some(&format!("ok.example, {entry}"))).unwrap_err();
            assert!(matches!(error, ConfigError::Malformed { .. }), "{entry}");
            let proxy_error = error.to_proxy_error();
            assert_eq!(proxy_error.status(), 500);
            assert!(
                proxy_error.message().contains(entry),
                "{entry}: {}",
                proxy_error.message()
            );
        }
        assert!(matches!(
            AllowList::parse(Some("a.example,,b.example")),
            Err(ConfigError::Malformed { .. })
        ));
    }

    #[test]
    fn entries_tolerate_whitespace_and_newlines() {
        let list = allow(" a.example ,\n  b.example/x/ ,\n*.c.example");
        assert!(check(&list, "https://a.example/z.png").is_ok());
        assert!(check(&list, "https://b.example/x/z.png").is_ok());
        assert!(check(&list, "https://d.c.example/z.png").is_ok());
    }

    // AC-S1: an unmatched source is a 403 naming the host.
    #[test]
    fn unmatched_source_is_forbidden_ac_s1() {
        let error = check(&allow("a.example"), "https://evil.example/a.png").unwrap_err();
        assert_eq!(error.status(), 403);
        assert!(error.message().contains("evil.example"));
    }

    // AC-S2: a path-prefix entry scopes the host to one owner.
    #[test]
    fn path_prefix_scopes_host_ac_s2() {
        let list = allow("raw.githubusercontent.com/lukehollenback/");
        assert!(check(&list, "https://raw.githubusercontent.com/lukehollenback/x/main/a.png").is_ok());
        assert_eq!(
            check(&list, "https://raw.githubusercontent.com/someoneelse/x/main/a.png")
                .unwrap_err()
                .status(),
            403
        );
        assert_eq!(
            check(&list, "https://raw.githubusercontent.com/lukehollenbacker/x/a.png")
                .unwrap_err()
                .status(),
            403
        );
    }

    // AC-S3: dot segments are resolved before the prefix is matched.
    #[test]
    fn dot_segments_cannot_escape_a_prefix_ac_s3() {
        let list = allow("raw.githubusercontent.com/lukehollenback/");
        let url = Url::parse("https://raw.githubusercontent.com/lukehollenback/../evil/a.png").unwrap();
        assert_eq!(url.path(), "/evil/a.png");
        assert_eq!(list.check(&url, OWN_HOST).unwrap_err().status(), 403);
        let encoded = Url::parse("https://raw.githubusercontent.com/lukehollenback/%2e%2e/evil/a.png").unwrap();
        assert_eq!(list.check(&encoded, OWN_HOST).unwrap_err().status(), 403);
    }

    // AC-S4: `*.domain` matches subdomains only.
    #[test]
    fn wildcard_matches_subdomains_only_ac_s4() {
        let list = allow("*.lukehollenback.me");
        assert!(check(&list, "https://cdn.lukehollenback.me/a.png").is_ok());
        assert!(check(&list, "https://a.b.lukehollenback.me/a.png").is_ok());
        assert_eq!(
            check(&list, "https://lukehollenback.me/a.png").unwrap_err().status(),
            403
        );
        assert_eq!(
            check(&list, "https://evillukehollenback.me/a.png")
                .unwrap_err()
                .status(),
            403
        );
        let with_apex = allow("*.lukehollenback.me,lukehollenback.me");
        assert!(check(&with_apex, "https://lukehollenback.me/a.png").is_ok());
    }

    // AC-S5: the proxy never fetches itself, even when allowlisted.
    #[test]
    fn own_host_is_forbidden_ac_s5() {
        let list = allow("*.example,proxy.example");
        assert_eq!(
            check(&list, "https://proxy.example/_/https://a.example/a.png")
                .unwrap_err()
                .status(),
            403
        );
        assert_eq!(check(&list, "https://PROXY.example/a.png").unwrap_err().status(), 403);
    }

    // AC-S6: IP literals are forbidden.
    #[test]
    fn ip_literals_are_forbidden_ac_s6() {
        let list = allow("a.example");
        assert_eq!(check(&list, "https://127.0.0.1/a.png").unwrap_err().status(), 403);
        assert_eq!(check(&list, "https://[::1]/a.png").unwrap_err().status(), 403);
    }

    #[test]
    fn hosts_match_case_insensitively() {
        let list = allow("A.Example");
        assert!(check(&list, "https://a.EXAMPLE/x.png").is_ok());
    }
}
