//! The address of a connector, shown without anything that could be a secret.

use url::Url;

/// What stands in for a part of an address that is hidden.
pub const HIDDEN: &str = "...";

/// An address as chatkeep shows and compares it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Address {
    /// The address without sign-in data, query and anything that looks like a key.
    pub shown: String,
    /// Whether `shown` leaves something out, so it is not the address to connect to.
    pub masked: bool,
    /// What two entries for the same server have in common.
    pub key: String,
    pub host: String,
}

/// A path part that may be a key: long, and mixing letters and digits. A normal path part
/// (`mcp`, `v1`, `http`) never is.
fn like_a_key(part: &str) -> bool {
    part.len() >= 20
        && part.chars().any(|ch| ch.is_ascii_digit())
        && part.chars().any(|ch| ch.is_ascii_alphabetic())
}

pub fn address(raw: &str) -> Address {
    let Ok(url) = Url::parse(raw.trim()) else {
        return Address {
            shown: "(address chatkeep cannot read)".to_string(),
            masked: true,
            key: format!("unreadable:{}", raw.len()),
            host: String::new(),
        };
    };
    let host = url.host_str().unwrap_or_default().to_string();
    let mut masked =
        !url.username().is_empty() || url.password().is_some() || url.fragment().is_some();
    let mut shown = format!("{}://{host}", url.scheme());
    if let Some(port) = url.port() {
        shown.push_str(&format!(":{port}"));
    }
    let parts: Vec<String> = url
        .path()
        .split('/')
        .map(|part| {
            if like_a_key(part) {
                masked = true;
                HIDDEN.to_string()
            } else {
                part.to_string()
            }
        })
        .collect();
    shown.push_str(&parts.join("/"));
    let key = shown.trim_end_matches('/').to_ascii_lowercase();
    if url.query().is_some_and(|query| !query.is_empty()) {
        masked = true;
        shown.push_str(&format!("?{HIDDEN}"));
    }
    Address {
        shown,
        masked,
        key,
        host,
    }
}

/// Whether Anthropic itself runs the server: such a connector comes with the account and
/// cannot be added anywhere else.
pub fn built_in(host: &str) -> bool {
    [
        "anthropic.com",
        "claude.ai",
        "claude.com",
        "claudemcpcontent.com",
    ]
    .iter()
    .any(|own| host == *own || host.ends_with(&format!(".{own}")))
}

/// A name Claude Code accepts for a server: letters, digits, `-` and `_`.
pub fn valid_local_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
}

/// A local name made from the name a connector has in an account: `Resolved Staff MCP`
/// becomes `resolved-staff-mcp`.
pub fn local_name(name: &str) -> String {
    let mut out = String::new();
    for ch in name.trim().chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch.to_ascii_lowercase());
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_matches('-').to_string();
    if out.is_empty() {
        "connector".to_string()
    } else {
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_address_is_shown_whole() {
        let found = address("https://MCP.Plane.so/http/mcp/");
        assert_eq!(found.shown, "https://mcp.plane.so/http/mcp/");
        assert_eq!(found.key, "https://mcp.plane.so/http/mcp");
        assert!(!found.masked);
        assert_eq!(found.host, "mcp.plane.so");
    }

    #[test]
    fn a_query_sign_in_data_and_long_keys_are_hidden() {
        let found =
            address("https://user:pw@mcp.test:8443/s/abc123def456ghi789jkl0/mcp?token=s3cr3t#x");
        assert_eq!(found.shown, "https://mcp.test:8443/s/.../mcp?...");
        assert!(found.masked);
        for secret in ["pw", "abc123def456ghi789jkl0", "s3cr3t", "user"] {
            assert!(!found.shown.contains(secret), "{}", found.shown);
            assert!(!found.key.contains(secret), "{}", found.key);
        }
    }

    #[test]
    fn text_that_is_no_address_shows_nothing_of_itself() {
        let found = address("not a url with secret-token");
        assert!(found.masked);
        assert!(!found.shown.contains("secret"));
        assert!(!found.key.contains("secret"));
    }

    #[test]
    fn anthropic_hosts_are_built_in() {
        assert!(built_in("api.anthropic.com"));
        assert!(built_in("sandbox.claudemcpcontent.com"));
        assert!(!built_in("mcp.plane.so"));
        assert!(!built_in("notanthropic.com"));
    }

    #[test]
    fn local_names_fit_what_claude_code_accepts() {
        assert_eq!(local_name("Resolved Staff MCP"), "resolved-staff-mcp");
        assert_eq!(local_name("  Cloudflare  API! "), "cloudflare-api");
        assert_eq!(local_name("***"), "connector");
        assert!(valid_local_name("its-a_plan2"));
        assert!(!valid_local_name("Plane Test"));
        assert!(!valid_local_name(""));
    }
}
