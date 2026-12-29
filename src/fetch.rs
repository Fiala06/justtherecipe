//! Downloads pages from the public internet, and only from there.
//!
//! The app runs on a home network, so a pasted link must never reach the
//! router, the NAS or anything else behind it. Every hop is checked: the
//! address a name resolves to is vetted by the resolver the HTTP client itself
//! uses, so the address that was checked is the one that gets connected to.

use std::{
    fmt,
    net::{Ipv4Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use encoding_rs::{Encoding, UTF_8};
use reqwest::{
    Client, StatusCode,
    dns::{Addrs, Name, Resolve, Resolving},
    header::{ACCEPT, ACCEPT_LANGUAGE, CONTENT_TYPE, LOCATION},
    redirect::Policy,
};
use url::{Host, Url};

const HTML: &str = "text/html,application/xhtml+xml;q=0.9,*/*;q=0.5";
const IMAGE: &str = "image/avif,image/webp,image/jpeg,image/png,image/gif;q=0.9";
const MAX_BYTES: usize = 8 * 1024 * 1024;
const MAX_REDIRECTS: usize = 6;
const TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchError {
    BadLink,
    PrivateAddress,
    SiteRefused(u16),
    NotFound,
    SiteError(u16),
    NotAWebPage,
    TooLarge,
    TooManyRedirects,
    Timeout,
    Unreachable,
}

impl fmt::Display for FetchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadLink => write!(
                f,
                "That doesn’t look like a web link. Paste the full address of a recipe page."
            ),
            Self::PrivateAddress => write!(
                f,
                "That link doesn’t lead to a public website, so it was not opened."
            ),
            Self::SiteRefused(code) => write!(
                f,
                "The site refused to give this app the page (error {code}). Some sites block anything that isn’t a regular browser."
            ),
            Self::NotFound => write!(f, "The site says that page doesn’t exist."),
            Self::SiteError(code) => write!(f, "The site answered with an error ({code})."),
            Self::NotAWebPage => write!(f, "That link is a file, not a web page."),
            Self::TooLarge => write!(f, "That page is too large to read."),
            Self::TooManyRedirects => write!(f, "That link redirects too many times."),
            Self::Timeout => write!(f, "The site took too long to answer."),
            Self::Unreachable => write!(f, "The site couldn’t be reached. Check the link."),
        }
    }
}

impl std::error::Error for FetchError {}

/// Whether an address is on the public internet.
pub fn is_public(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !matches!(
        (a, b, c),
        (0 | 10 | 127, _, _)            // this host, private, loopback
            | (100, 64..=127, _)        // carrier NAT, also Tailscale
            | (169, 254, _)             // link local
            | (172, 16..=31, _)         // private, also Docker's networks
            | (192, 168, _)             // private
            | (192, 0, 0 | 2)           // protocol assignments, documentation
            | (192, 88, 99)             // 6to4 relays
            | (198, 18..=19, _)         // benchmarking
            | (198, 51, 100)            // documentation
            | (203, 0, 113)             // documentation
            | (224..=255, _, _) // multicast, reserved, broadcast
    )
}

/// Which addresses and ports may be connected to. Tests swap this to reach a
/// local server; the app always uses [`Rules::public_web`].
#[derive(Clone, Copy)]
struct Rules {
    address: fn(Ipv4Addr) -> bool,
    port: fn(u16) -> bool,
}

impl Rules {
    fn public_web() -> Self {
        Self {
            address: is_public,
            port: |port| matches!(port, 80 | 443),
        }
    }

    fn check(&self, url: &Url) -> Result<(), FetchError> {
        if !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err(FetchError::BadLink);
        }
        if !(self.port)(url.port_or_known_default().unwrap_or(0)) {
            return Err(FetchError::PrivateAddress);
        }
        match url.host() {
            // Literal addresses never go through the resolver.
            Some(Host::Ipv4(ip)) if (self.address)(ip) => Ok(()),
            Some(Host::Ipv4(_)) | Some(Host::Ipv6(_)) => Err(FetchError::PrivateAddress),
            Some(Host::Domain(_)) => Ok(()),
            None => Err(FetchError::BadLink),
        }
    }
}

