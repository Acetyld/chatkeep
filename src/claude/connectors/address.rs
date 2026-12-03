//! The address of a connector. chatkeep shows only the parts of it that are certainly no
//! secret, and tells two addresses apart without showing what differs.

use percent_encoding::percent_decode_str;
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

    /// What orders addresses that look the same once their hidden parts are left out.
    pub(crate) fn order(&self) -> [u8; 32] {
        self.id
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

/// A host label that is a plain word: letters and hyphens. A label with digits, or a long
/// one, can be a key some services put in the host name.
fn plain_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= 24
        && label.chars().all(|ch| ch.is_ascii_lowercase() || ch == '-')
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

/// The words of an address that may be part of a secret, for finding lines that repeat it:
/// every run of letters and digits of four or more, however the address was written.
pub fn telling_words(url: &str) -> Vec<String> {
    let decoded = percent_decode_str(url).decode_utf8_lossy().to_lowercase();
    let mut words: Vec<String> = decoded
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .filter(|word| word.len() >= 4 && !PLAIN_PARTS.contains(word))
        .map(str::to_string)
        .collect();
    words.sort();
    words.dedup();
    words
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
                "https://hooks.example.test/.../.../mcp",
            ),
            (
                "https://hooks.example.test/mcp/sk_live_AbCdEfGhIjKl",
                "https://hooks.example.test/mcp/...",
            ),
            (
                "https://tok3nABCDEFGHIJKLMNOP12345.hooks.example.test/mcp",
                "https://....hooks.example.test/mcp",
            ),
            (
                "https://hooks.example.test/mcp/abc123.def456",
                "https://hooks.example.test/mcp/...",
            ),
            (
                "https://hooks.example.test/mcp/key%3Dabc123",
                "https://hooks.example.test/mcp/...",
            ),
            (
                "https://hooks.example.test/mcp;token=abcd1234",
                "https://hooks.example.test/...",
            ),
            (
                "https://hooks.example.test/teamsecret/mcp",
                "https://hooks.example.test/.../mcp",
            ),
            (
                "https://hooks.example.test/mcp#frag",
                "https://hooks.example.test/mcp",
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
    fn the_words_of_an_address_are_found_however_it_is_written() {
        let words = telling_words("https://hooks.example.test/mcp?token=s3cr3t%2Dvalue");
        assert!(words.contains(&"s3cr3t".to_string()), "{words:?}");
        assert!(words.contains(&"value".to_string()));
        assert!(!words.contains(&"https".to_string()));
        assert!(like_an_address("https://x.test/mcp"));
        assert!(like_an_address("x.test/mcp?a=b"));
        assert!(!like_an_address("Resolved Staff MCP"));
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
