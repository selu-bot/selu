//! Fetching an address for one of core's own watches.
//!
//! The address comes from the user or from their Selu — and the Selu may have
//! found it in text someone else wrote. So core fetches under a fixed policy
//! of its own, the counterpart of what the egress proxy does for a skill's
//! container: only `http` and `https`, only addresses on the public internet
//! (never this machine, the home network or a link-local address, checked on
//! the address the name resolves to and again on every redirect), a size
//! limit and a time limit.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use reqwest::Url;
use reqwest::header::{ETAG, IF_MODIFIED_SINCE, IF_NONE_MATCH, LAST_MODIFIED, LOCATION};

const TIMEOUT: Duration = Duration::from_secs(20);
const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
const MAX_REDIRECTS: usize = 5;
const MAX_URL_CHARS: usize = 2000;
/// What core calls itself when it fetches. Nothing about the user or the instance.
const USER_AGENT: &str = "Selu/1.0 (personal assistant; looks at pages its user asked it to watch)";

/// Why an address could not be fetched. Each maps to a plain sentence where
/// the user sees it; none carries the server's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FetchError {
    /// Not an `http(s)` address, or not readable as one.
    BadAddress,
    /// The address is on this machine or a private network.
    NotPublic,
    /// No answer, a failing status, or too many redirects.
    Unreachable,
    /// More than core is willing to read.
    TooLarge,
}

/// What the server said last time, so it can answer "nothing changed".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Validators {
    pub etag: Option<String>,
    pub modified: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fetched {
    /// The server says nothing changed since the validators were issued.
    Unchanged,
    Body {
        /// Where the content was finally read from, after redirects.
        url: String,
        text: String,
        content_type: String,
        validators: Validators,
    },
}

/// Read an address the way it is stored and compared: trimmed, `http(s)`
/// only, no credentials in it, no fragment.
pub fn normalise(raw: &str) -> Result<Url, FetchError> {
    let raw = raw.trim();
    if raw.is_empty() || raw.chars().count() > MAX_URL_CHARS {
        return Err(FetchError::BadAddress);
    }
    // People type addresses without the scheme.
    let with_scheme = if raw.contains("://") {
        raw.to_string()
    } else {
        format!("https://{raw}")
    };
    let mut url = Url::parse(&with_scheme).map_err(|_| FetchError::BadAddress)?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(FetchError::BadAddress);
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(FetchError::BadAddress);
    }
    url.set_fragment(None);
    Ok(url)
}

/// Whether an address is on the public internet. Everything else — this
/// machine, private and carrier-grade ranges, link-local, multicast — is
/// refused.
pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => is_public_v4(ip),
        IpAddr::V6(ip) => match ip.to_ipv4_mapped() {
            Some(mapped) => is_public_v4(mapped),
            None => is_public_v6(ip),
        },
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_documentation()
        || a == 0
        // Carrier-grade NAT, also used by overlay networks between a
        // person's own machines.
        || (a == 100 && (64..128).contains(&b))
        // Protocol assignments and benchmarking.
        || (a == 192 && b == 0 && c == 0)
        || (a == 198 && (18..20).contains(&b))
        || a >= 240)
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    let first = ip.segments()[0];
    !(ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        // Unique local and link-local.
        || (first & 0xfe00) == 0xfc00
        || (first & 0xffc0) == 0xfe80
        // Documentation.
        || (first == 0x2001 && ip.segments()[1] == 0x0db8))
}

/// Tests only: local addresses a test's own stand-in server listens on.
#[cfg(test)]
static TEST_SERVERS: std::sync::Mutex<Vec<SocketAddr>> = std::sync::Mutex::new(Vec::new());

/// Tests only: let fetches reach a stand-in server on this machine.
#[cfg(test)]
pub fn allow_test_server(address: SocketAddr) {
    TEST_SERVERS.lock().expect("test servers").push(address);
}

fn allowed(address: &SocketAddr) -> bool {
    #[cfg(test)]
    if TEST_SERVERS
        .lock()
        .is_ok_and(|servers| servers.contains(address))
    {
        return true;
    }
    is_public(address.ip())
}

/// The address a host resolves to, if every address it resolves to may be
/// fetched. The connection is then made to exactly that address, so a name
/// cannot answer with one address for the check and another for the fetch.
async fn resolve(url: &Url) -> Result<(String, SocketAddr), FetchError> {
    let host = url.host_str().ok_or(FetchError::BadAddress)?.to_string();
    let port = url.port_or_known_default().ok_or(FetchError::BadAddress)?;
    let lookup_name = host.trim_start_matches('[').trim_end_matches(']');
    let addresses: Vec<SocketAddr> = tokio::net::lookup_host((lookup_name, port))
        .await
        .map_err(|_| FetchError::Unreachable)?
        .collect();
    let first = *addresses.first().ok_or(FetchError::Unreachable)?;
    if !addresses.iter().all(allowed) {
        return Err(FetchError::NotPublic);
    }
    Ok((host, first))
}

