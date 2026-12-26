use std::{
    io::{self, Read, Write},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use sha2::Digest;
use ureq::http::{HeaderMap, Response, StatusCode, header};
use url::Url;

use crate::{
    error::{Error, Result},
    hash::Sha256,
};

const MAX_REDIRECTS: usize = 10;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const STALL_TIMEOUT: Duration = Duration::from_secs(30);
const CHUNK: usize = 256 * 1024;

#[derive(Clone)]
pub struct HttpClient {
    agent: ureq::Agent,
    allow_loopback_http: bool,
}

pub struct Download {
    pub host: String,
    pub length: Option<u64>,
    pub etag: Option<String>,
    pub is_web_page: bool,
    body: ureq::Body,
}

impl Default for HttpClient {
    fn default() -> Self {
        Self::build(false)
    }
}

impl HttpClient {
    /// Lets tests use a local server without TLS. Every other plain HTTP address stays rejected.
    #[doc(hidden)]
    pub fn for_local_server() -> Self {
        Self::build(true)
    }

    fn build(allow_loopback_http: bool) -> Self {
        let config = ureq::Agent::config_builder()
            .user_agent(concat!("usb-toolkit/", env!("CARGO_PKG_VERSION")))
            .http_status_as_error(false)
            .max_redirects(0)
            .max_redirects_will_error(false)
            .timeout_resolve(Some(CONNECT_TIMEOUT))
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .timeout_recv_response(Some(STALL_TIMEOUT))
            .timeout_per_read(Some(STALL_TIMEOUT))
            .build();
        Self { agent: config.into(), allow_loopback_http }
    }

    pub fn get(&self, url: &Url) -> Result<Download> {
        self.request(url, None)?
            .ok_or_else(|| Error::HttpStatus { host: host_of(url), status: 304 })
    }

    pub fn get_if_changed(&self, url: &Url, etag: Option<&str>) -> Result<Option<Download>> {
        self.request(url, etag)
    }

    pub fn get_bytes(&self, url: &Url, limit: u64) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        self.get(url)?.save(&mut bytes, limit, &AtomicBool::new(false), &mut |_| {})?;
        Ok(bytes)
    }

    pub fn get_text(&self, url: &Url, limit: u64) -> Result<String> {
        String::from_utf8(self.get_bytes(url, limit)?).map_err(|_| Error::Network {
            host: host_of(url),
            detail: "unreadable response".into(),
        })
    }

    fn request(&self, url: &Url, etag: Option<&str>) -> Result<Option<Download>> {
        let mut url = url.clone();
        for _ in 0..=MAX_REDIRECTS {
            self.check_scheme(&url)?;
            let response = self.send(&url, etag)?;
            let status = response.status();
            if status == StatusCode::NOT_MODIFIED && etag.is_some() {
                return Ok(None);
            }
            if status.is_success() {
                return Ok(Some(Download::new(host_of(&url), response)));
            }
            match location(response.headers()) {
                Some(target) if status.is_redirection() => {
                    url = self.redirect_target(&url, &target)?;
                }
                _ => {
                    let host = host_of(&url);
                    let is_refused = matches!(status.as_u16(), 403 | 429);
                    return Err(match retry_time(response.headers()).filter(|_| is_refused) {
                        Some(retry_at) => Error::RateLimited { host, retry_at },
                        None => Error::HttpStatus { host, status: status.as_u16() },
                    });
                }
            }
        }
        Err(Error::Network { host: host_of(&url), detail: "too many redirects".into() })
    }

    fn send(&self, url: &Url, etag: Option<&str>) -> Result<Response<ureq::Body>> {
        let mut request = self.agent.get(url.as_str());
        if let Some(etag) = etag {
            request = request.header(header::IF_NONE_MATCH, etag);
        }
        request
            .call()
            .map_err(|error| Error::Network { host: host_of(url), detail: error.to_string() })
    }

    /// Some vendors redirect to plain HTTP although the same address works over HTTPS.
    fn redirect_target(&self, from: &Url, location: &str) -> Result<Url> {
        let mut target =
            from.join(location).map_err(|_| Error::InsecureUrl(location.to_owned()))?;
        if self.check_scheme(&target).is_err() && target.scheme() == "http" {
            target.set_scheme("https").map_err(|()| Error::InsecureUrl(location.to_owned()))?;
        }
        Ok(target)
    }

    fn check_scheme(&self, url: &Url) -> Result<()> {
        let is_local_test = self.allow_loopback_http
            && url.scheme() == "http"
            && url.host_str() == Some("127.0.0.1");
        if url.scheme() == "https" || is_local_test {
            Ok(())
        } else {
            Err(Error::InsecureUrl(url.to_string()))
        }
    }
}

