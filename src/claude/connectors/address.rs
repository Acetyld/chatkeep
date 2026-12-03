//! The address of a connector. chatkeep shows only the parts of it that are certainly no
//! secret, and tells two addresses apart without showing what differs.

use sha2::{Digest, Sha256};
use url::{Host, Url};

/// What stands in for a part of an address that is hidden.
pub const HIDDEN: &str = "...";

/// Path parts that are plain words of an address, never a key. Every other part is hidden.
const PLAIN_PARTS: [&str; 20] = [
    "mcp",
    "sse",
    "api",
    "http",
    "https",
    "rpc",
    "rest",
    "stream",
    "events",
    "message",
    "messages",
    "server",
    "servers",
    "public",
    "connect",
    "app",
    "apps",
    "tools",
    "mcps",
    "streamable",
];

/// An address as chatkeep shows and compares it.
#[derive(Clone)]
pub struct Address {
    /// The address with everything left out that could be a secret.
    pub shown: String,
    /// Whether `shown` leaves something out, so it is not the address to connect to.
    pub masked: bool,
    pub host: String,
    /// Whether it is an http or https address: the only kind chatkeep hands to Claude Code.
    pub web: bool,
    /// A fingerprint of the whole address. Two entries are the same server when it is equal.
    /// It only lives in memory: it is compared, never shown or stored.
    id: [u8; 32],
    /// The whole address, trimmed and written out again by the parser.
    full: String,
}

/// An address never prints its hidden parts, also not in a debug line.
impl std::fmt::Debug for Address {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Address")
            .field("shown", &self.shown)
            .field("masked", &self.masked)
            .finish_non_exhaustive()
    }
}

impl Address {
    /// Whether `other` is the same server: the whole address is the same.
    pub fn same_as(&self, other: &Address) -> bool {
        self.id == other.id
    }

    /// A short mark that tells this address from others that look the same once their
    /// hidden parts are left out. It is made with a key only this machine has, so it says
    /// nothing about the address, and it is the same on every run.
    pub(crate) fn mark(&self, key: &[u8], length: usize) -> String {
        let mut hash = Sha256::new();
        hash.update(key);
        hash.update(self.id);
        hash.update(key);
        hash.finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()[..length]
            .to_string()
    }

    /// The address to connect to, when it is a web address and nothing of it is hidden.
    pub fn open_url(&self) -> Option<&str> {
        (self.web && !self.masked).then_some(self.full.as_str())
    }

    /// The whole address, for Claude Code only. The caller knows the user typed it.
    pub(crate) fn typed_url(&self) -> Option<&str> {
        self.web.then_some(self.full.as_str())
    }

    /// `shown` as the start of a row key: lowercase, without a trailing slash.
    pub fn base_key(&self) -> String {
        self.shown.trim_end_matches('/').to_ascii_lowercase()
    }
}

/// Words a host commonly starts with. A label before the site's own name is shown only when
/// it is one of these, or several of them joined by hyphens (`staff-mcp`): any other label
/// can be a key some services put in the host name.
const PLAIN_LABELS: [&str; 22] = [
    "api", "mcp", "www", "app", "apps", "staff", "staging", "dev", "test", "beta", "prod", "sse",
    "connect", "gateway", "server", "tools", "projects", "docs", "sandbox", "auth", "web", "cloud",
];

fn plain_label(label: &str) -> bool {
    !label.is_empty() && label.split('-').all(|word| PLAIN_LABELS.contains(&word))
}

fn plain_part(part: &str) -> bool {
    let version = |part: &str| {
        part.strip_prefix('v').is_some_and(|digits| {
            (1..=2).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit())
        })
    };
    part.is_empty() || PLAIN_PARTS.contains(&part) || version(part)
}

fn fingerprint(text: &str) -> [u8; 32] {
    Sha256::digest(text.as_bytes()).into()
}