#[derive(Debug)]
struct OnlyPrivateAddresses;

impl fmt::Display for OnlyPrivateAddresses {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "name has no public address")
    }
}

impl std::error::Error for OnlyPrivateAddresses {}

/// Resolves names to permitted IPv4 addresses. IPv6 is left out on purpose:
/// devices at home often have IPv6 addresses that look public.
struct VettingResolver(Rules);

impl Resolve for VettingResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let allowed = self.0.address;
        Box::pin(async move {
            let found: Vec<SocketAddr> =
                tokio::net::lookup_host((name.as_str(), 0)).await?.collect();
            let vetted: Vec<SocketAddr> = found
                .into_iter()
                .filter(|addr| matches!(addr, SocketAddr::V4(v4) if allowed(*v4.ip())))
                .collect();
            if vetted.is_empty() {
                return Err(OnlyPrivateAddresses.into());
            }
            Ok(Box::new(vetted.into_iter()) as Addrs)
        })
    }
}

#[derive(Clone)]
pub struct Fetcher {
    client: Client,
    rules: Rules,
}

impl Fetcher {
    pub fn new(user_agent: &str) -> reqwest::Result<Self> {
        Self::with_rules(user_agent, Rules::public_web())
    }

    fn with_rules(user_agent: &str, rules: Rules) -> reqwest::Result<Self> {
        let client = Client::builder()
            .user_agent(user_agent)
            // A proxy would resolve names itself and skip the vetting.
            .no_proxy()
            // Redirects are followed below, where each hop is checked.
            .redirect(Policy::none())
            .dns_resolver(Arc::new(VettingResolver(rules)))
            .connect_timeout(Duration::from_secs(8))
            .build()?;
        Ok(Self { client, rules })
    }

    /// Returns the page's HTML and the address it was finally served from.
    pub async fn page(&self, url: Url) -> Result<(String, Url), FetchError> {
        let work = async {
            let (response, url) = self.follow(url, HTML).await?;
            Ok((read_html(response).await?, url))
        };
        tokio::time::timeout(TIMEOUT, work)
            .await
            .unwrap_or(Err(FetchError::Timeout))
    }

    /// Returns a picture's bytes. The caller checks what kind it is.
    pub async fn image(&self, url: Url) -> Result<Vec<u8>, FetchError> {
        let work = async { read_body(self.follow(url, IMAGE).await?.0).await };
        tokio::time::timeout(TIMEOUT, work)
            .await
            .unwrap_or(Err(FetchError::Timeout))
    }

    async fn follow(
        &self,
        mut url: Url,
        accept: &'static str,
    ) -> Result<(reqwest::Response, Url), FetchError> {
        for _ in 0..=MAX_REDIRECTS {
            self.rules.check(&url)?;
            let response = self
                .client
                .get(url.clone())
                .header(ACCEPT, accept)
                .header(ACCEPT_LANGUAGE, "en-US,en;q=0.8")
                .send()
                .await
                .map_err(connection_error)?;

            let status = response.status();
            if status.is_redirection() {
                let target = response
                    .headers()
                    .get(LOCATION)
                    .and_then(|value| value.to_str().ok())
                    .ok_or(FetchError::SiteError(status.as_u16()))?;
                url = url.join(target).map_err(|_| FetchError::BadLink)?;
                continue;
            }
            match status {
                s if s.is_success() => {}
                StatusCode::NOT_FOUND | StatusCode::GONE => return Err(FetchError::NotFound),
                StatusCode::UNAUTHORIZED
                | StatusCode::PAYMENT_REQUIRED
                | StatusCode::FORBIDDEN
                | StatusCode::NOT_ACCEPTABLE
                | StatusCode::TOO_MANY_REQUESTS => {
                    return Err(FetchError::SiteRefused(status.as_u16()));
                }
                s => return Err(FetchError::SiteError(s.as_u16())),
            }
            return Ok((response, url));
        }
        Err(FetchError::TooManyRedirects)
    }
}