impl Download {
    fn new(host: String, response: Response<ureq::Body>) -> Self {
        let headers = response.headers();
        let text = |name| headers.get(name)?.to_str().ok().map(str::to_owned);
        let length = text(header::CONTENT_LENGTH).and_then(|value| value.parse().ok());
        let is_web_page =
            text(header::CONTENT_TYPE).is_some_and(|kind| kind.starts_with("text/html"));
        let etag = text(header::ETAG);
        Self { host, length, etag, is_web_page, body: response.into_body() }
    }

    pub fn save(
        self,
        target: &mut impl Write,
        limit: u64,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(u64),
    ) -> Result<Sha256> {
        let Self { host, length, body, .. } = self;
        if length.is_some_and(|length| length > limit) {
            return Err(Error::ResponseTooLarge { host });
        }
        let mut reader = body.into_reader();
        let mut hasher = sha2::Sha256::new();
        let mut buffer = vec![0; CHUNK];
        let mut received = 0;
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            let count = match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return Err(Error::IncompleteDownload { host }),
            };
            received += count as u64;
            if received > limit {
                return Err(Error::ResponseTooLarge { host });
            }
            hasher.update(&buffer[..count]);
            target.write_all(&buffer[..count]).map_err(Error::LocalIo)?;
            progress(received);
        }
        if length.is_some_and(|length| length != received) {
            return Err(Error::IncompleteDownload { host });
        }
        Ok(Sha256::from(<[u8; 32]>::from(hasher.finalize())))
    }
}

/// When a server that limits the number of queries accepts them again.
fn retry_time(headers: &HeaderMap) -> Option<SystemTime> {
    let number = |name| headers.get(name)?.to_str().ok()?.trim().parse::<u64>().ok();
    if let Some(wait) = number("retry-after") {
        return SystemTime::now().checked_add(Duration::from_secs(wait));
    }
    let reset = number("x-ratelimit-reset").filter(|_| number("x-ratelimit-remaining") == Some(0));
    UNIX_EPOCH.checked_add(Duration::from_secs(reset?))
}

fn location(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(header::LOCATION)?;
    std::str::from_utf8(value.as_bytes()).ok().map(str::to_owned)
}

fn host_of(url: &Url) -> String {
    url.host_str().unwrap_or("the server").to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(text: &str) -> Url {
        text.parse().unwrap()
    }

    #[test]
    fn accepts_only_https() {
        let client = HttpClient::default();
        assert!(client.check_scheme(&url("https://example.com/a")).is_ok());
        for address in
            ["http://example.com/a", "http://127.0.0.1/a", "ftp://example.com/a", "file:///C:/a"]
        {
            assert!(matches!(client.get(&url(address)), Err(Error::InsecureUrl(_))), "{address}");
        }
    }

    #[test]
    fn redirects_never_leave_https() {
        let client = HttpClient::default();
        let from = url("https://example.com/files/a");
        let upgraded = client.redirect_target(&from, "http://cdn.example.com/a.exe").unwrap();
        assert_eq!(upgraded.as_str(), "https://cdn.example.com/a.exe");
        assert_eq!(
            client.redirect_target(&from, "b").unwrap().as_str(),
            "https://example.com/files/b"
        );
        let foreign = client.redirect_target(&from, "file:///C:/a.exe").unwrap();
        assert!(client.check_scheme(&foreign).is_err());
    }
}