pub fn address(raw: &str) -> Address {
    let trimmed = raw.trim();
    let parsed = Url::parse(trimmed)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https") && url.host().is_some());
    let Some(mut url) = parsed else {
        return Address {
            shown: "(not a web address)".to_string(),
            masked: true,
            host: String::new(),
            web: false,
            id: fingerprint(&format!("other:{trimmed}")),
            full: String::new(),
        };
    };
    let mut masked =
        !url.username().is_empty() || url.password().is_some() || url.fragment().is_some();
    url.set_fragment(None);
    let host = url.host_str().unwrap_or_default().to_string();
    let shown_host = match url.host() {
        Some(Host::Domain(domain)) => {
            let labels: Vec<&str> = domain.split('.').collect();
            // The last two labels are the public name of the site. What stands before them
            // is shown only when it is a plain word.
            let own = labels.len().saturating_sub(2);
            labels
                .iter()
                .enumerate()
                .map(|(index, label)| {
                    if index >= own || plain_label(label) {
                        (*label).to_string()
                    } else {
                        masked = true;
                        HIDDEN.to_string()
                    }
                })
                .collect::<Vec<_>>()
                .join(".")
        }
        _ => host.clone(),
    };
    let mut shown = format!("{}://{shown_host}", url.scheme());
    if let Some(port) = url.port() {
        shown.push_str(&format!(":{port}"));
    }
    let parts: Vec<&str> = url
        .path()
        .split('/')
        .map(|part| {
            if plain_part(part) {
                part
            } else {
                masked = true;
                HIDDEN
            }
        })
        .collect();
    shown.push_str(&parts.join("/"));
    if url.query().is_some_and(|query| !query.is_empty()) {
        masked = true;
        shown.push_str(&format!("?{HIDDEN}"));
    }
    // One server written with and without a closing slash is one server.
    let mut same = url.clone();
    if same.query().is_none() {
        let path = same.path().trim_end_matches('/').to_string();
        same.set_path(&path);
    }
    Address {
        shown,
        masked,
        host,
        web: true,
        id: fingerprint(same.as_str()),
        full: url.to_string(),
    }
}

/// Whether `text` looks like an address someone typed, and so must not be repeated.
pub fn like_an_address(text: &str) -> bool {
    text.contains("://") || text.contains(['/', '?', '=', '@', '%'])
}

