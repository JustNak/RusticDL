use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, ACCEPT_LANGUAGE, USER_AGENT};
use reqwest::redirect::Policy;
use reqwest::Client;
use std::sync::OnceLock;
use std::time::Duration;

use super::job::{download_error, DownloadError, FailureCategory};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const READ_TIMEOUT: Duration = Duration::from_secs(180);
const HTTP2_STREAM_WINDOW: u32 = 8 * 1024 * 1024;
const HTTP2_CONN_WINDOW: u32 = 32 * 1024 * 1024;
const HTTP2_MAX_FRAME_SIZE: u32 = 256 * 1024;
const HTTP3_STREAM_WINDOW: u64 = 8 * 1024 * 1024;
const HTTP3_CONN_WINDOW: u64 = 32 * 1024 * 1024;
const POOL_MAX_IDLE_PER_HOST: usize = 64;
const CLIENT_SLOTS: usize = 16;

pub const BROWSER_USER_AGENT: &str = concat!(
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) ",
    "AppleWebKit/537.36 (KHTML, like Gecko) ",
    "Chrome/131.0.0.0 Safari/537.36"
);

static CLIENT: OnceLock<Client> = OnceLock::new();
static SLOT_CLIENTS: [OnceLock<Client>; CLIENT_SLOTS] = [const { OnceLock::new() }; CLIENT_SLOTS];

fn build_download_client() -> Result<Client, DownloadError> {
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(BROWSER_USER_AGENT));
    headers.insert(ACCEPT, HeaderValue::from_static("*/*"));
    headers.insert(ACCEPT_LANGUAGE, HeaderValue::from_static("en-US,en;q=0.9"));

    // Do NOT call http3_prior_knowledge() — that forces H3-only and breaks
    // hosts that only speak TCP HTTP/1.1 or HTTP/2.
    // Explicit large HTTP/2 and HTTP/3 receive windows avoid slow-start flow
    // control caps on high-BDP links (http2_adaptive_window overrides explicit
    // initial windows starting from 64 KiB, so we configure them directly).
    Client::builder()
        .default_headers(headers)
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(READ_TIMEOUT)
        .pool_idle_timeout(Some(Duration::from_secs(120)))
        .pool_max_idle_per_host(POOL_MAX_IDLE_PER_HOST)
        .tcp_keepalive(Some(Duration::from_secs(15)))
        .tcp_keepalive_interval(Some(Duration::from_secs(5)))
        .tcp_keepalive_retries(Some(3))
        .tcp_nodelay(true)
        .http2_initial_stream_window_size(Some(HTTP2_STREAM_WINDOW))
        .http2_initial_connection_window_size(Some(HTTP2_CONN_WINDOW))
        .http2_max_frame_size(Some(HTTP2_MAX_FRAME_SIZE))
        .http2_keep_alive_interval(Some(Duration::from_secs(20)))
        .http2_keep_alive_timeout(Duration::from_secs(10))
        .http2_keep_alive_while_idle(true)
        .http3_stream_receive_window(HTTP3_STREAM_WINDOW)
        .http3_conn_receive_window(HTTP3_CONN_WINDOW)
        .http3_max_idle_timeout(Duration::from_secs(30))
        .http3_congestion_bbr()
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .redirect(Policy::none())
        .user_agent(BROWSER_USER_AGENT)
        .build()
        .map_err(|error| {
            download_error(
                FailureCategory::Internal,
                format!("Could not create download client: {error}"),
                false,
            )
        })
}

pub fn download_client() -> Result<Client, DownloadError> {
    if let Some(client) = CLIENT.get() {
        return Ok(client.clone());
    }

    let client = build_download_client()?;
    let _ = CLIENT.set(client);
    CLIENT.get().cloned().ok_or_else(|| {
        download_error(
            FailureCategory::Internal,
            "Could not initialize shared download client.".into(),
            false,
        )
    })
}

/// Independent client pool slot for multi-segment workers.
///
/// Sharing a single `reqwest::Client` multiplexes all HTTP/2 segment GETs onto
/// one TCP connection, subjecting every segment to a single TCP congestion
/// window and head-of-line blocking. Distinct lazily-initialized client slots
/// give parallel segments independent TCP/TLS/QUIC connections while still
/// reusing warm keep-alive sockets across steals and subsequent downloads.
pub fn download_client_for_slot(slot: usize) -> Result<Client, DownloadError> {
    let idx = slot % CLIENT_SLOTS;
    if idx == 0 {
        return download_client();
    }
    let cell = &SLOT_CLIENTS[idx];
    if let Some(client) = cell.get() {
        return Ok(client.clone());
    }
    let client = build_download_client()?;
    let _ = cell.set(client);
    cell.get().cloned().ok_or_else(|| {
        download_error(
            FailureCategory::Internal,
            "Could not initialize download client slot.".into(),
            false,
        )
    })
}

pub fn referer_for_url(raw_url: &str) -> Option<String> {
    let parsed = url::Url::parse(raw_url).ok()?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return None;
    }
    let host = parsed.host_str()?;
    let port = match (parsed.scheme(), parsed.port()) {
        ("https", Some(443)) | ("http", Some(80)) | (_, None) => String::new(),
        (_, Some(port)) => format!(":{port}"),
    };
    Some(format!("{}://{host}{port}/", parsed.scheme()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn referer_strips_path_and_query() {
        assert_eq!(
            referer_for_url("https://ts.bzzhr.to/d/abc?v=token").as_deref(),
            Some("https://ts.bzzhr.to/")
        );
        assert_eq!(
            referer_for_url("http://example.com:8080/file.bin").as_deref(),
            Some("http://example.com:8080/")
        );
    }

    #[test]
    fn client_slots_initialize_and_wrap() {
        assert!(download_client_for_slot(0).is_ok());
        assert!(download_client_for_slot(1).is_ok());
        assert!(download_client_for_slot(CLIENT_SLOTS).is_ok());
        assert!(download_client_for_slot(CLIENT_SLOTS + 3).is_ok());
    }
}