/// Fetch an address under core's policy. `validators` are what the server
/// said last time; with them it may answer [`Fetched::Unchanged`].
pub async fn get(address: &str, validators: &Validators) -> Result<Fetched, FetchError> {
    let mut url = normalise(address)?;
    for _ in 0..=MAX_REDIRECTS {
        let (host, resolved) = resolve(&url).await?;
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .resolve(&host, resolved)
            .timeout(TIMEOUT)
            .user_agent(USER_AGENT)
            .build()
            .map_err(|_| FetchError::Unreachable)?;
        let mut request = client.get(url.clone()).header(
            reqwest::header::ACCEPT,
            "text/html, application/xhtml+xml, application/atom+xml, application/rss+xml, application/xml;q=0.9, text/plain;q=0.8, */*;q=0.5",
        );
        if let Some(etag) = &validators.etag {
            request = request.header(IF_NONE_MATCH, etag);
        }
        if let Some(modified) = &validators.modified {
            request = request.header(IF_MODIFIED_SINCE, modified);
        }
        let mut response = request.send().await.map_err(|_| FetchError::Unreachable)?;
        let status = response.status();
        if status == reqwest::StatusCode::NOT_MODIFIED {
            return Ok(Fetched::Unchanged);
        }
        if status.is_redirection() {
            let next = response
                .headers()
                .get(LOCATION)
                .and_then(|value| value.to_str().ok())
                .and_then(|location| url.join(location).ok())
                .ok_or(FetchError::Unreachable)?;
            // Every hop is checked like the first address.
            url = normalise(next.as_str())?;
            continue;
        }
        if !status.is_success() {
            return Err(FetchError::Unreachable);
        }
        let header = |name| {
            response
                .headers()
                .get(name)
                .and_then(|value: &reqwest::header::HeaderValue| value.to_str().ok())
                .map(|value| value.chars().take(300).collect::<String>())
        };
        let found = Validators {
            etag: header(ETAG),
            modified: header(LAST_MODIFIED),
        };
        let content_type = header(reqwest::header::CONTENT_TYPE).unwrap_or_default();
        if response
            .content_length()
            .is_some_and(|length| length > MAX_BODY_BYTES as u64)
        {
            return Err(FetchError::TooLarge);
        }
        let mut body: Vec<u8> = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| FetchError::Unreachable)?
        {
            if body.len() + chunk.len() > MAX_BODY_BYTES {
                return Err(FetchError::TooLarge);
            }
            body.extend_from_slice(&chunk);
        }
        return Ok(Fetched::Body {
            url: url.to_string(),
            text: String::from_utf8_lossy(&body).into_owned(),
            content_type,
            validators: found,
        });
    }
    Err(FetchError::Unreachable)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::sync::Mutex;

    /// What the stand-in answers for one path.
    #[derive(Debug, Clone, Default)]
    pub struct Page {
        pub status: u16,
        pub content_type: String,
        pub body: String,
        pub etag: Option<String>,
        pub location: Option<String>,
    }

    impl Page {
        pub fn html(body: &str) -> Self {
            Self {
                status: 200,
                content_type: "text/html; charset=utf-8".into(),
                body: body.to_string(),
                ..Self::default()
            }
        }

        pub fn xml(body: &str) -> Self {
            Self {
                content_type: "application/rss+xml".into(),
                ..Self::html(body)
            }
        }
    }

    /// A tiny web server on this machine that fetches are allowed to reach.
    #[derive(Clone)]
    pub struct StandInSite {
        pub base: String,
        pages: Arc<Mutex<HashMap<String, Page>>>,
        requests: Arc<Mutex<Vec<String>>>,
    }

    impl StandInSite {
        pub async fn start() -> Self {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind stand-in site");
            let address = listener.local_addr().expect("local address");
            allow_test_server(address);
            let site = Self {
                base: format!("http://{address}"),
                pages: Arc::default(),
                requests: Arc::default(),
            };
            let served = site.clone();
            tokio::spawn(async move {
                while let Ok((mut socket, _)) = listener.accept().await {
                    let served = served.clone();
                    tokio::spawn(async move {
                        let mut buffer = vec![0u8; 8192];
                        let mut read = 0;
                        while read < buffer.len() {
                            match socket.read(&mut buffer[read..]).await {
                                Ok(0) | Err(_) => break,
                                Ok(n) => read += n,
                            }
                            if buffer[..read].windows(4).any(|w| w == b"\r\n\r\n") {
                                break;
                            }
                        }
                        let head = String::from_utf8_lossy(&buffer[..read]).to_string();
                        let path = head.split_whitespace().nth(1).unwrap_or("/").to_string();
                        served.requests.lock().await.push(head.clone());
                        let page = served.pages.lock().await.get(&path).cloned();
                        let response = match page {
                            None => "HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n".to_string(),
                            Some(page) => {
                                let unchanged = page.etag.as_ref().is_some_and(|etag| {
                                    head.to_ascii_lowercase()
                                        .contains(&format!("if-none-match: {}", etag.to_ascii_lowercase()))
                                });
                                if unchanged {
                                    "HTTP/1.1 304 Not Modified\r\ncontent-length: 0\r\nconnection: close\r\n\r\n".to_string()
                                } else {
                                    let mut headers = format!(
                                        "HTTP/1.1 {} X\r\ncontent-type: {}\r\ncontent-length: {}\r\nconnection: close\r\n",
                                        page.status,
                                        page.content_type,
                                        page.body.len()
                                    );
                                    if let Some(etag) = &page.etag {
                                        headers.push_str(&format!("etag: {etag}\r\n"));
                                    }
                                    if let Some(location) = &page.location {
                                        headers.push_str(&format!("location: {location}\r\n"));
                                    }
                                    format!("{headers}\r\n{}", page.body)
                                }
                            }
                        };
                        let _ = socket.write_all(response.as_bytes()).await;
                        let _ = socket.shutdown().await;
                    });
                }
            });
            site
        }

        pub async fn serve(&self, path: &str, page: Page) {
            self.pages.lock().await.insert(path.to_string(), page);
        }

        pub fn url(&self, path: &str) -> String {
            format!("{}{path}", self.base)
        }

        /// The request heads received so far.
        pub async fn requests(&self) -> Vec<String> {
            self.requests.lock().await.clone()
        }
    }

    #[test]
    fn only_addresses_on_the_public_internet_are_fetched() {
        for refused in [
            "127.0.0.1",
            "10.1.2.3",
            "192.168.1.10",
            "172.16.0.1",
            "169.254.169.254",
            "100.64.0.7",
            "0.0.0.0",
            "224.0.0.1",
            "::1",
            "fe80::1",
            "fd00::1",
            "::ffff:192.168.1.1",
        ] {
            assert!(!is_public(refused.parse().unwrap()), "{refused}");
        }
        for fine in ["93.184.216.34", "1.1.1.1", "2606:4700:4700::1111"] {
            assert!(is_public(fine.parse().unwrap()), "{fine}");
        }
    }

    #[test]
    fn an_address_is_read_the_way_people_type_it() {
        assert_eq!(
            normalise(" example.org/news#top ").unwrap().as_str(),
            "https://example.org/news"
        );
        assert_eq!(
            normalise("http://example.org").unwrap().as_str(),
            "http://example.org/"
        );
        for bad in [
            "",
            "ftp://example.org/x",
            "file:///etc/passwd",
            "https://user:secret@example.org/",
            "javascript:alert(1)",
        ] {
            assert_eq!(normalise(bad), Err(FetchError::BadAddress), "{bad}");
        }
    }

    #[tokio::test]
    async fn this_machine_and_the_home_network_are_refused_also_behind_a_redirect() {
        // A server on this machine that the test did not allow.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let hidden = format!("http://{}/", listener.local_addr().unwrap());
        assert_eq!(
            get(&hidden, &Validators::default()).await,
            Err(FetchError::NotPublic)
        );
        assert_eq!(
            get("http://192.168.0.1/status", &Validators::default()).await,
            Err(FetchError::NotPublic)
        );
        assert_eq!(
            get("http://localhost:1/", &Validators::default()).await,
            Err(FetchError::NotPublic)
        );

        let site = StandInSite::start().await;
        site.serve(
            "/away",
            Page {
                status: 302,
                location: Some(hidden.clone()),
                ..Page::default()
            },
        )
        .await;
        assert_eq!(
            get(&site.url("/away"), &Validators::default()).await,
            Err(FetchError::NotPublic)
        );
    }

    #[tokio::test]
    async fn a_page_is_fetched_redirects_followed_and_unchanged_noticed() {
        let site = StandInSite::start().await;
        site.serve(
            "/page",
            Page {
                etag: Some("\"v1\"".into()),
                ..Page::html("<p>Hello</p>")
            },
        )
        .await;
        site.serve(
            "/old",
            Page {
                status: 301,
                location: Some("/page".into()),
                ..Page::default()
            },
        )
        .await;
        let fetched = get(&site.url("/old"), &Validators::default())
            .await
            .unwrap();
        let Fetched::Body {
            url,
            text,
            validators,
            ..
        } = fetched
        else {
            panic!("expected a body");
        };
        assert_eq!(url, site.url("/page"));
        assert_eq!(text, "<p>Hello</p>");
        assert_eq!(validators.etag.as_deref(), Some("\"v1\""));
        assert_eq!(
            get(&site.url("/page"), &validators).await,
            Ok(Fetched::Unchanged)
        );
        assert_eq!(
            get(&site.url("/missing"), &Validators::default()).await,
            Err(FetchError::Unreachable)
        );
        // Nothing about the user or the instance is sent along.
        let head = site.requests().await.join("\n").to_ascii_lowercase();
        assert!(head.contains("user-agent: selu/1.0"));
        assert!(!head.contains("cookie:") && !head.contains("authorization:"));
    }
}