/// Text from a file of the app, safe to print: without control characters (an escape
/// sequence could rewrite the terminal), without marks that turn the reading direction, and
/// not endless.
pub fn clean(text: &str) -> String {
    text.chars()
        .filter(|ch| {
            !ch.is_control()
                && !matches!(ch, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .take(200)
        .collect::<String>()
        .trim()
        .to_string()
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

/// A name Claude Code accepts for a server: letters, digits, `-` and `_`. It never starts
/// with a dash, so it can never be read as a flag.
pub fn valid_local_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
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
        for url in [
            "https://MCP.Plane.so/http/mcp/",
            "https://staff-mcp.example.com/api/v1/mcp",
            "http://localhost:8080/sse",
            "https://127.0.0.1:9000/mcp",
            "https://example.com",
        ] {
            let found = address(url);
            assert!(!found.masked, "{url}: {}", found.shown);
            assert!(found.web);
            assert!(found.open_url().is_some());
        }
        let found = address("https://MCP.Plane.so/http/mcp/");
        assert_eq!(found.shown, "https://mcp.plane.so/http/mcp/");
        assert_eq!(found.base_key(), "https://mcp.plane.so/http/mcp");
        assert_eq!(found.host, "mcp.plane.so");
        assert!(found.same_as(&address("  https://mcp.plane.so/http/mcp ")));
        assert_eq!(found.open_url(), Some("https://mcp.plane.so/http/mcp/"));
    }

    #[test]
    fn only_what_is_certainly_no_secret_is_shown() {
        let cases = [
            (
                "https://user:pw@mcp.test:8443/s/abc123def456ghi789jkl0/mcp?token=s3cr3t#x",
                "https://mcp.test:8443/.../.../mcp?...",
            ),
            (
                "https://hooks.example.test/s/a1b2c3d4e5f6a7b8/mcp",
                "https://....example.test/.../.../mcp",
            ),
            (
                "https://hooks.example.test/mcp/sk_live_AbCdEfGhIjKl",
                "https://....example.test/mcp/...",
            ),
            (
                "https://tok3nABCDEFGHIJKLMNOP12345.hooks.example.test/mcp",
                "https://........example.test/mcp",
            ),
            (
                "https://hooks.example.test/mcp/abc123.def456",
                "https://....example.test/mcp/...",
            ),
            (
                "https://hooks.example.test/mcp/key%3Dabc123",
                "https://....example.test/mcp/...",
            ),
            (
                "https://hooks.example.test/mcp;token=abcd1234",
                "https://....example.test/...",
            ),
            (
                "https://hooks.example.test/teamsecret/mcp",
                "https://....example.test/.../mcp",
            ),
            (
                "https://hooks.example.test/mcp#frag",
                "https://....example.test/mcp",
            ),
        ];
        for (url, shown) in cases {
            let found = address(url);
            assert_eq!(found.shown, shown, "{url}");
            assert!(found.masked, "{url}");
            assert_eq!(found.open_url(), None, "{url}");
            assert!(!format!("{found:?}").contains("abc"), "{found:?}");
        }
    }

    #[test]
    fn addresses_that_look_the_same_are_still_told_apart() {
        let one = address("https://api.multi.test/mcp?tenant=one");
        let two = address("https://api.multi.test/mcp?tenant=two");
        assert_eq!(one.shown, two.shown);
        assert!(!one.same_as(&two));
        assert!(one.same_as(&address("https://API.multi.test/mcp?tenant=one")));
    }

    #[test]
    fn what_is_no_web_address_shows_nothing_of_itself() {
        for raw in [
            "not a url with secret-token",
            "file:///etc/hosts",
            "javascript:alert(1)",
            "ssh://git@host.test/x",
            "ftp://files.test/mcp",
        ] {
            let found = address(raw);
            assert!(found.masked && !found.web, "{raw}");
            assert_eq!(found.shown, "(not a web address)");
            assert_eq!(found.open_url(), None);
            assert_eq!(found.typed_url(), None);
        }
    }

    #[test]
    fn what_looks_like_an_address_is_told_from_a_name() {
        assert!(like_an_address("https://x.test/mcp"));
        assert!(like_an_address("x.test/mcp?a=b"));
        assert!(!like_an_address("Resolved Staff MCP"));
    }

    #[test]
    fn a_host_shows_its_own_name_and_common_words_only() {
        for (url, shown) in [
            (
                "https://mysecretkey.example.com/mcp",
                "https://....example.com/mcp",
            ),
            (
                "https://sk-live-abc.example.com/mcp",
                "https://....example.com/mcp",
            ),
            (
                "https://tok3n.example.co.uk/mcp",
                "https://........co.uk/mcp",
            ),
            (
                "https://api.secret.example.com/mcp",
                "https://api.....example.com/mcp",
            ),
        ] {
            let found = address(url);
            assert_eq!(found.shown, shown, "{url}");
            assert!(found.masked);
        }
        for url in [
            "https://staff-mcp.example.com/mcp",
            "https://api.staging.example.com/mcp",
            "https://example.com:31337/mcp",
            "https://[::1]:9000/mcp",
        ] {
            assert!(!address(url).masked, "{url}");
        }
        let one = address("https://api.multi.test/mcp?tenant=one");
        let mark = one.mark(b"key", 8);
        assert_eq!(mark.len(), 8);
        assert_eq!(
            mark,
            address("https://API.multi.test/mcp?tenant=one").mark(b"key", 8)
        );
        assert_ne!(mark, one.mark(b"other", 8));
    }

    #[test]
    fn text_from_a_file_is_made_safe_to_print() {
        assert_eq!(
            clean("Nice\u{1b}[2K\rHid\u{202e}den\n\u{7}"),
            "Nice[2KHidden"
        );
        assert_eq!(clean(&"x".repeat(500)).len(), 200);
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
        assert_eq!(local_name("--yes"), "yes");
        assert_eq!(local_name("***"), "connector");
        assert!(valid_local_name("its-a_plan2"));
        assert!(!valid_local_name("Plane Test"));
        assert!(!valid_local_name("-plane"));
        assert!(!valid_local_name(""));
    }
}