async fn read_html(response: reqwest::Response) -> Result<String, FetchError> {
    let content_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("text/html")
        .to_ascii_lowercase();
    if !content_type.contains("html") && !content_type.starts_with("text/plain") {
        return Err(FetchError::NotAWebPage);
    }
    let body = read_body(response).await?;
    let head = String::from_utf8_lossy(&body[..body.len().min(2048)]).to_ascii_lowercase();
    let encoding = charset(&content_type)
        .or_else(|| charset(&head))
        .unwrap_or(UTF_8);
    Ok(encoding.decode(&body).0.into_owned())
}

async fn read_body(mut response: reqwest::Response) -> Result<Vec<u8>, FetchError> {
    // Counted after decompression, so a small compressed bomb stops here too.
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(connection_error)? {
        if body.len() + chunk.len() > MAX_BYTES {
            return Err(FetchError::TooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn charset(text: &str) -> Option<&'static Encoding> {
    let (_, rest) = text.split_once("charset=")?;
    let label: String = rest
        .trim_start_matches(['"', '\''])
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .collect();
    Encoding::for_label(label.as_bytes())
}

fn connection_error(error: reqwest::Error) -> FetchError {
    let mut cause: Option<&(dyn std::error::Error + 'static)> = Some(&error);
    while let Some(current) = cause {
        if current.is::<OnlyPrivateAddresses>() {
            return FetchError::PrivateAddress;
        }
        cause = current.source();
    }
    if error.is_timeout() {
        FetchError::Timeout
    } else {
        FetchError::Unreachable
    }
}

/// Finds the link in whatever was pasted. Share buttons often add text around
/// it, and people often leave out the `https://`.
pub fn link_from(pasted: &str) -> Result<Url, FetchError> {
    let mut words = pasted.split_whitespace();
    let word = pasted
        .split_whitespace()
        .find(|word| {
            let word = word.to_ascii_lowercase();
            word.starts_with("http://") || word.starts_with("https://")
        })
        .or_else(|| words.next().filter(|_| words.next().is_none()))
        .ok_or(FetchError::BadLink)?;
    let url = if word.contains("://") {
        Url::parse(word)
    } else {
        Url::parse(&format!("https://{word}"))
    }
    .map_err(|_| FetchError::BadLink)?;
    let has_real_host = match url.host() {
        Some(Host::Domain(name)) => name.contains('.') || name == "localhost",
        Some(_) => true,
        None => false,
    };
    if !matches!(url.scheme(), "http" | "https") || !has_real_host {
        return Err(FetchError::BadLink);
    }
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, http::header, response::Redirect, routing::get};

    #[test]
    fn home_and_reserved_addresses_are_not_public() {
        for ip in [
            "0.0.0.0",
            "10.0.0.5",
            "100.64.0.1",
            "100.127.255.255",
            "127.0.0.1",
            "169.254.169.254",
            "172.16.0.1",
            "172.17.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "192.0.2.1",
            "198.18.0.1",
            "224.0.0.251",
            "255.255.255.255",
        ] {
            assert!(!is_public(ip.parse().unwrap()), "{ip}");
        }
        for ip in [
            "1.1.1.1",
            "8.8.8.8",
            "100.63.0.1",
            "100.128.0.1",
            "172.15.0.1",
            "172.32.0.1",
            "192.167.1.1",
        ] {
            assert!(is_public(ip.parse().unwrap()), "{ip}");
        }
    }

    #[tokio::test]
    async fn links_into_the_home_network_are_refused() {
        let fetcher = Fetcher::new("test").unwrap();
        for link in [
            "http://192.168.1.1/",
            "http://127.0.0.1:8080/",
            "http://localhost/",
            "http://2130706433/", // 127.0.0.1 as one number
            "http://0x7f.1/",     // 127.0.0.1 in hex
            "http://[::1]/",
            "http://[::ffff:192.168.1.1]/",
            "http://1.1.1.1:8443/", // only regular web ports
        ] {
            let result = fetcher.page(Url::parse(link).unwrap()).await;
            assert_eq!(result.unwrap_err(), FetchError::PrivateAddress, "{link}");
        }
        for link in ["file:///etc/passwd", "http://user:pass@example.com/"] {
            let result = fetcher.page(Url::parse(link).unwrap()).await;
            assert_eq!(result.unwrap_err(), FetchError::BadLink, "{link}");
        }
    }

    /// A stand-in website on this machine, and a fetcher allowed to reach it
    /// at 127.0.0.1 and nowhere else.
    async fn local_site() -> (Fetcher, String) {
        let app = Router::new()
            .route(
                "/page",
                get(|| async { ([(header::CONTENT_TYPE, "text/html")], "<p>caf\u{e9}") }),
            )
            .route(
                "/latin1",
                get(|| async {
                    (
                        [(header::CONTENT_TYPE, "text/html; charset=iso-8859-1")],
                        b"<p>caf\xe9".to_vec(),
                    )
                }),
            )
            .route("/moved", get(|| async { Redirect::temporary("/page") }))
            .route("/loop", get(|| async { Redirect::temporary("/loop") }))
            .route(
                "/to-router",
                get(|| async { Redirect::temporary("http://192.168.1.1/") }),
            )
            .route(
                "/to-other-loopback",
                get(|| async { Redirect::temporary("http://127.0.0.2/") }),
            )
            .route(
                "/to-file",
                get(|| async { Redirect::temporary("file:///etc/passwd") }),
            )
            .route(
                "/pdf",
                get(|| async { ([(header::CONTENT_TYPE, "application/pdf")], "%PDF") }),
            )
            .route("/forbidden", get(|| async { StatusCode::FORBIDDEN }))
            .route(
                "/huge",
                get(|| async {
                    (
                        [(header::CONTENT_TYPE, "text/html")],
                        vec![b'a'; MAX_BYTES + 1],
                    )
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await });
        let rules = Rules {
            address: |ip| ip == Ipv4Addr::LOCALHOST,
            port: |_| true,
        };
        (
            Fetcher::with_rules("test", rules).unwrap(),
            format!("http://localhost:{port}"),
        )
    }

    #[tokio::test]
    async fn pages_are_read_and_redirects_are_checked() {
        let (fetcher, site) = local_site().await;
        let fetch = |path: &str| fetcher.page(Url::parse(&format!("{site}{path}")).unwrap());

        assert_eq!(fetch("/page").await.unwrap().0, "<p>café");
        assert_eq!(fetch("/latin1").await.unwrap().0, "<p>café");
        let (html, url) = fetch("/moved").await.unwrap();
        assert_eq!((html.as_str(), url.path()), ("<p>café", "/page"));

        assert_eq!(
            fetch("/to-router").await.unwrap_err(),
            FetchError::PrivateAddress
        );
        assert_eq!(
            fetch("/to-other-loopback").await.unwrap_err(),
            FetchError::PrivateAddress
        );
        assert_eq!(fetch("/to-file").await.unwrap_err(), FetchError::BadLink);
        assert_eq!(
            fetch("/loop").await.unwrap_err(),
            FetchError::TooManyRedirects
        );
        assert_eq!(fetch("/pdf").await.unwrap_err(), FetchError::NotAWebPage);
        assert_eq!(
            fetch("/forbidden").await.unwrap_err(),
            FetchError::SiteRefused(403)
        );
        assert_eq!(fetch("/huge").await.unwrap_err(), FetchError::TooLarge);
        assert_eq!(fetch("/missing").await.unwrap_err(), FetchError::NotFound);
    }

    #[test]
    fn links_are_found_in_pasted_text() {
        let link = |text: &str| link_from(text).map(String::from);
        assert_eq!(
            link(" https://example.com/pie ").unwrap(),
            "https://example.com/pie"
        );
        assert_eq!(link("example.com/pie").unwrap(), "https://example.com/pie");
        assert_eq!(
            link("Try this! https://example.com/pie yum").unwrap(),
            "https://example.com/pie"
        );
        for bad in [
            "",
            "apple pie",
            "pie",
            "ftp://example.com/pie",
            "javascript:alert(1)",
        ] {
            assert_eq!(link(bad).unwrap_err(), FetchError::BadLink, "{bad}");
        }
    }
}
