//! HTTP client for the Scrapfly API.
//!
//! Built on `reqwest` with `rustls`. Single shared [`reqwest::Client`]
//! re-used across every call.

use base64::Engine as _;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures_util::stream::{Stream, StreamExt};
use reqwest::header::{
    HeaderMap, HeaderName, HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE, LOCATION, USER_AGENT,
};
use reqwest::{Method, Response, Url};

use crate::config::crawler::CrawlerConfig;
use crate::config::crawler::{REFRESH_MAX_INTERVAL, REFRESH_MIN_INTERVAL};
use crate::config::extraction::ExtractionConfig;
use crate::config::scrape::ScrapeConfig;
use crate::config::screenshot::ScreenshotConfig;
use crate::enums::HttpMethod;
use crate::error::{from_response, parse_retry_after, without_key, ApiError, ScrapflyError};
use crate::monitoring::{
    CloudBrowserMonitoringOptions, MonitoringDataFormat, MonitoringMetricsOptions,
    MonitoringTargetMetricsOptions,
};
use crate::result::account::{AccountData, VerifyApiKeyResult};
use crate::result::classify::{ClassifyRequest, ClassifyResult};
use crate::result::crawler::{
    CrawlerArtifact, CrawlerArtifactType, CrawlerContents, CrawlerExtractResponse,
    CrawlerPromptAnswer, CrawlerPromptDone, CrawlerPromptEvent, CrawlerPromptSource,
    CrawlerRefreshEntry, CrawlerRefreshState, CrawlerSearchResponse, CrawlerStartResponse,
    CrawlerStatus, CrawlerUrls,
};
use crate::result::extraction::ExtractionResult;
use crate::result::scrape::{ResultData, ScrapeResult};
use crate::result::screenshot::{ScreenshotMetadata, ScreenshotResult};

const DEFAULT_HOST: &str = "https://api.scrapfly.io";
const DEFAULT_CLOUD_BROWSER_HOST: &str = "https://browser.scrapfly.io";
const SDK_USER_AGENT: &str = "Scrapfly-Rust-SDK";
const DEFAULT_RETRIES: usize = 3;
const DEFAULT_RETRY_DELAY: Duration = Duration::from_secs(1);
/// The Scrape API holds a request up to 155s and asks clients to read that
/// long; 160s leaves a margin, as the Python SDK does.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(160);
/// The client allows 180 seconds for a `/crawl/prompt` or `/crawl/extract`
/// request, including the response body. The API allows 150 seconds for
/// retrieval and generation together.
const CRAWL_PROMPT_STREAM_TIMEOUT: Duration = Duration::from_secs(180);
/// The shortest timeout an `extract` request is sent with.
const EXTRACTION_TIMEOUT: Duration = Duration::from_secs(165);
/// The shortest timeout a `crawl_artifact` request is sent with.
const CRAWL_ARTIFACT_TIMEOUT: Duration = Duration::from_secs(300);

/// Request-inspection callback. Fires right before `send()`.
///
/// Used by the integration harness to record the outgoing method/URL/headers
/// without wrapping the `reqwest::Client` in a middleware layer.
pub type OnRequest = Arc<dyn Fn(&Method, &Url, &HeaderMap) + Send + Sync>;

/// Scrapfly API client. Cheap to `Clone` (the inner `reqwest::Client` is
/// `Arc`'d so all clones share one connection pool).
#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    /// The timeout of the HTTP client the builder made; `None` for an injected one.
    timeout: Option<Duration>,
    key: String,
    host: String,
    cloud_browser_host: String,
    cloud_browser_basic_auth: bool,
    on_request: Option<OnRequest>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("host", &self.host)
            .field("cloud_browser_host", &self.cloud_browser_host)
            .finish()
    }
}

/// Builder for [`Client`].
#[derive(Default)]
pub struct ClientBuilder {
    api_key: Option<String>,
    host: Option<String>,
    cloud_browser_host: Option<String>,
    cloud_browser_basic_auth: bool,
    timeout: Option<Duration>,
    danger_accept_invalid_certs: bool,
    http_client: Option<reqwest::Client>,
    on_request: Option<OnRequest>,
}

impl ClientBuilder {
    /// Set the API key (required).
    pub fn api_key(mut self, key: impl Into<String>) -> Self {
        self.api_key = Some(key.into());
        self
    }
    /// Override the API host.
    pub fn host(mut self, host: impl Into<String>) -> Self {
        self.host = Some(host.into());
        self
    }
    /// Override the Cloud Browser host (`https://browser.scrapfly.io`).
    pub fn cloud_browser_host(mut self, host: impl Into<String>) -> Self {
        self.cloud_browser_host = Some(host.into());
        self
    }
    /// Send the API key of a Cloud Browser session in an `Authorization: Basic`
    /// header ([`Client::cloud_browser_headers`]) instead of the `api_key`
    /// query parameter of [`Client::cloud_browser_url`].
    pub fn cloud_browser_basic_auth(mut self, v: bool) -> Self {
        self.cloud_browser_basic_auth = v;
        self
    }
    /// Override the HTTP timeout (default 160s). `extract` waits at least 165s
    /// and `crawl_artifact` at least 300s, a longer timeout being kept;
    /// `crawls_prompt`, `crawls_prompt_answer` and `crawls_extract`, with their
    /// single-crawl forms, wait 180s.
    pub fn timeout(mut self, t: Duration) -> Self {
        self.timeout = Some(t);
        self
    }
    /// Accept invalid TLS certificates (tests / self-signed dev hosts).
    pub fn danger_accept_invalid_certs(mut self, v: bool) -> Self {
        self.danger_accept_invalid_certs = v;
        self
    }
    /// Inject a pre-built `reqwest::Client`. Bypasses the timeout /
    /// TLS-verify options: its own timeout applies to every call but
    /// `crawls_prompt`, `crawls_prompt_answer` and `crawls_extract`, with their
    /// single-crawl forms, which wait 180s. Build it with
    /// `redirect(Policy::none())`: a scrape returns the redirect of the
    /// scraped page, which is not to be followed, and follows by itself its
    /// host's own, from http to https. No other call follows a
    /// redirect either then. With a client that follows redirects, a charged
    /// call can be sent again when the address it was redirected to refuses the
    /// connection. The API key goes in the query of its requests, not in their
    /// `Authorization` header.
    pub fn http_client(mut self, client: reqwest::Client) -> Self {
        self.http_client = Some(client);
        self
    }
    /// Install a pre-send request callback (used by the integration runner
    /// to capture SDK-layer attribution without installing middleware).
    pub fn on_request(mut self, cb: OnRequest) -> Self {
        self.on_request = Some(cb);
        self
    }
    /// Build the client.
    pub fn build(self) -> Result<Client, ScrapflyError> {
        let key = self.api_key.ok_or(ScrapflyError::BadApiKey)?;
        if key.is_empty() {
            return Err(ScrapflyError::BadApiKey);
        }

        let (http, timeout) = if let Some(c) = self.http_client {
            (c, None)
        } else {
            let timeout = self.timeout.unwrap_or(DEFAULT_TIMEOUT);
            let mut builder = reqwest::Client::builder()
                .timeout(timeout)
                .user_agent(SDK_USER_AGENT)
                .referer(false)
                .redirect(redirect_policy());
            if self.danger_accept_invalid_certs {
                builder = builder.danger_accept_invalid_certs(true);
            }
            (builder.build().map_err(ScrapflyError::from)?, Some(timeout))
        };

        Ok(Client {
            http,
            timeout,
            key,
            host: self.host.unwrap_or_else(|| DEFAULT_HOST.to_string()),
            cloud_browser_host: self
                .cloud_browser_host
                .unwrap_or_else(|| DEFAULT_CLOUD_BROWSER_HOST.to_string()),
            cloud_browser_basic_auth: self.cloud_browser_basic_auth,
            on_request: self.on_request,
        })
    }
}

tokio::task_local! {
    /// Whether the request under way was answered with a redirect: it was sent, even if the next connection fails.
    static REDIRECTED: std::cell::Cell<bool>;
}

/// A scrape returns the redirect of the scraped page; any other call follows a redirect as `reqwest` does.
fn redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        // Set for `retry` alone: a request sent outside of it has no such value.
        let _ = REDIRECTED.try_with(|redirected| redirected.set(true));
        let scrape = attempt
            .previous()
            .first()
            .is_some_and(|url| url.path().ends_with("/scrape"));
        if scrape {
            attempt.stop()
        } else {
            reqwest::redirect::Policy::default().redirect(attempt)
        }
    })
}

/// The address a scrape is sent to again: the `location` of its host's own redirect, `asked`, an http address on the
/// standard port, with https and nothing else changed. None for the redirect of the scraped page, and for one that asks
/// for another method or no body.
fn https_upgrade(
    method: &Method,
    body: bool,
    status: u16,
    asked: &Url,
    location: &str,
) -> Option<Url> {
    let kept = match status {
        307 | 308 => true,
        301..=303 => !body && (method == Method::GET || method == Method::HEAD),
        _ => false,
    };
    if !kept || asked.scheme() != "http" || asked.port().is_some() {
        return None;
    }
    let mut https = asked.clone();
    https.set_scheme("https").ok()?;
    // The host answers without the user of the address, which the second request needs too.
    let mut address = https.clone();
    address.set_username("").ok()?;
    address.set_password(None).ok()?;
    (Url::parse(location).ok()? == address).then_some(https)
}

impl Client {
    /// Start a new [`ClientBuilder`].
    pub fn builder() -> ClientBuilder {
        ClientBuilder::default()
    }

    /// Return the configured API key.
    pub fn api_key(&self) -> &str {
        &self.key
    }

    /// Return the configured API host.
    pub fn host(&self) -> &str {
        &self.host
    }

    /// Return the configured Cloud Browser host.
    pub fn cloud_browser_host(&self) -> &str {
        &self.cloud_browser_host
    }

    /// Whether a Cloud Browser session sends the API key in an
    /// `Authorization: Basic` header instead of the URL.
    pub fn cloud_browser_basic_auth(&self) -> bool {
        self.cloud_browser_basic_auth
    }

    /// Crate-internal shim over `send_simple`, for `schedule.rs`.
    pub(crate) async fn send_simple_public(
        &self,
        method: Method,
        url: Url,
        headers: Option<HeaderMap>,
        body: Option<Vec<u8>>,
    ) -> Result<Response, ScrapflyError> {
        self.send_simple(method, url, headers, body).await
    }

    /// The URL of the static `path` under the API host, each of its segments added once, with the key, when no
    /// header holds it, then `query` in its query.
    pub(crate) fn build_url(
        &self,
        path: &str,
        query: &[(String, String)],
    ) -> Result<Url, ScrapflyError> {
        let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        self.path_url(&self.host, &segments, query)
    }

    /// The URL of `segments` under `base`, each one percent-encoded path segment, with the key, when no header holds it,
    /// then `query` in its query.
    pub(crate) fn path_url(
        &self,
        base: &str,
        segments: &[&str],
        query: &[(String, String)],
    ) -> Result<Url, ScrapflyError> {
        let mut u = Url::parse(base)
            .map_err(|e| ScrapflyError::Config(format!("invalid url {base}: {e}")))?;
        u.path_segments_mut()
            .map_err(|_| ScrapflyError::Config(format!("invalid url: {base}")))?
            .pop_if_empty()
            .extend(segments);
        Ok(self.with_key_and_query(u, query))
    }

    /// `id`, refused before any request when it is empty, `.` or `..`: an id no URL path segment can carry. The crawl
    /// calls whose uuid goes in their body refuse the same ids.
    pub(crate) fn path_id<'a>(name: &str, id: &'a str) -> Result<&'a str, ScrapflyError> {
        match id {
            "" => Err(ScrapflyError::Config(format!("{name} is required"))),
            "." | ".." => Err(ScrapflyError::Config(format!("{name} {id:?} is not an id"))),
            _ => Ok(id),
        }
    }

    /// The URL of the crawl `uuid` then `tail` under the API host, with the key, when no header holds it, then `query` in
    /// its query.
    fn crawl_url(
        &self,
        uuid: &str,
        tail: &[&str],
        query: &[(String, String)],
    ) -> Result<Url, ScrapflyError> {
        let mut segments = vec!["crawl", Self::path_id("uuid", uuid)?];
        segments.extend_from_slice(tail);
        self.path_url(&self.host, &segments, query)
    }

    /// The key as the `Authorization` header of a request to `url`. None, and the key goes in the query, when no header
    /// can carry it, when the user of `url` or an injected HTTP client, whose default headers no request can read, may
    /// sign in by that header, and for an http host on the standard port: `reqwest` drops the header on its redirect to
    /// https, whose port is another.
    fn key_header(&self, url: &Url) -> Option<HeaderValue> {
        if self.timeout.is_none() || !url.username().is_empty() || url.password().is_some() {
            return None;
        }
        if url.scheme() == "http" && url.port().is_none() {
            return None;
        }
        let mut key = HeaderValue::from_str(&format!("Bearer {}", self.key)).ok()?;
        key.set_sensitive(true);
        Some(key)
    }

    /// `u` with `query` appended to its query, after the key when no header holds it.
    fn with_key_and_query(&self, mut u: Url, query: &[(String, String)]) -> Url {
        let key = self
            .key_header(&u)
            .is_none()
            .then_some(("key", self.key.as_str()));
        let query = query.iter().map(|(k, v)| (k.as_str(), v.as_str()));
        let mut pairs = key.into_iter().chain(query).peekable();
        if pairs.peek().is_some() {
            u.query_pairs_mut().extend_pairs(pairs);
        }
        u
    }

    /// `headers` with the SDK's user agent, unless they hold one, and the key when it goes in a header, which `reqwest`
    /// drops on a redirect to another host.
    fn request_headers(&self, url: &Url, headers: Option<HeaderMap>) -> HeaderMap {
        let mut headers = headers.unwrap_or_default();
        headers
            .entry(USER_AGENT)
            .or_insert(HeaderValue::from_static(SDK_USER_AGENT));
        if let Some(key) = self.key_header(url) {
            headers.insert(AUTHORIZATION, key);
        }
        headers
    }

    /// Verify the API key by hitting `/account`.
    pub async fn verify_api_key(&self) -> Result<VerifyApiKeyResult, ScrapflyError> {
        let url = self.build_url("/account", &[])?;
        let resp = self.send_simple(Method::GET, url, None, None).await?;
        Ok(VerifyApiKeyResult {
            valid: resp.status().is_success(),
        })
    }

    /// Fetch account info.
    pub async fn account(&self) -> Result<AccountData, ScrapflyError> {
        let url = self.build_url("/account", &[])?;
        let resp = self.send_simple(Method::GET, url, None, None).await?;
        let (status, _headers, body) = read_response(resp).await?;
        if status != 200 {
            return Err(from_response(status, &body, 0, false));
        }
        Ok(serde_json::from_slice(&body)?)
    }

    /// Classify an already-fetched HTTP response for anti-bot blocking.
    ///
    /// Runs the same detection pipeline used by every live Scrapfly scrape
    /// against a response you already have (from your own proxy, cache, etc).
    /// 1 API credit per successful call. See
    /// <https://scrapfly.io/docs/scrape-api/classify>.
    pub async fn classify(&self, req: &ClassifyRequest) -> Result<ClassifyResult, ScrapflyError> {
        if req.url.is_empty() {
            return Err(ScrapflyError::Config("classify: url is required".into()));
        }
        if !(100..=599).contains(&req.status_code) {
            return Err(ScrapflyError::Config(
                "classify: status_code must be in [100, 599]".into(),
            ));
        }

        let url = self.build_url("/classify", &[])?;
        let body = serde_json::to_vec(req)
            .map_err(|e| ScrapflyError::Config(format!("marshal classify request: {}", e)))?;

        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));

        let resp = self
            .send_simple(Method::POST, url, Some(headers), Some(body))
            .await?;
        let (status, _headers, bytes) = read_response(resp).await?;
        if status >= 400 {
            return Err(from_response(status, &bytes, 0, false));
        }
        let out: ClassifyResult = serde_json::from_slice(&bytes)
            .map_err(|e| ScrapflyError::Config(format!("decode classify response: {}", e)))?;
        Ok(out)
    }

    // ── Monitoring API (Enterprise+ plan only) ──────────────────────
    // The Monitoring API exposes per-product aggregates and per-target
    // timeseries. Web Scraping / Screenshot / Extraction / Crawler share
    // one shape (request-based) but live under different URL prefixes;
    // Cloud Browser is session-based and exposes a distinct shape.
    // See <https://scrapfly.io/docs/monitoring#api>.

    fn build_metrics_pairs(opts: &MonitoringMetricsOptions) -> Vec<(String, String)> {
        let mut pairs: Vec<(String, String)> = Vec::new();
        let format = opts.format.unwrap_or(MonitoringDataFormat::Structured);
        pairs.push(("format".into(), format.as_str().into()));
        if let Some(p) = opts.period {
            pairs.push(("period".into(), p.as_str().into()));
        }
        if let Some(ref aggs) = opts.aggregation {
            if !aggs.is_empty() {
                let joined = aggs
                    .iter()
                    .map(|a| a.as_str())
                    .collect::<Vec<_>>()
                    .join(",");
                pairs.push(("aggregation".into(), joined));
            }
        }
        if opts.include_webhook {
            pairs.push(("include_webhook".into(), "true".into()));
        }
        pairs
    }

    fn build_target_pairs(
        opts: &MonitoringTargetMetricsOptions,
    ) -> Result<Vec<(String, String)>, ScrapflyError> {
        if opts.domain.is_empty() {
            return Err(ScrapflyError::Config(
                "monitoring target metrics: domain is required".into(),
            ));
        }
        if opts.start.is_some() != opts.end.is_some() {
            return Err(ScrapflyError::Config(
                "monitoring target metrics: start and end must be provided together".into(),
            ));
        }
        let mut pairs: Vec<(String, String)> = Vec::new();
        pairs.push(("domain".into(), opts.domain.clone()));
        pairs.push(("group_subdomain".into(), opts.group_subdomain.to_string()));
        match (&opts.start, &opts.end) {
            (Some(s), Some(e)) => {
                pairs.push(("start".into(), s.clone()));
                pairs.push(("end".into(), e.clone()));
            }
            _ => {
                let period = opts
                    .period
                    .unwrap_or(crate::monitoring::MonitoringPeriod::Last24h);
                pairs.push(("period".into(), period.as_str().into()));
            }
        }
        if opts.include_webhook {
            pairs.push(("include_webhook".into(), "true".into()));
        }
        Ok(pairs)
    }

    async fn fetch_monitoring_json(
        &self,
        path: &str,
        pairs: &[(String, String)],
    ) -> Result<serde_json::Value, ScrapflyError> {
        let url = self.build_url(path, pairs)?;
        let resp = self.send_simple(Method::GET, url, None, None).await?;
        let (status, _headers, body) = read_response(resp).await?;
        if status != 200 {
            return Err(from_response(status, &body, 0, false));
        }
        Ok(serde_json::from_slice(&body)?)
    }

    // ── Web Scraping API ─────────────────────────────────────────────

    /// Fetch aggregate monitoring metrics for the Web Scraping API.
    pub async fn get_monitoring_metrics(
        &self,
        opts: &MonitoringMetricsOptions,
    ) -> Result<serde_json::Value, ScrapflyError> {
        self.fetch_monitoring_json(
            "/scrape/monitoring/metrics",
            &Self::build_metrics_pairs(opts),
        )
        .await
    }

    /// Fetch per-target monitoring metrics for the Web Scraping API.
    pub async fn get_monitoring_target_metrics(
        &self,
        opts: &MonitoringTargetMetricsOptions,
    ) -> Result<serde_json::Value, ScrapflyError> {
        let pairs = Self::build_target_pairs(opts)?;
        self.fetch_monitoring_json("/scrape/monitoring/metrics/target", &pairs)
            .await
    }

    // ── Screenshot API ───────────────────────────────────────────────

    /// Fetch aggregate monitoring metrics for the Screenshot API.
    pub async fn get_screenshot_monitoring_metrics(
        &self,
        opts: &MonitoringMetricsOptions,
    ) -> Result<serde_json::Value, ScrapflyError> {
        self.fetch_monitoring_json(
            "/screenshot/monitoring/metrics",
            &Self::build_metrics_pairs(opts),
        )
        .await
    }

    /// Fetch per-target monitoring metrics for the Screenshot API.
    pub async fn get_screenshot_monitoring_target_metrics(
        &self,
        opts: &MonitoringTargetMetricsOptions,
    ) -> Result<serde_json::Value, ScrapflyError> {
        let pairs = Self::build_target_pairs(opts)?;
        self.fetch_monitoring_json("/screenshot/monitoring/metrics/target", &pairs)
            .await
    }

    // ── Extraction API ───────────────────────────────────────────────

    /// Fetch aggregate monitoring metrics for the Extraction API.
    pub async fn get_extraction_monitoring_metrics(
        &self,
        opts: &MonitoringMetricsOptions,
    ) -> Result<serde_json::Value, ScrapflyError> {
        self.fetch_monitoring_json(
            "/extraction/monitoring/metrics",
            &Self::build_metrics_pairs(opts),
        )
        .await
    }

    /// Fetch per-target monitoring metrics for the Extraction API.
    pub async fn get_extraction_monitoring_target_metrics(
        &self,
        opts: &MonitoringTargetMetricsOptions,
    ) -> Result<serde_json::Value, ScrapflyError> {
        let pairs = Self::build_target_pairs(opts)?;
        self.fetch_monitoring_json("/extraction/monitoring/metrics/target", &pairs)
            .await
    }

    // ── Crawler API ──────────────────────────────────────────────────

    /// Fetch aggregate monitoring metrics for the Crawler API.
    pub async fn get_crawler_monitoring_metrics(
        &self,
        opts: &MonitoringMetricsOptions,
    ) -> Result<serde_json::Value, ScrapflyError> {
        self.fetch_monitoring_json(
            "/crawl/monitoring/metrics",
            &Self::build_metrics_pairs(opts),
        )
        .await
    }

    /// Fetch per-target monitoring metrics for the Crawler API.
    pub async fn get_crawler_monitoring_target_metrics(
        &self,
        opts: &MonitoringTargetMetricsOptions,
    ) -> Result<serde_json::Value, ScrapflyError> {
        let pairs = Self::build_target_pairs(opts)?;
        self.fetch_monitoring_json("/crawl/monitoring/metrics/target", &pairs)
            .await
    }

    // ── Cloud Browser API (session-based, distinct shape) ────────────

    /// Fetch aggregate monitoring metrics for the Cloud Browser API.
    pub async fn get_browser_monitoring_metrics(
        &self,
        opts: &CloudBrowserMonitoringOptions,
    ) -> Result<serde_json::Value, ScrapflyError> {
        let pairs = Self::build_browser_pairs(opts)?;
        self.fetch_monitoring_json("/browser/monitoring/metrics", &pairs)
            .await
    }

    /// Fetch monitoring time-series for the Cloud Browser API.
    pub async fn get_browser_monitoring_timeseries(
        &self,
        opts: &CloudBrowserMonitoringOptions,
    ) -> Result<serde_json::Value, ScrapflyError> {
        let pairs = Self::build_browser_pairs(opts)?;
        self.fetch_monitoring_json("/browser/monitoring/metrics/timeseries", &pairs)
            .await
    }

    fn build_browser_pairs(
        opts: &CloudBrowserMonitoringOptions,
    ) -> Result<Vec<(String, String)>, ScrapflyError> {
        if opts.start.is_some() != opts.end.is_some() {
            return Err(ScrapflyError::Config(
                "cloud browser monitoring: start and end must be provided together".into(),
            ));
        }
        let mut pairs: Vec<(String, String)> = Vec::new();
        match (&opts.start, &opts.end) {
            (Some(s), Some(e)) => {
                pairs.push(("start".into(), s.clone()));
                pairs.push(("end".into(), e.clone()));
            }
            _ => {
                if let Some(p) = opts.period {
                    pairs.push(("period".into(), p.as_str().into()));
                }
            }
        }
        if let Some(ref pool) = opts.proxy_pool {
            pairs.push(("proxy_pool".into(), pool.clone()));
        }
        Ok(pairs)
    }

    /// Scrape a URL.
    pub async fn scrape(&self, config: &ScrapeConfig) -> Result<ScrapeResult, ScrapflyError> {
        let pairs = config.to_query_pairs()?;
        let url = self.build_url("/scrape", &pairs)?;
        let method = match config.method {
            Some(m) => Method::from_bytes(m.as_str().as_bytes())
                .map_err(|e| ScrapflyError::Config(format!("invalid method: {}", e)))?,
            None => Method::GET,
        };
        let mut headers = HeaderMap::new();
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        let body = config.body.clone();
        let resp = self
            .send_scrape(method, url, Some(headers), body.map(|b| b.into_bytes()))
            .await?;
        let (status, resp_headers, body_bytes) = read_response(resp).await?;
        let head = matches!(config.method, Some(HttpMethod::Head)) && body_bytes.is_empty();
        // The API answers a HEAD scrape with the page's own status: a 204 or a redirect is a result.
        if status != 200 && !(head && (200..400).contains(&status)) {
            return Err(from_response(status, &body_bytes, 0, false));
        }
        // HEAD has no body per HTTP spec, so the Scrapfly API returns an
        // empty body — there's no JSON envelope to parse. Synthesize a
        // minimal ScrapeResult so callers still get a typed response with
        // the status, the headers and an empty content string. Matches Python SDK
        // behavior, which tolerates an empty body_handler read on HEAD.
        if head {
            let joined = |name: &HeaderName| {
                let values = resp_headers.get_all(name).iter();
                let text = values.map(|v| String::from_utf8_lossy(v.as_bytes()));
                text.collect::<Vec<_>>().join(", ")
            };
            let uuid = joined(&HeaderName::from_static("x-scrapfly-log"));
            // QUEUED: a scrape with a webhook, whose answer names no log: it has not run yet.
            let queued = config.webhook.is_some() && status == 200 && uuid.is_empty();
            let response_headers: serde_json::Map<String, serde_json::Value> = resp_headers
                .keys()
                .map(|name| (name.to_string(), joined(name).into()))
                .collect();
            return Ok(ScrapeResult {
                uuid,
                config: serde_json::Value::Null,
                context: serde_json::Value::Null,
                result: ResultData {
                    status_code: if queued { 0 } else { status },
                    success: !queued,
                    status: if queued { "QUEUED" } else { "DONE" }.into(),
                    format: "text".into(),
                    log_url: joined(&HeaderName::from_static("x-scrapfly-log-url")),
                    response_headers: response_headers.into(),
                    ..Default::default()
                },
            });
        }
        let mut result: ScrapeResult = serde_json::from_slice(&body_bytes)?;
        // QUEUED: a scrape with a webhook, delivered to it later.
        if result.result.status == "QUEUED" {
            return Ok(result);
        }
        // Upstream failure handling: the Scrapfly API call itself may succeed
        // (HTTP 200) while the *target* site returned a failure. In that case
        // result.result.success is false and we must surface it as an error
        // variant so callers can `match` on it. Mirrors the Go SDK behavior
        // in `sdk/go/client.go::checkResult` (4xx → UpstreamClient,
        // 5xx → UpstreamServer).
        if !result.result.success {
            let (err_code, err_message, err_doc, err_retryable) = match &result.result.error {
                Some(e) => (
                    e.code.clone(),
                    e.message.clone(),
                    e.doc_url.clone(),
                    e.retryable,
                ),
                None => (
                    result.result.status.clone(),
                    format!(
                        "scrape failed with status_code={}",
                        result.result.status_code
                    ),
                    String::new(),
                    false,
                ),
            };
            let api_err = ApiError {
                code: err_code,
                message: err_message,
                http_status: result.result.status_code,
                documentation_url: err_doc,
                hint: String::new(),
                retry_after_ms: 0,
                retryable: err_retryable,
                reason: String::new(),
            };
            let sc = result.result.status_code;
            if (400..500).contains(&sc) {
                return Err(ScrapflyError::UpstreamClient(api_err));
            }
            if (500..600).contains(&sc) {
                return Err(ScrapflyError::UpstreamServer(api_err));
            }
            // Unknown status code (e.g. 0, timeouts) — fall through to generic
            // Api error rather than silently returning a failed result.
            return Err(ScrapflyError::Api(api_err));
        }
        // A clob or blob result is fetched from its URL and returned as an inline text or binary result.
        if result.result.success && result.result.status == "DONE" {
            let fmt = result.result.format.as_str();
            if fmt == "clob" || fmt == "blob" {
                let (new_content, new_format) =
                    self.fetch_large_object(&result.result.content, fmt).await?;
                result.result.content = new_content;
                result.result.format = new_format;
            }
        }
        Ok(result)
    }

    /// Fetch an offloaded large-object body from its URL. Returns `(content, format)`:
    /// `clob → ("…text…", "text")`, `blob → ("…base64 of the bytes…", "binary")`.
    async fn fetch_large_object(
        &self,
        content_url: &str,
        format: &str,
    ) -> Result<(String, String), ScrapflyError> {
        let url = Url::parse(content_url)
            .map_err(|e| ScrapflyError::Config(format!("invalid large-object url: {}", e)))?;
        let url = self.with_key_and_query(url, &[]);
        let mut headers = HeaderMap::new();
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        let resp = self
            .send_with_retry(Method::GET, url, Some(headers), None)
            .await?;
        let (status, _h, body) = read_response(resp).await?;
        if status != 200 {
            return Err(from_response(status, &body, 0, false));
        }
        let new_format = match format {
            "clob" => "text",
            "blob" => "binary",
            _ => {
                return Err(ScrapflyError::Config(format!(
                    "unsupported large-object format: {}",
                    format
                )))
            }
        };
        // A blob is base64, as an inline binary result is: a String cannot hold its bytes.
        let content = if format == "blob" {
            base64::engine::general_purpose::STANDARD.encode(&body)
        } else {
            String::from_utf8_lossy(&body).into_owned()
        };
        Ok((content, new_format.to_string()))
    }

    /// Concurrent-scrape stream. Emits results in completion order.
    pub fn concurrent_scrape<'a, I>(
        &'a self,
        configs: I,
        concurrency_limit: usize,
    ) -> impl Stream<Item = Result<ScrapeResult, ScrapflyError>> + 'a
    where
        I: IntoIterator<Item = ScrapeConfig> + 'a,
        <I as IntoIterator>::IntoIter: 'a,
    {
        let limit = if concurrency_limit == 0 {
            5
        } else {
            concurrency_limit
        };
        futures_util::stream::iter(
            configs
                .into_iter()
                .map(move |cfg| async move { self.scrape(&cfg).await }),
        )
        .buffer_unordered(limit)
    }

    /// POST /scrape/batch: scrape up to 100 URLs and stream results
    /// back as each scrape completes. Returns an async stream where
    /// each item is `(correlation_id, Result<ScrapeResult, ScrapflyError>)`.
    ///
    /// Results arrive OUT OF ORDER — whichever scrape finishes first
    /// is yielded first. Every `ScrapeConfig` MUST carry a unique
    /// `correlation_id`; missing / duplicate values are caught
    /// client-side before the request is sent.
    ///
    /// Batch-level failures (plan gate, insufficient concurrency,
    /// validation) surface as the outer `Err(ScrapflyError)` returned
    /// from the `await` — the stream is only created after the
    /// batch request succeeds.
    pub async fn scrape_batch(
        &self,
        configs: &[ScrapeConfig],
    ) -> Result<impl Stream<Item = (String, crate::batch::BatchOutcome)>, ScrapflyError> {
        self.scrape_batch_with_options(configs, crate::batch::BatchOptions::default())
            .await
    }

    /// Like `scrape_batch` but with explicit `BatchOptions`
    /// (msgpack wire format, etc.).
    pub async fn scrape_batch_with_options(
        &self,
        configs: &[ScrapeConfig],
        opts: crate::batch::BatchOptions,
    ) -> Result<impl Stream<Item = (String, crate::batch::BatchOutcome)>, ScrapflyError> {
        use crate::batch::{
            api_error_from_part, build_proxified_response, decode_part_body, parts_from_response,
            BatchOutcome, EnqueueAck,
        };

        if configs.is_empty() {
            return Err(ScrapflyError::Config(
                "scrape_batch: configs is empty".into(),
            ));
        }

        if configs.len() > 100 {
            return Err(ScrapflyError::Config(format!(
                "scrape_batch: max 100 configs per batch (got {})",
                configs.len()
            )));
        }

        let mut seen: HashMap<String, usize> = HashMap::new();
        let mut webhook_parts: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut body_configs: Vec<HashMap<String, String>> = Vec::with_capacity(configs.len());

        for (i, cfg) in configs.iter().enumerate() {
            if cfg.webhook.is_some() {
                webhook_parts.extend(cfg.correlation_id.clone());
            }

            let correlation_id = cfg.correlation_id.clone().ok_or_else(|| {
                ScrapflyError::Config(format!(
                    "scrape_batch: configs[{}] is missing correlation_id (required for matching streamed parts)",
                    i
                ))
            })?;

            if let Some(prev) = seen.get(&correlation_id) {
                return Err(ScrapflyError::Config(format!(
                    "scrape_batch: correlation_id {:?} reused by configs[{}] and configs[{}]",
                    correlation_id, prev, i
                )));
            }

            seen.insert(correlation_id.clone(), i);

            body_configs.push(batch_entry(cfg)?);
        }

        let body = serde_json::json!({ "configs": body_configs });
        let body_bytes = serde_json::to_vec(&body)?;

        let url = self.build_url("/scrape/batch", &[])?;

        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(
            ACCEPT,
            HeaderValue::from_static(opts.format.accept_header()),
        );
        let headers = self.request_headers(&url, Some(headers));

        let method = Method::POST;

        if let Some(cb) = &self.on_request {
            cb(&method, &url, &headers);
        }

        let resp = self
            .http
            .request(method, url)
            .headers(headers)
            .body(body_bytes)
            .send()
            .await
            .map_err(|e| {
                ScrapflyError::Config(format!("scrape_batch: send: {}", without_key(e)))
            })?;

        let status = resp.status().as_u16();

        if status != 200 {
            let body_bytes = resp.bytes().await.unwrap_or_default();

            return Err(from_response(status, &body_bytes, 0, false));
        }

        let parts_stream = parts_from_response(resp)?;

        Ok(parts_stream.map(move |part_r| match part_r {
            Ok(part) => {
                let correlation_id = part
                    .headers
                    .get("x-scrapfly-correlation-id")
                    .cloned()
                    .unwrap_or_default();

                // Proxified-response parts: the part body is the raw
                // upstream bytes, not a JSON envelope. Surface as a
                // BatchProxifiedResponse rather than attempting to
                // decode the body as JSON.
                if part
                    .headers
                    .get("x-scrapfly-proxified")
                    .map(|v| v == "true")
                    .unwrap_or(false)
                {
                    let prox = build_proxified_response(part);
                    return (correlation_id, BatchOutcome::Proxified(prox));
                }

                // API-generated error parts carry an error body instead of
                // the scrape envelope — surface them as typed errors.
                if let Some(err) = api_error_from_part(&part) {
                    return (correlation_id, BatchOutcome::Err(err));
                }

                // A config with a webhook is answered by its enqueue ack, the scrape's answer under `result`.
                if webhook_parts.contains(&correlation_id) {
                    if let Ok(ack) = decode_part_body::<EnqueueAck>(&part) {
                        if ack.enqueued {
                            return (correlation_id, BatchOutcome::Scrape(ack.result));
                        }
                    }
                }

                match decode_part_body::<ScrapeResult>(&part) {
                    Ok(r) => (correlation_id, BatchOutcome::Scrape(r)),
                    Err(e) => (correlation_id, BatchOutcome::Err(e)),
                }
            }
            Err(e) => (String::new(), BatchOutcome::Err(e)),
        }))
    }

    /// Scrape a URL with `proxified_response=true`, returning the raw
    /// upstream `reqwest::Response` (target's status, headers, body).
    ///
    /// Unlike [`scrape()`](Self::scrape), no JSON parsing occurs — the response body is
    /// the target page's raw content. Scrapfly metadata is available on
    /// the `X-Scrapfly-*` response headers (`Api-Cost`, `Content-Format`,
    /// `Log`, etc.).
    ///
    /// Automatically forces `proxified_response=true` regardless of the
    /// config's field value.
    pub async fn scrape_proxified(
        &self,
        config: &ScrapeConfig,
    ) -> Result<reqwest::Response, ScrapflyError> {
        let mut cfg = config.clone();
        cfg.proxified_response = true;
        let pairs = cfg.to_query_pairs()?;
        let url = self.build_url("/scrape", &pairs)?;
        let method = match cfg.method {
            Some(m) => Method::from_bytes(m.as_str().as_bytes())
                .map_err(|e| ScrapflyError::Config(format!("invalid method: {}", e)))?,
            None => Method::GET,
        };
        let body = cfg.body.clone();
        let resp = self
            .send_scrape(method, url, None, body.map(|b| b.into_bytes()))
            .await?;
        // Error restoration: if X-Scrapfly-Reject-Code is present, the
        // scrape failed. Return a typed error so callers get the same
        // interface as non-proxified mode.
        if let Some(reject_code) = resp.headers().get("x-scrapfly-reject-code") {
            let code = reject_code.to_str().unwrap_or("").to_string();
            let desc = resp
                .headers()
                .get("x-scrapfly-reject-description")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            let retryable = resp
                .headers()
                .get("x-scrapfly-reject-retryable")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("false")
                == "true";
            let retry_after_ms: u64 = if retryable {
                resp.headers()
                    .get("retry-after")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.parse::<u64>().ok())
                    .unwrap_or(0)
                    * 1000 // Retry-After header is in seconds
            } else {
                0
            };
            let status = resp.status().as_u16();
            let doc = resp
                .headers()
                .get("x-scrapfly-reject-doc")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            return Err(ScrapflyError::Api(crate::error::ApiError {
                code,
                message: format!("Proxified scrape error: {}", desc),
                http_status: status,
                documentation_url: doc,
                hint: String::new(),
                retry_after_ms,
                retryable,
                reason: String::new(),
            }));
        }
        Ok(resp)
    }

    /// Screenshot a URL.
    pub async fn screenshot(
        &self,
        config: &ScreenshotConfig,
    ) -> Result<ScreenshotResult, ScrapflyError> {
        let pairs = config.to_query_pairs()?;
        let url = self.build_url("/screenshot", &pairs)?;
        let resp = self
            .send_charged(Method::GET, url, None, None, Duration::ZERO)
            .await?;
        let (status, headers, body) = read_response(resp).await?;
        // 201: a screenshot with a webhook, delivered to it later.
        if status == 201 {
            if let Ok(enqueued) = serde_json::from_slice::<serde_json::Value>(&body) {
                let job_uuid = enqueued["job_uuid"].as_str().filter(|job| !job.is_empty());
                if let (Some(true), Some(job_uuid)) =
                    (enqueued["webhook_enqueued"].as_bool(), job_uuid)
                {
                    return Ok(ScreenshotResult {
                        image: bytes::Bytes::new(),
                        metadata: ScreenshotMetadata::default(),
                        job_uuid: Some(job_uuid.to_string()),
                    });
                }
            }
        }
        let content_type = headers
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("application/octet-stream");
        // A JSON answer is never an image.
        if status != 200 || content_type.starts_with("application/json") {
            return Err(from_response(status, &body, 0, false));
        }
        let ext = content_type
            .split('/')
            .nth(1)
            .and_then(|s| s.split(';').next())
            .unwrap_or("bin")
            .to_string();
        let upstream_status_code: u16 = headers
            .get("x-scrapfly-upstream-http-code")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let upstream_url = headers
            .get("x-scrapfly-upstream-url")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        Ok(ScreenshotResult {
            image: body,
            metadata: ScreenshotMetadata {
                extension_name: ext,
                upstream_status_code,
                upstream_url,
            },
            job_uuid: None,
        })
    }

    /// Run AI extraction on a document.
    ///
    /// The request waits at least 165s; a longer client timeout, or an
    /// injected client's own, is kept.
    ///
    /// With a webhook, the result's `job_uuid()` is its job and its `data` the API's answer: the extracted data is
    /// delivered to the webhook.
    pub async fn extract(
        &self,
        config: &ExtractionConfig,
    ) -> Result<ExtractionResult, ScrapflyError> {
        let pairs = config.to_query_pairs()?;
        let url = self.build_url("/extraction", &pairs)?;
        let mut headers = HeaderMap::new();
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_str(&config.content_type)
                .map_err(|e| ScrapflyError::Config(format!("invalid content-type: {}", e)))?,
        );
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        if let Some(fmt) = config.document_compression_format {
            headers.insert(
                "content-encoding",
                HeaderValue::from_str(fmt.as_str())
                    .map_err(|e| ScrapflyError::Config(format!("invalid encoding: {}", e)))?,
            );
        }
        let resp = self
            .send_charged(
                Method::POST,
                url,
                Some(headers),
                Some(config.body.clone()),
                EXTRACTION_TIMEOUT,
            )
            .await?;
        let (status, _h, body_bytes) = read_response(resp).await?;
        // 201: an extraction with a webhook, delivered to it later.
        if status == 201 {
            if let Ok(enqueued) = serde_json::from_slice::<serde_json::Value>(&body_bytes) {
                let result = ExtractionResult {
                    data: enqueued,
                    ..Default::default()
                };
                if result.job_uuid().is_some() {
                    return Ok(result);
                }
            }
        }
        if status != 200 {
            return Err(from_response(status, &body_bytes, 0, false));
        }
        Ok(serde_json::from_slice(&body_bytes)?)
    }

    // ==============================================================================
    // Crawler methods
    // ==============================================================================

    /// Schedule a new crawler job.
    ///
    /// `POST /crawl` accepts two body formats:
    ///   * `application/json` — the entire crawler configuration as JSON.
    ///     Used for seed-URL crawls and `remote_url_list` crawls.
    ///   * `multipart/form-data` — a `config` JSON part and a `urls` text
    ///     part (one URL per line). Used only when the caller provides an
    ///     in-memory `url_list`, so the URLs are uploaded as a streamed
    ///     file payload instead of inlined into the JSON body.
    ///
    /// It is sent once, with no retry: an error, a 5xx or a dropped connection included, is returned to the caller,
    /// who decides whether to call again.
    pub async fn start_crawl(
        &self,
        config: &CrawlerConfig,
    ) -> Result<CrawlerStartResponse, ScrapflyError> {
        let url = self.build_url("/crawl", &[])?;
        let mut headers = HeaderMap::new();
        let body: Vec<u8> = if !config.url_list.is_empty() {
            let (mp_body, ct) = config.to_multipart_body()?;
            headers.insert(
                CONTENT_TYPE,
                HeaderValue::from_str(&ct).map_err(|e| {
                    ScrapflyError::Config(format!("invalid multipart content-type: {e}"))
                })?,
            );
            mp_body
        } else {
            headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
            config.to_json_body()?
        };
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        let resp = self
            .send_once(Method::POST, url, Some(headers), Some(body))
            .await?;
        let (status, _h, body_bytes) = read_response(resp).await?;
        if status != 200 && status != 201 {
            return Err(from_response(status, &body_bytes, 0, true));
        }
        let parsed: CrawlerStartResponse = serde_json::from_slice(&body_bytes)?;
        if parsed.crawler_uuid.is_empty() {
            return Err(ScrapflyError::UnexpectedResponseFormat(
                "crawler start response missing crawler_uuid".into(),
            ));
        }
        Ok(parsed)
    }

    /// Fetch crawler status.
    pub async fn crawl_status(&self, uuid: &str) -> Result<CrawlerStatus, ScrapflyError> {
        let url = self.crawl_url(uuid, &["status"], &[])?;
        let resp = self.send_with_retry(Method::GET, url, None, None).await?;
        let (status, _h, body) = read_response(resp).await?;
        if status != 200 {
            return Err(from_response(status, &body, 0, true));
        }
        Ok(serde_json::from_slice(&body)?)
    }

    /// List crawled URLs (streaming text endpoint).
    pub async fn crawl_urls(
        &self,
        uuid: &str,
        status_filter: Option<&str>,
        page: u32,
        per_page: u32,
    ) -> Result<CrawlerUrls, ScrapflyError> {
        let page = if page == 0 { 1 } else { page };
        let per_page = if per_page == 0 { 100 } else { per_page };
        let status_hint = status_filter.unwrap_or("visited");
        let mut pairs: Vec<(String, String)> = vec![
            ("page".into(), page.to_string()),
            ("per_page".into(), per_page.to_string()),
        ];
        if let Some(s) = status_filter {
            pairs.push(("status".into(), s.to_string()));
        }
        let url = self.crawl_url(uuid, &["urls"], &pairs)?;
        let mut headers = HeaderMap::new();
        headers.insert(
            ACCEPT,
            HeaderValue::from_static("text/plain, application/json"),
        );
        let resp = self
            .send_with_retry(Method::GET, url, Some(headers), None)
            .await?;
        let (status, resp_headers, body) = read_response(resp).await?;
        if status != 200 {
            return Err(from_response(status, &body, 0, true));
        }
        let ct = resp_headers
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if ct.contains("application/json") {
            return Err(ScrapflyError::UnexpectedResponseFormat(format!(
                "GET /crawl/{}/urls returned JSON on a 200 response (expected text/plain)",
                uuid
            )));
        }
        let body_str = std::str::from_utf8(&body)
            .map_err(|e| ScrapflyError::UnexpectedResponseFormat(format!("invalid utf8: {}", e)))?;
        Ok(CrawlerUrls::from_text(
            body_str,
            status_hint,
            page,
            per_page,
        ))
    }

    /// Bulk `GET /crawl/{uuid}/contents` in JSON mode.
    pub async fn crawl_contents_json(
        &self,
        uuid: &str,
        format: crate::enums::CrawlerContentFormat,
        limit: Option<u32>,
        offset: Option<u32>,
    ) -> Result<CrawlerContents, ScrapflyError> {
        let mut pairs: Vec<(String, String)> = vec![("formats".into(), format.as_str().into())];
        if let Some(l) = limit {
            pairs.push(("limit".into(), l.to_string()));
        }
        if let Some(o) = offset {
            pairs.push(("offset".into(), o.to_string()));
        }
        let url = self.crawl_url(uuid, &["contents"], &pairs)?;
        let mut headers = HeaderMap::new();
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        let resp = self
            .send_with_retry(Method::GET, url, Some(headers), None)
            .await?;
        let (status, resp_headers, body) = read_response(resp).await?;
        if status != 200 {
            return Err(from_response(status, &body, 0, true));
        }
        let ct = resp_headers
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if !ct.contains("application/json") {
            return Err(ScrapflyError::UnexpectedResponseFormat(format!(
                "expected JSON, got Content-Type={}",
                ct
            )));
        }
        Ok(serde_json::from_slice(&body)?)
    }

    /// Plain single-URL `GET /crawl/{uuid}/contents?plain=true`.
    pub async fn crawl_contents_plain(
        &self,
        uuid: &str,
        target_url: &str,
        format: crate::enums::CrawlerContentFormat,
    ) -> Result<String, ScrapflyError> {
        if target_url.is_empty() {
            return Err(ScrapflyError::Config(
                "plain mode requires a single url argument".into(),
            ));
        }
        let pairs: Vec<(String, String)> = vec![
            ("formats".into(), format.as_str().into()),
            ("url".into(), target_url.into()),
            ("plain".into(), "true".into()),
        ];
        let url = self.crawl_url(uuid, &["contents"], &pairs)?;
        let mut headers = HeaderMap::new();
        headers.insert(ACCEPT, HeaderValue::from_static("*/*"));
        let resp = self
            .send_with_retry(Method::GET, url, Some(headers), None)
            .await?;
        let (status, _h, body) = read_response(resp).await?;
        if status != 200 {
            return Err(from_response(status, &body, 0, true));
        }
        Ok(String::from_utf8_lossy(&body).into_owned())
    }

    /// Bulk-batch `POST /crawl/{uuid}/contents/batch`.
    /// Returns `url → format → content` (multipart/related response).
    pub async fn crawl_contents_batch(
        &self,
        uuid: &str,
        urls: &[String],
        formats: &[crate::enums::CrawlerContentFormat],
    ) -> Result<
        std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>,
        ScrapflyError,
    > {
        if urls.is_empty() {
            return Err(ScrapflyError::Config("at least one URL is required".into()));
        }
        if urls.len() > 100 {
            return Err(ScrapflyError::Config(format!(
                "batch is limited to 100 URLs per request, got {}",
                urls.len()
            )));
        }
        if formats.is_empty() {
            return Err(ScrapflyError::Config(
                "at least one format is required".into(),
            ));
        }
        let format_strs: Vec<&'static str> = formats.iter().map(|f| f.as_str()).collect();
        let pairs: Vec<(String, String)> = vec![("formats".into(), format_strs.join(","))];
        let url = self.crawl_url(uuid, &["contents", "batch"], &pairs)?;
        let body = urls.join("\n").into_bytes();
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("text/plain"));
        headers.insert(
            ACCEPT,
            HeaderValue::from_static("multipart/related, application/json"),
        );
        let resp = self
            .send_with_retry(Method::POST, url, Some(headers), Some(body))
            .await?;
        let (status, resp_headers, body_bytes) = read_response(resp).await?;
        if status != 200 {
            return Err(from_response(status, &body_bytes, 0, true));
        }
        let ct = resp_headers
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if ct.contains("application/json") {
            return Err(ScrapflyError::UnexpectedResponseFormat(
                "CrawlContentsBatch expected multipart/related, got JSON".into(),
            ));
        }
        parse_multipart_related(&String::from_utf8_lossy(&body_bytes), ct, &format_strs)
    }

    /// Search the indexes of one or more crawls and return one merged ranking.
    ///
    /// `POST /crawl/search`: the collection endpoint is the real API and
    /// [`Client::crawl_search`] is sugar over a one-element list, so the two
    /// cannot drift.
    ///
    /// Only crawls started with [`CrawlerConfig::search`] whose index reached
    /// `READY` or `PARTIAL` contribute. The rest come back in
    /// [`CrawlerSearchResponse::skipped`] with a reason and never fail the
    /// call, so inspect that list before concluding a crawl had no match.
    pub async fn crawls_search(
        &self,
        crawl_ids: &[String],
        query: &str,
        opts: Option<&CrawlSearchOptions>,
    ) -> Result<CrawlerSearchResponse, ScrapflyError> {
        validate_crawl_ids(crawl_ids)?;
        if query.is_empty() {
            return Err(ScrapflyError::Config("query cannot be empty".into()));
        }

        let mut body = serde_json::Map::new();
        body.insert("query".into(), serde_json::Value::String(query.to_string()));
        body.insert("crawl_ids".into(), serde_json::to_value(crawl_ids)?);
        if let Some(o) = opts {
            o.apply(&mut body)?;
        }

        let url = self.build_url("/crawl/search", &[])?;
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        let payload = serde_json::to_vec(&serde_json::Value::Object(body))?;
        let resp = self
            .send_charged(
                Method::POST,
                url,
                Some(headers),
                Some(payload),
                Duration::ZERO,
            )
            .await?;
        let (status, _h, bytes) = read_response(resp).await?;
        if status != 200 {
            return Err(from_response(status, &bytes, 0, true));
        }
        Ok(serde_json::from_slice(&bytes)?)
    }

    /// Search a single crawl's index.
    ///
    /// `GET /crawl/{uuid}/search` is the documented convenience path; this SDK
    /// reaches the same implementation through the collection endpoint so
    /// single and multi-crawl search cannot answer differently.
    pub async fn crawl_search(
        &self,
        uuid: &str,
        query: &str,
        opts: Option<&CrawlSearchOptions>,
    ) -> Result<CrawlerSearchResponse, ScrapflyError> {
        Self::path_id("uuid", uuid)?;
        let ids = [uuid.to_string()];
        self.crawls_search(&ids, query, opts).await
    }

    /// Answer a question from the content of one or more crawls, streaming
    /// the answer as it is generated.
    ///
    /// `POST /crawl/prompt`: the collection endpoint is the real API and
    /// [`Client::crawl_prompt`] is sugar over a one-element list.
    ///
    /// The returned stream yields `Source` frames, then `Token` frames, then
    /// one `Done`. A server-sent `error` frame surfaces as an `Err` item,
    /// which can arrive after tokens were already yielded because generation
    /// fails mid-stream.
    ///
    /// No retry: the request runs a fan-out and a generation, both billable,
    /// so replaying it doubles the bill.
    pub async fn crawls_prompt(
        &self,
        crawl_ids: &[String],
        prompt: &str,
        opts: Option<&CrawlPromptOptions>,
    ) -> Result<impl Stream<Item = Result<CrawlerPromptEvent, ScrapflyError>>, ScrapflyError> {
        validate_crawl_ids(crawl_ids)?;
        if prompt.is_empty() {
            return Err(ScrapflyError::Config("prompt cannot be empty".into()));
        }

        let mut generation = serde_json::Map::new();
        generation.insert("stream".into(), serde_json::Value::Bool(true));
        if let Some(model) = opts.and_then(|o| o.model.as_deref()) {
            generation.insert("model".into(), serde_json::Value::String(model.to_string()));
        }
        let mut body = serde_json::Map::new();
        body.insert(
            "prompt".into(),
            serde_json::Value::String(prompt.to_string()),
        );
        body.insert("crawl_ids".into(), serde_json::to_value(crawl_ids)?);
        body.insert("generation".into(), serde_json::Value::Object(generation));
        apply_retrieval(&mut body, opts.and_then(|o| o.search.as_ref()))?;

        let url = self.build_url("/crawl/prompt", &[])?;
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(ACCEPT, HeaderValue::from_static("text/event-stream"));
        let payload = serde_json::to_vec(&serde_json::Value::Object(body))?;
        let resp = self.send_prompt_stream(url, headers, payload).await?;

        let status = resp.status().as_u16();
        if status != 200 {
            let bytes = resp.bytes().await?;
            return Err(from_response(status, &bytes, 0, true));
        }

        Ok(crawler_prompt_stream(resp))
    }

    /// Answer a question from a single crawl's content.
    pub async fn crawl_prompt(
        &self,
        uuid: &str,
        prompt: &str,
        opts: Option<&CrawlPromptOptions>,
    ) -> Result<impl Stream<Item = Result<CrawlerPromptEvent, ScrapflyError>>, ScrapflyError> {
        Self::path_id("uuid", uuid)?;
        let ids = [uuid.to_string()];
        self.crawls_prompt(&ids, prompt, opts).await
    }

    /// Answer a question from the content of one or more crawls, and return
    /// the whole answer once generation completes.
    ///
    /// `POST /crawl/prompt` with `generation.stream: false`: the same facts
    /// as the frames of [`Client::crawls_prompt`].
    /// [`Client::crawl_prompt_answer`] is sugar over a one-element list.
    ///
    /// No retry: the request runs a fan-out and a generation, both billable.
    pub async fn crawls_prompt_answer(
        &self,
        crawl_ids: &[String],
        prompt: &str,
        opts: Option<&CrawlPromptOptions>,
    ) -> Result<CrawlerPromptAnswer, ScrapflyError> {
        validate_crawl_ids(crawl_ids)?;
        if prompt.is_empty() {
            return Err(ScrapflyError::Config("prompt cannot be empty".into()));
        }

        let mut generation = serde_json::Map::new();
        generation.insert("stream".into(), serde_json::Value::Bool(false));
        if let Some(model) = opts.and_then(|o| o.model.as_deref()) {
            generation.insert("model".into(), serde_json::Value::String(model.to_string()));
        }
        let mut body = serde_json::Map::new();
        body.insert(
            "prompt".into(),
            serde_json::Value::String(prompt.to_string()),
        );
        body.insert("crawl_ids".into(), serde_json::to_value(crawl_ids)?);
        body.insert("generation".into(), serde_json::Value::Object(generation));
        apply_retrieval(&mut body, opts.and_then(|o| o.search.as_ref()))?;

        self.post_crawler_json("/crawl/prompt", body).await
    }

    /// Answer a question from a single crawl's content, all at once.
    pub async fn crawl_prompt_answer(
        &self,
        uuid: &str,
        prompt: &str,
        opts: Option<&CrawlPromptOptions>,
    ) -> Result<CrawlerPromptAnswer, ScrapflyError> {
        Self::path_id("uuid", uuid)?;
        let ids = [uuid.to_string()];
        self.crawls_prompt_answer(&ids, prompt, opts).await
    }

    /// Extract a structured object from the content of one or more crawls.
    ///
    /// `POST /crawl/extract` retrieves like [`Client::crawls_prompt_answer`]
    /// and answers with `data` shaped by `schema`, a JSON Schema object handed
    /// to the model as its response schema. There is no streaming variant.
    /// [`Client::crawl_extract`] is sugar over a one-element list.
    ///
    /// No retry: a retry re-runs the fan-out and the generation.
    ///
    /// ```no_run
    /// # async fn run(client: scrapfly_sdk::Client, uuid: String) -> Result<(), scrapfly_sdk::ScrapflyError> {
    /// #[derive(serde::Deserialize)]
    /// struct Product { name: String, price: f64 }
    /// #[derive(serde::Deserialize)]
    /// struct Products { products: Vec<Product> }
    ///
    /// let schema = serde_json::json!({
    ///     "type": "object",
    ///     "properties": {"products": {"type": "array", "items": {
    ///         "type": "object",
    ///         "properties": {"name": {"type": "string"}, "price": {"type": "number"}},
    ///         "required": ["name", "price"],
    ///     }}},
    ///     "required": ["products"],
    /// });
    /// let res = client.crawls_extract(&[uuid], "Every product with its price", &schema, None).await?;
    /// let out: Products = res.decode()?;
    /// # Ok(()) }
    /// ```
    pub async fn crawls_extract(
        &self,
        crawl_ids: &[String],
        prompt: &str,
        schema: &serde_json::Value,
        opts: Option<&CrawlExtractOptions>,
    ) -> Result<CrawlerExtractResponse, ScrapflyError> {
        validate_crawl_ids(crawl_ids)?;
        if prompt.is_empty() {
            return Err(ScrapflyError::Config("prompt cannot be empty".into()));
        }
        if !schema.as_object().is_some_and(|o| !o.is_empty()) {
            return Err(ScrapflyError::Config(
                "schema must be a non-empty JSON Schema object".into(),
            ));
        }

        let mut body = serde_json::Map::new();
        body.insert(
            "prompt".into(),
            serde_json::Value::String(prompt.to_string()),
        );
        body.insert("crawl_ids".into(), serde_json::to_value(crawl_ids)?);
        body.insert("schema".into(), schema.clone());
        apply_retrieval(&mut body, opts.and_then(|o| o.search.as_ref()))?;

        self.post_crawler_json("/crawl/extract", body).await
    }

    /// Extract a structured object from a single crawl's content.
    pub async fn crawl_extract(
        &self,
        uuid: &str,
        prompt: &str,
        schema: &serde_json::Value,
        opts: Option<&CrawlExtractOptions>,
    ) -> Result<CrawlerExtractResponse, ScrapflyError> {
        Self::path_id("uuid", uuid)?;
        let ids = [uuid.to_string()];
        self.crawls_extract(&ids, prompt, schema, opts).await
    }

    /// POST `body` to a crawler endpoint that generates, once, and decode its
    /// JSON answer. It shares the prompt's deadline: generation runs under the
    /// same server budget.
    async fn post_crawler_json<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        body: serde_json::Map<String, serde_json::Value>,
    ) -> Result<T, ScrapflyError> {
        let url = self.build_url(path, &[])?;
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        let payload = serde_json::to_vec(&serde_json::Value::Object(body))?;
        let resp = self.send_prompt_stream(url, headers, payload).await?;
        let (status, _h, bytes) = read_response(resp).await?;
        if status != 200 {
            return Err(from_response(status, &bytes, 0, true));
        }
        Ok(serde_json::from_slice(&bytes)?)
    }

    /// Run one refresh of an existing crawl immediately, without waiting for
    /// the next scheduled period.
    ///
    /// `POST /crawl/{uuid}/refresh` re-scrapes the crawl's own URLs in place:
    /// same crawler UUID, same artifacts, same search index. Only pages whose
    /// content actually changed are re-indexed and pages that disappeared are
    /// dropped, so everything already pointing at this crawl keeps working.
    ///
    /// A refresh bills the pages it re-scrapes, exactly like the original
    /// crawl. What unchanged pages save is the embedding and the index write.
    ///
    /// No retry: replaying the request starts a second re-scrape of the whole
    /// site, and that is billable.
    pub async fn crawl_refresh_now(
        &self,
        uuid: &str,
    ) -> Result<CrawlerRefreshState, ScrapflyError> {
        let url = self.crawl_url(uuid, &["refresh"], &[])?;
        let mut headers = HeaderMap::new();
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        let resp = self
            .send_once(Method::POST, url, Some(headers), None)
            .await?;
        let (status, _h, bytes) = read_response(resp).await?;
        if status != 200 && status != 202 {
            return Err(from_response(status, &bytes, 0, true));
        }
        Ok(CrawlerRefreshState::from_envelope(&bytes)?)
    }

    /// Change the refresh schedule of an existing crawl.
    ///
    /// `PATCH /crawl/{uuid}/refresh` — only the fields set on `settings` are
    /// changed, so turning a crawl off keeps its interval for when it is
    /// turned back on.
    ///
    /// Turning refresh on for a crawl started without it is allowed: the crawl
    /// already holds the URL index a refresh walks.
    pub async fn crawl_refresh_settings(
        &self,
        uuid: &str,
        settings: &CrawlRefreshSettings,
    ) -> Result<CrawlerRefreshState, ScrapflyError> {
        if settings.enabled.is_none() && settings.interval_seconds.is_none() {
            return Err(ScrapflyError::Config(
                "set at least one of enabled, interval_seconds".into(),
            ));
        }
        if let Some(interval) = settings.interval_seconds {
            if !(REFRESH_MIN_INTERVAL..=REFRESH_MAX_INTERVAL).contains(&interval) {
                return Err(ScrapflyError::Config(format!(
                    "interval_seconds must be between {} and {} seconds, got {}",
                    REFRESH_MIN_INTERVAL, REFRESH_MAX_INTERVAL, interval
                )));
            }
        }

        // Wire keys are the ones POST /crawl already takes, so a crawl body and
        // a later PATCH name the same things. The enabled/interval_seconds
        // spelling belongs to the state block this call answers with, not to
        // its request; the API decodes the body with unknown fields rejected.
        let mut body = serde_json::Map::new();
        if let Some(enabled) = settings.enabled {
            body.insert("refresh".into(), serde_json::Value::Bool(enabled));
        }
        if let Some(interval) = settings.interval_seconds {
            body.insert("refresh_interval".into(), serde_json::json!(interval));
        }

        let url = self.crawl_url(uuid, &["refresh"], &[])?;
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        let payload = serde_json::to_vec(&serde_json::Value::Object(body))?;
        let resp = self
            .send_with_retry(Method::PATCH, url, Some(headers), Some(payload))
            .await?;
        let (status, _h, bytes) = read_response(resp).await?;
        if status != 200 {
            return Err(from_response(status, &bytes, 0, true));
        }
        Ok(CrawlerRefreshState::from_envelope(&bytes)?)
    }

    /// Read a crawl's refresh timeline, newest last.
    ///
    /// `GET /crawl/{uuid}/refresh/history` — the server keeps the 50 most
    /// recent runs; older rows are trimmed rather than paged, because the
    /// timeline exists to show recent activity. `limit` of `None` returns
    /// everything the server kept.
    pub async fn crawl_refresh_history(
        &self,
        uuid: &str,
        limit: Option<u32>,
    ) -> Result<Vec<CrawlerRefreshEntry>, ScrapflyError> {
        let mut pairs: Vec<(String, String)> = Vec::new();
        if let Some(limit) = limit {
            pairs.push(("limit".into(), limit.to_string()));
        }
        let url = self.crawl_url(uuid, &["refresh", "history"], &pairs)?;
        let mut headers = HeaderMap::new();
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        let resp = self
            .send_with_retry(Method::GET, url, Some(headers), None)
            .await?;
        let (status, _h, bytes) = read_response(resp).await?;
        if status != 200 {
            return Err(from_response(status, &bytes, 0, true));
        }
        Ok(CrawlerRefreshState::from_envelope(&bytes)?.history)
    }

    /// Cancel a crawler job.
    pub async fn crawl_cancel(&self, uuid: &str) -> Result<(), ScrapflyError> {
        let url = self.crawl_url(uuid, &["cancel"], &[])?;
        let mut headers = HeaderMap::new();
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        let resp = self
            .send_with_retry(Method::POST, url, Some(headers), None)
            .await?;
        let (status, _h, body) = read_response(resp).await?;
        if status != 200 && status != 202 {
            return Err(from_response(status, &body, 0, true));
        }
        Ok(())
    }

    /// Download a crawler artifact (WARC or HAR).
    ///
    /// The download waits at least 300s; a longer client timeout, or an
    /// injected client's own, is kept.
    pub async fn crawl_artifact(
        &self,
        uuid: &str,
        artifact_type: CrawlerArtifactType,
    ) -> Result<CrawlerArtifact, ScrapflyError> {
        let pairs: Vec<(String, String)> = vec![("type".into(), artifact_type.as_str().into())];
        let url = self.crawl_url(uuid, &["artifact"], &pairs)?;
        let mut headers = HeaderMap::new();
        // HAR is plain JSON — asking for `application/gzip` makes the server
        // gzip-wrap it, and reqwest can't auto-decode it without a matching
        // `Content-Encoding` header. Match `sdk/go/crawler.go::CrawlArtifact`
        // which sends different Accept per artifact type.
        let accept = match artifact_type {
            CrawlerArtifactType::Har => "application/json, application/octet-stream",
            CrawlerArtifactType::Warc => {
                "application/gzip, application/octet-stream, application/json"
            }
        };
        headers.insert(ACCEPT, HeaderValue::from_static(accept));
        let resp = self
            .send_with_retry_at_least(
                Method::GET,
                url,
                Some(headers),
                None,
                CRAWL_ARTIFACT_TIMEOUT,
            )
            .await?;
        let (status, _h, body) = read_response(resp).await?;
        if status != 200 {
            return Err(from_response(status, &body, 0, true));
        }
        Ok(CrawlerArtifact {
            artifact_type,
            data: body,
        })
    }

    // ==============================================================================
    // Cloud browser methods (implementations in cloud_browser.rs)
    // ==============================================================================

    /// Send a scrape, once more to the https address its host redirects it to, its key where the first request has it.
    /// Each of the two is sent again only when the connection was never made.
    async fn send_scrape(
        &self,
        method: Method,
        url: Url,
        headers: Option<HeaderMap>,
        body: Option<Vec<u8>>,
    ) -> Result<Response, ScrapflyError> {
        let headers = self.request_headers(&url, headers);
        let send = |url| {
            self.retry(
                method.clone(),
                url,
                headers.clone(),
                body.clone(),
                None,
                false,
            )
        };
        let resp = send(url.clone()).await?;
        let https = resp
            .headers()
            .get(LOCATION)
            .and_then(|location| location.to_str().ok())
            .and_then(|location| {
                let status = resp.status().as_u16();
                https_upgrade(&method, body.is_some(), status, &url, location)
            });
        let Some(https) = https else {
            return Ok(resp);
        };
        drop(resp);
        send(https).await
    }

    /// Fire a request through the retry loop.
    pub(crate) async fn send_with_retry(
        &self,
        method: Method,
        url: Url,
        headers: Option<HeaderMap>,
        body: Option<Vec<u8>>,
    ) -> Result<Response, ScrapflyError> {
        self.send_with_retry_at_least(method, url, headers, body, Duration::ZERO)
            .await
    }

    /// The timeout a request that needs `floor` is sent with: `floor` when the
    /// client's own timeout is shorter, else `None`, the client's own applying.
    fn timeout_at_least(&self, floor: Duration) -> Option<Duration> {
        match self.timeout {
            Some(timeout) if timeout < floor => Some(floor),
            _ => None,
        }
    }

    /// Fire a request through the retry loop, each try waiting at least `floor`.
    pub(crate) async fn send_with_retry_at_least(
        &self,
        method: Method,
        url: Url,
        headers: Option<HeaderMap>,
        body: Option<Vec<u8>>,
        floor: Duration,
    ) -> Result<Response, ScrapflyError> {
        let headers = self.request_headers(&url, headers);
        let timeout = self.timeout_at_least(floor);
        self.retry(method, url, headers, body, timeout, true).await
    }

    /// Fire a request that is charged each time it runs: it is sent again only when the connection was never made.
    /// Each try waits at least `floor`.
    async fn send_charged(
        &self,
        method: Method,
        url: Url,
        headers: Option<HeaderMap>,
        body: Option<Vec<u8>>,
        floor: Duration,
    ) -> Result<Response, ScrapflyError> {
        let headers = self.request_headers(&url, headers);
        let timeout = self.timeout_at_least(floor);
        self.retry(method, url, headers, body, timeout, false).await
    }

    /// Send a request with `headers` as they are, up to `DEFAULT_RETRIES` times. Unless it is `repeatable`, it is sent
    /// again only when the connection was never made. `timeout`: None for the client's own.
    async fn retry(
        &self,
        method: Method,
        url: Url,
        headers: HeaderMap,
        body: Option<Vec<u8>>,
        timeout: Option<Duration>,
        repeatable: bool,
    ) -> Result<Response, ScrapflyError> {
        let mut last_err: Option<ScrapflyError> = None;
        for attempt in 0..DEFAULT_RETRIES {
            let mut req = self.http.request(method.clone(), url.clone());
            if let Some(timeout) = timeout {
                req = req.timeout(timeout);
            }
            let hmap = headers.clone();
            if let Some(cb) = &self.on_request {
                cb(&method, &url, &hmap);
            }
            req = req.headers(hmap);
            if let Some(b) = &body {
                req = req.body(b.clone());
            }
            let send = async {
                let answer = req.send().await;
                (answer, REDIRECTED.with(std::cell::Cell::get))
            };
            let (answer, redirected) = REDIRECTED.scope(std::cell::Cell::new(false), send).await;
            match answer {
                Ok(resp) => {
                    let status = resp.status().as_u16();
                    if repeatable && (500..600).contains(&status) && attempt + 1 < DEFAULT_RETRIES {
                        last_err = Some(ScrapflyError::ApiServer(crate::error::ApiError {
                            message: "server error".into(),
                            http_status: status,
                            ..Default::default()
                        }));
                        tokio::time::sleep(DEFAULT_RETRY_DELAY).await;
                        continue;
                    }
                    return Ok(resp);
                }
                Err(e) => {
                    let connected = !e.is_connect();
                    let sent = connected || redirected;
                    // A timeout after the connection was made is returned at once, without a retry.
                    if (sent && !repeatable) || (connected && e.is_timeout()) {
                        return Err(ScrapflyError::from(e));
                    }
                    last_err = Some(ScrapflyError::from(e));
                    if attempt + 1 < DEFAULT_RETRIES {
                        tokio::time::sleep(DEFAULT_RETRY_DELAY).await;
                        continue;
                    }
                }
            }
        }
        Err(last_err.unwrap_or_else(|| ScrapflyError::Config("retry loop exhausted".into())))
    }

    /// Fire a request exactly once, no retry. For calls whose replay is not
    /// free: a refresh re-scrapes the whole site and is billable.
    pub(crate) async fn send_once(
        &self,
        method: Method,
        url: Url,
        headers: Option<HeaderMap>,
        body: Option<Vec<u8>>,
    ) -> Result<Response, ScrapflyError> {
        let hmap = self.request_headers(&url, headers);
        if let Some(cb) = &self.on_request {
            cb(&method, &url, &hmap);
        }
        let mut req = self.http.request(method, url).headers(hmap);
        if let Some(b) = body {
            req = req.body(b);
        }
        req.send().await.map_err(ScrapflyError::from)
    }

    /// Send a crawler prompt or extraction request once.
    ///
    /// Prompts can return a stream of server-sent events or a single JSON
    /// response. Extraction returns JSON. The request timeout covers the body
    /// in both formats, including the wait for the final event of a stream.
    /// Callers read the response body after this method returns.
    async fn send_prompt_stream(
        &self,
        url: Url,
        headers: HeaderMap,
        body: Vec<u8>,
    ) -> Result<Response, ScrapflyError> {
        let hmap = self.request_headers(&url, Some(headers));
        if let Some(cb) = &self.on_request {
            cb(&Method::POST, &url, &hmap);
        }
        self.http
            .request(Method::POST, url)
            .headers(hmap)
            .body(body)
            .timeout(CRAWL_PROMPT_STREAM_TIMEOUT)
            .send()
            .await
            .map_err(ScrapflyError::from)
    }

    async fn send_simple(
        &self,
        method: Method,
        url: Url,
        headers: Option<HeaderMap>,
        body: Option<Vec<u8>>,
    ) -> Result<Response, ScrapflyError> {
        let mut req = self.http.request(method.clone(), url.clone());
        let hmap = self.request_headers(&url, headers);
        if let Some(cb) = &self.on_request {
            cb(&method, &url, &hmap);
        }
        req = req.headers(hmap);
        if let Some(b) = body {
            req = req.body(b);
        }
        req.send().await.map_err(ScrapflyError::from)
    }
}

/// Drain a response into (status, headers, body bytes) and propagate
/// `Retry-After` into the retry-ms field when present.
async fn read_response(resp: Response) -> Result<(u16, HeaderMap, bytes::Bytes), ScrapflyError> {
    let status = resp.status().as_u16();
    let headers = resp.headers().clone();
    let body = resp.bytes().await.map_err(ScrapflyError::from)?;
    let _ = parse_retry_after(headers.get("retry-after").and_then(|v| v.to_str().ok()));
    Ok((status, headers, body))
}

/// Minimal RFC 2387 multipart/related parser — ported from
/// `sdk/go/crawler.go::parseMultipartRelated`.
fn parse_multipart_related(
    body: &str,
    content_type: &str,
    formats: &[&str],
) -> Result<
    std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>,
    ScrapflyError,
> {
    let mut boundary = String::new();
    for part in content_type.split(';') {
        let p = part.trim();
        if let Some(stripped) = p.strip_prefix("boundary=") {
            boundary = stripped.trim_matches('"').to_string();
            break;
        }
    }
    if boundary.is_empty() {
        return Err(ScrapflyError::UnexpectedResponseFormat(format!(
            "multipart response has no boundary in Content-Type: {}",
            content_type
        )));
    }
    let delimiter = format!("--{}", boundary);
    let mut result: std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>> =
        std::collections::BTreeMap::new();
    let segments: Vec<&str> = body.split(&delimiter as &str).collect();
    for segment in segments.iter().skip(1) {
        let mut seg = *segment;
        seg = seg.trim_start_matches("\r\n").trim_start_matches('\n');
        if seg.starts_with("--") {
            break;
        }
        seg = seg.trim_end_matches("\r\n").trim_end_matches('\n');
        let (headers_raw, part_body) = if let Some(idx) = seg.find("\r\n\r\n") {
            (&seg[..idx], &seg[idx + 4..])
        } else if let Some(idx) = seg.find("\n\n") {
            (&seg[..idx], &seg[idx + 2..])
        } else {
            continue;
        };
        let mut part_url = String::new();
        let mut explicit_format = String::new();
        let mut part_content_type = String::new();
        for line in headers_raw.split('\n') {
            let line = line.trim_end_matches('\r');
            if let Some(colon) = line.find(':') {
                let name = line[..colon].trim().to_ascii_lowercase();
                let value = line[colon + 1..].trim().to_string();
                match name.as_str() {
                    "content-location" => part_url = value,
                    "x-scrapfly-content-format" => explicit_format = value.to_ascii_lowercase(),
                    "content-type" => part_content_type = value,
                    _ => {}
                }
            }
        }
        if part_url.is_empty() {
            continue;
        }
        let mut part_format = if !explicit_format.is_empty() {
            explicit_format
        } else {
            let inferred = infer_format_from_content_type(&part_content_type);
            if inferred == "text" && formats.len() == 1 && formats[0].eq_ignore_ascii_case("axtree")
            {
                "axtree".to_string()
            } else {
                inferred
            }
        };
        if part_format.is_empty() {
            part_format = formats.first().copied().unwrap_or("html").to_string();
        }
        result
            .entry(part_url)
            .or_default()
            .insert(part_format, part_body.to_string());
    }
    Ok(result)
}

/// Which retrieval legs a crawl search runs.
///
/// `Hybrid` runs both and merges them with reciprocal rank fusion; it is the
/// server default when the mode is left unset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrawlerSearchMode {
    /// Semantic (embedding) leg only.
    Vector,
    /// Keyword (full-text) leg only.
    Fts,
    /// Both legs, merged with reciprocal rank fusion.
    Hybrid,
}

impl CrawlerSearchMode {
    /// Wire-format string.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Vector => "vector",
            Self::Fts => "fts",
            Self::Hybrid => "hybrid",
        }
    }
}

/// Fields to change on a crawl's refresh schedule, for
/// [`Client::crawl_refresh_settings`].
///
/// Every field is optional so that "leave alone" stays distinguishable from
/// "set to false" / "set to zero": turning a crawl off must keep its interval
/// for when it is turned back on.
#[derive(Debug, Clone, Default)]
pub struct CrawlRefreshSettings {
    /// Turn auto-refresh on or off.
    pub enabled: Option<bool>,
    /// Period between runs, in seconds.
    pub interval_seconds: Option<u32>,
}

/// Options for [`Client::crawls_search`]. The default sends nothing and lets
/// the server apply its own defaults for every field.
#[derive(Debug, Clone, Default)]
pub struct CrawlSearchOptions {
    /// Result cap, 1-50 (server cap). `None` = server default.
    pub limit: Option<u32>,
    /// Retrieval legs. `None` = server default (hybrid).
    pub mode: Option<CrawlerSearchMode>,
    /// Flat filter map: `url_prefix`, `host`, `source_format`,
    /// `content_type`, `http_status`, `crawler_uuid`. Filters are pushed down
    /// per crawl before its top-K, so they never cost recall. Unknown keys
    /// are rejected server-side rather than ignored.
    pub filters: Option<serde_json::Value>,
    /// Next-page token from a previous response. `None` starts page 1.
    pub cursor: Option<String>,
}

impl CrawlSearchOptions {
    fn apply(
        &self,
        body: &mut serde_json::Map<String, serde_json::Value>,
    ) -> Result<(), ScrapflyError> {
        if let Some(limit) = self.limit {
            body.insert("limit".into(), serde_json::Value::from(limit));
        }
        if let Some(mode) = self.mode {
            body.insert(
                "mode".into(),
                serde_json::Value::String(mode.as_str().to_string()),
            );
        }
        if let Some(filters) = &self.filters {
            if !filters.is_object() {
                return Err(ScrapflyError::Config(
                    "search filters must be a JSON object".into(),
                ));
            }
            body.insert("filters".into(), filters.clone());
        }
        if let Some(cursor) = &self.cursor {
            body.insert("cursor".into(), serde_json::Value::String(cursor.clone()));
        }
        Ok(())
    }
}

/// Options for [`Client::crawls_prompt`].
#[derive(Debug, Clone, Default)]
pub struct CrawlPromptOptions {
    /// Retrieval overrides. `None` uses the server's defaults.
    pub search: Option<CrawlSearchOptions>,
    /// Generation model id. `None` uses the server default.
    pub model: Option<String>,
}

/// Options for [`Client::crawls_extract`].
#[derive(Debug, Clone, Default)]
pub struct CrawlExtractOptions {
    /// Retrieval overrides. `None` uses the server's defaults.
    pub search: Option<CrawlSearchOptions>,
}

/// Set the `search` block of a prompt or an extraction. That block takes no
/// cursor: the API rejects the unknown field.
fn apply_retrieval(
    body: &mut serde_json::Map<String, serde_json::Value>,
    search: Option<&CrawlSearchOptions>,
) -> Result<(), ScrapflyError> {
    let Some(search) = search else {
        return Ok(());
    };
    if search.cursor.is_some() {
        return Err(ScrapflyError::Config(
            "cursor pages crawl search results, a prompt or an extraction takes none".into(),
        ));
    }
    let mut map = serde_json::Map::new();
    search.apply(&mut map)?;
    if !map.is_empty() {
        body.insert("search".into(), serde_json::Value::Object(map));
    }
    Ok(())
}

/// Enforce the shape both collection endpoints share: a non-empty list with
/// no duplicates. Duplicates are rejected by the API, and catching them here
/// saves a round trip that can only fail.
fn validate_crawl_ids(crawl_ids: &[String]) -> Result<(), ScrapflyError> {
    if crawl_ids.is_empty() {
        return Err(ScrapflyError::Config(
            "crawl_ids must contain at least one crawler UUID".into(),
        ));
    }
    let mut seen = std::collections::HashSet::with_capacity(crawl_ids.len());
    for id in crawl_ids {
        if id.is_empty() {
            return Err(ScrapflyError::Config(
                "crawl_ids contains an empty crawler UUID".into(),
            ));
        }
        if !seen.insert(id.as_str()) {
            return Err(ScrapflyError::Config(format!(
                "crawl_ids contains duplicate crawler UUID {id}"
            )));
        }
    }
    Ok(())
}

/// Buffered SSE decoder state for the `/crawl/prompt` body.
struct PromptStreamState {
    body: std::pin::Pin<Box<dyn Stream<Item = Result<bytes::Bytes, reqwest::Error>> + Send>>,
    /// Undecoded tail: a UTF-8 character or an SSE line can straddle chunks.
    buffer: Vec<u8>,
    event: String,
    data: Vec<String>,
    pending: std::collections::VecDeque<Result<CrawlerPromptEvent, ScrapflyError>>,
    finished: bool,
}

/// Decode the `POST /crawl/prompt` SSE body into typed frames.
///
/// Only `event:` and `data:` lines matter; `:keepalive` comment frames exist
/// to keep intermediaries from closing an idle connection and carry nothing.
/// Token payloads are JSON strings; every other frame is a JSON object.
fn crawler_prompt_stream(
    resp: Response,
) -> impl Stream<Item = Result<CrawlerPromptEvent, ScrapflyError>> {
    let state = PromptStreamState {
        body: Box::pin(resp.bytes_stream()),
        buffer: Vec::new(),
        event: String::new(),
        data: Vec::new(),
        pending: std::collections::VecDeque::new(),
        finished: false,
    };

    futures_util::stream::unfold(state, |mut st| async move {
        loop {
            if let Some(item) = st.pending.pop_front() {
                return Some((item, st));
            }
            if st.finished {
                return None;
            }
            match st.body.next().await {
                Some(Ok(chunk)) => {
                    st.buffer.extend_from_slice(&chunk);
                    drain_prompt_frames(&mut st);
                }
                Some(Err(e)) => {
                    st.finished = true;
                    st.pending.push_back(Err(ScrapflyError::from(e)));
                }
                None => {
                    st.finished = true;
                    st.pending.push_back(Err(ScrapflyError::Api(ApiError {
                        code: "ERR::CRAWLER::PROMPT_GENERATION_FAILED".into(),
                        message: "prompt stream ended before the done frame".into(),
                        http_status: 200,
                        ..Default::default()
                    })));
                }
            }
        }
    })
}

/// Pull every complete line out of the buffer and push decoded frames onto
/// `pending`. Only a blank line completes a frame; an unfinished tail at EOF
/// cannot turn an interrupted response into a successful result.
fn drain_prompt_frames(st: &mut PromptStreamState) {
    while let Some(idx) = st.buffer.iter().position(|b| *b == b'\n') {
        let raw: Vec<u8> = st.buffer.drain(..=idx).collect();
        let line = String::from_utf8_lossy(&raw[..raw.len() - 1])
            .trim_end_matches('\r')
            .to_string();
        handle_prompt_line(st, &line);
        if st.finished {
            break;
        }
    }
}

fn handle_prompt_line(st: &mut PromptStreamState, line: &str) {
    if line.starts_with(':') {
        return;
    }
    // A blank line terminates a frame.
    if line.is_empty() {
        flush_prompt_frame(st);
        return;
    }
    if let Some(rest) = line.strip_prefix("event:") {
        st.event = rest.trim().to_string();
    } else if let Some(rest) = line.strip_prefix("data:") {
        st.data
            .push(rest.strip_prefix(' ').unwrap_or(rest).to_string());
    }
}

fn flush_prompt_frame(st: &mut PromptStreamState) {
    if st.event.is_empty() || st.data.is_empty() {
        st.event.clear();
        st.data.clear();
        return;
    }
    let raw = st.data.join("\n");
    let event = std::mem::take(&mut st.event);
    st.data.clear();

    let decoded = match event.as_str() {
        "token" => {
            // A server sending bare text instead of a JSON string is still
            // sending a token; do not drop the answer over the quoting.
            let token = serde_json::from_str::<String>(&raw).unwrap_or_else(|_| raw.clone());
            Ok(CrawlerPromptEvent::Token(token))
        }
        "source" => serde_json::from_str::<CrawlerPromptSource>(&raw)
            .map(CrawlerPromptEvent::Source)
            .map_err(ScrapflyError::Json),
        "done" => serde_json::from_str::<CrawlerPromptDone>(&raw)
            .map(CrawlerPromptEvent::Done)
            .map_err(ScrapflyError::Json),
        "error" => {
            let payload: serde_json::Value =
                serde_json::from_str(&raw).unwrap_or(serde_json::Value::Null);
            Err(ScrapflyError::Api(ApiError {
                code: payload
                    .get("code")
                    .and_then(|v| v.as_str())
                    .unwrap_or("ERR::CRAWLER::UNKNOWN")
                    .to_string(),
                message: payload
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or(raw.as_str())
                    .to_string(),
                http_status: 200,
                ..Default::default()
            }))
        }
        _ => return,
    };
    if matches!(&decoded, Ok(CrawlerPromptEvent::Done(_)) | Err(_)) {
        st.finished = true;
    }
    st.pending.push_back(decoded);
}

fn infer_format_from_content_type(ct: &str) -> String {
    let lc = ct
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match lc.as_str() {
        "text/html" => "html".into(),
        "text/markdown" => "markdown".into(),
        "text/plain" => "text".into(),
        "application/json" => "json".into(),
        _ => String::new(),
    }
}

/// One config of a batch: its scrape params without `key` (the batch's request carries it), plus what a single scrape
/// sends as the request itself. The API reads `method` and `body` from a batch entry and runs a GET without them.
fn batch_entry(cfg: &ScrapeConfig) -> Result<HashMap<String, String>, ScrapflyError> {
    let mut entry: HashMap<String, String> = cfg
        .to_query_pairs()?
        .into_iter()
        .filter(|(k, _)| k != "key")
        .collect();
    entry.insert(
        "method".into(),
        cfg.method.unwrap_or(HttpMethod::Get).as_str().into(),
    );
    if let Some(body) = &cfg.body {
        entry.insert("body".into(), body.clone());
    }

    Ok(entry)
}

#[cfg(test)]
mod batch_entry_tests {
    use super::*;

    #[test]
    fn a_batch_entry_carries_its_method_and_body() {
        let post = ScrapeConfig::builder("https://web-scraping.dev/api")
            .method(HttpMethod::Post)
            .body(r#"{"q":1}"#)
            .header("content-type", "application/json")
            .correlation_id("post")
            .build()
            .unwrap();
        let entry = batch_entry(&post).unwrap();
        assert_eq!(entry.get("method").map(String::as_str), Some("POST"));
        assert_eq!(entry.get("body").map(String::as_str), Some(r#"{"q":1}"#));
        assert!(!entry.contains_key("key"));

        let get = ScrapeConfig::builder("https://web-scraping.dev/page")
            .correlation_id("get")
            .build()
            .unwrap();
        let entry = batch_entry(&get).unwrap();
        assert_eq!(entry.get("method").map(String::as_str), Some("GET"));
        assert!(!entry.contains_key("body"));
    }
}

#[cfg(test)]
mod test_server {
    use std::borrow::Cow;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// What the test server does with a request it read.
    #[derive(Clone)]
    pub(super) enum Answer {
        /// Nothing: the request hangs.
        Hold,
        /// It closes the connection without an answer.
        Close,
        /// It writes these bytes after this delay.
        Reply(Duration, Cow<'static, [u8]>),
    }

    /// The head of the request of each connection, empty until it is read.
    #[derive(Clone, Default)]
    pub(super) struct Requests(Arc<Mutex<Vec<String>>>);

    impl Requests {
        pub(super) fn count(&self) -> usize {
            self.0.lock().unwrap().len()
        }

        pub(super) fn heads(&self) -> Vec<String> {
            self.0.lock().unwrap().clone()
        }
    }

    /// Records every connection, then answers the request it reads.
    pub(super) async fn serve(answer: Answer) -> (String, Requests) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let requests = Requests::default();
        let seen = requests.clone();
        tokio::spawn(async move {
            loop {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (answer, seen) = (answer.clone(), seen.clone());
                let index = seen.count();
                seen.0.lock().unwrap().push(String::new());
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let read = sock.read(&mut buf).await.unwrap_or(0);
                    seen.0.lock().unwrap()[index] =
                        String::from_utf8_lossy(&buf[..read]).into_owned();
                    match answer {
                        Answer::Hold => tokio::time::sleep(Duration::from_secs(30)).await,
                        Answer::Close => drop(sock),
                        Answer::Reply(delay, bytes) => {
                            tokio::time::sleep(delay).await;
                            let _ = sock.write_all(&bytes).await;
                        }
                    }
                });
            }
        });
        (format!("http://{addr}"), requests)
    }
}

#[cfg(test)]
mod timeout_tests {
    use super::test_server::{serve, Answer};
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    const BAD_GATEWAY: &[u8] =
        b"HTTP/1.1 502 Bad Gateway\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
    const BAD_REQUEST: &[u8] = b"HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}";
    const UNBLOCK_SESSION_LOST: &[u8] = b"HTTP/1.1 500 Internal Server Error\r\ncontent-type: application/json\r\ncontent-length: 103\r\nconnection: close\r\n\r\n{\"code\":\"ERR::BROWSER::UNBLOCK_SESSION_LOST\",\"message\":\"The browser session was lost\",\"retryable\":true}";
    const UNBLOCK_FAILED: &[u8] = b"HTTP/1.1 503 Service Unavailable\r\ncontent-type: application/json\r\ncontent-length: 100\r\nconnection: close\r\n\r\n{\"code\":\"ERR::BROWSER::UNBLOCK_FAILED\",\"message\":\"The page could not be unblocked\",\"retryable\":true}";

    fn client(host: &str, timeout: Duration) -> Client {
        Client::builder()
            .api_key("key")
            .host(host)
            .cloud_browser_host(host)
            .timeout(timeout)
            .build()
            .unwrap()
    }

    fn scrape_config() -> ScrapeConfig {
        ScrapeConfig::builder("https://web-scraping.dev/product/1")
            .build()
            .unwrap()
    }

    fn is_timeout(err: &ScrapflyError) -> bool {
        matches!(err, ScrapflyError::Transport(e) if e.is_timeout())
    }

    #[tokio::test(start_paused = true)]
    async fn a_scrape_tried_again_waits_one_retry_delay_between_tries() {
        let refused = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            format!("http://{}", listener.local_addr().unwrap())
        };
        let tries = Arc::new(AtomicUsize::new(0));
        let counter = tries.clone();
        let client = Client::builder()
            .api_key("key")
            .host(refused)
            // Its only timers are the retry delays, so the paused clock moves by them alone.
            .http_client(
                reqwest::Client::builder()
                    .pool_idle_timeout(None)
                    .build()
                    .unwrap(),
            )
            .on_request(Arc::new(move |_: &Method, _: &Url, _: &HeaderMap| {
                counter.fetch_add(1, Ordering::SeqCst);
            }))
            .build()
            .unwrap();
        let started = tokio::time::Instant::now();

        let err = client.scrape(&scrape_config()).await.unwrap_err();

        assert_eq!(tries.load(Ordering::SeqCst), 3, "tries, {err}");
        assert_eq!(started.elapsed(), Duration::from_secs(2), "waits");
    }

    #[tokio::test]
    async fn a_scrape_whose_connect_timed_out_is_tried_again() {
        // A listener whose accept queue is full drops the SYN of a new connect, which then hangs.
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let listener = socket.listen(1).unwrap();
        let addr = listener.local_addr().unwrap();
        let mut queued = Vec::new();
        while let Ok(Ok(stream)) = tokio::time::timeout(
            Duration::from_millis(200),
            tokio::net::TcpStream::connect(addr),
        )
        .await
        {
            queued.push(stream);
        }
        let tries = Arc::new(AtomicUsize::new(0));
        let counter = tries.clone();
        let client = Client::builder()
            .api_key("key")
            .host(format!("http://{addr}"))
            .http_client(
                reqwest::Client::builder()
                    .connect_timeout(Duration::from_millis(100))
                    .build()
                    .unwrap(),
            )
            .on_request(Arc::new(move |_: &Method, _: &Url, _: &HeaderMap| {
                counter.fetch_add(1, Ordering::SeqCst);
            }))
            .build()
            .unwrap();

        let err = client.scrape(&scrape_config()).await.unwrap_err();

        assert!(
            matches!(err, ScrapflyError::Transport(ref e) if e.is_connect() && e.is_timeout()),
            "{err}"
        );
        assert_eq!(tries.load(Ordering::SeqCst), 3);
        drop(queued);
    }

    /// A charged call whose followed redirect leads to a refused connection was sent: it is not sent again. A read is.
    #[tokio::test]
    async fn redirect_to_refused_connection() {
        let refused = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap()
        };
        let redirect = format!("HTTP/1.1 307 Temporary Redirect\r\nlocation: http://{refused}/next\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
        let mut sends = Vec::new();

        for call in [
            ReplayCall::Screenshot,
            ReplayCall::Extract,
            ReplayCall::CrawlsSearch,
            ReplayCall::SessionRead,
        ] {
            let answer = Answer::Reply(Duration::ZERO, redirect.clone().into_bytes().into());
            let (host, requests) = serve(answer).await;
            call.error(&client(&host, Duration::from_secs(30))).await;
            sends.push(requests.count());
        }

        assert_eq!(sends, [1, 1, 1, DEFAULT_RETRIES]);
    }

    /// A request that timed out after the connection was made is sent once, a read too.
    #[tokio::test]
    async fn answer_timeout() {
        let (host, hits) = serve(Answer::Hold).await;
        let client = client(&host, Duration::from_millis(200));

        let scrape = client.scrape(&scrape_config()).await.unwrap_err();
        let read = client.cloud_browser_session("s").await.unwrap_err();

        assert!(is_timeout(&scrape), "{scrape}");
        assert!(is_timeout(&read), "{read}");
        assert_eq!(hits.count(), 2);
    }

    const SESSION_NOT_FOUND: &[u8] = b"HTTP/1.1 404 Not Found\r\ncontent-type: application/json\r\ncontent-length: 48\r\nconnection: close\r\n\r\n{\"error\":\"Session not found or already stopped\"}";

    fn cloud_browser_client(host: String) -> Client {
        Client::builder()
            .api_key("key")
            .cloud_browser_host(host)
            .build()
            .unwrap()
    }

    const TRUNCATED_ANSWER: &[u8] = b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 10\r\nconnection: close\r\n\r\n{\"run_id\":";

    /// Whether an error names the failure it came from.
    type SaysWhy = fn(&ScrapflyError) -> bool;

    #[tokio::test]
    async fn a_failed_cloud_browser_call_says_why() {
        let failures: [(&str, &[u8], SaysWhy); 2] = [
            ("an unknown id", SESSION_NOT_FOUND, |err| {
                matches!(err, ScrapflyError::ApiClient(e)
                    if e.http_status == 404 && e.message == "Session not found or already stopped")
            }),
            ("a truncated answer", TRUNCATED_ANSWER, |err| {
                matches!(err, ScrapflyError::Json(_))
            }),
        ];
        for (failure, answer, says_why) in failures {
            let (host, _) = serve(Answer::Reply(Duration::ZERO, answer.into())).await;
            let client = cloud_browser_client(host);

            let rows = [
                (
                    "session",
                    client.cloud_browser_session("checkout-flow").await.err(),
                ),
                (
                    "run info",
                    client.cloud_browser_run_info("run-1").await.err(),
                ),
                (
                    "run stop",
                    client.cloud_browser_run_stop("run-1").await.err(),
                ),
            ];

            for (name, err) in rows {
                match err {
                    Some(err) => assert!(says_why(&err), "{failure}, {name}: {err:?}"),
                    None => panic!("{failure}, {name}: no error"),
                }
            }
        }
    }

    /// A call whose sends a test counts.
    #[derive(Clone, Copy)]
    enum ReplayCall {
        Scrape,
        ScrapeProxified,
        Screenshot,
        Extract,
        CrawlsSearch,
        CrawlCreate,
        CrawlCreateUrlList,
        Unblock,
        SessionStop,
        RunStop,
        SessionRead,
        RunInfoRead,
        ExtensionUpload,
        ExtensionDelete,
        VaultCreate,
        VaultUpdate,
        VaultDelete,
        VaultRotate,
        VaultItemCreate,
        VaultItemUpdate,
        VaultItemDelete,
        ServiceLink,
        ServiceUpdate,
        ServiceUnlink,
        ServiceSync,
        ServiceTest,
    }

    impl ReplayCall {
        /// The error the call returns from `client`.
        async fn error(self, client: &Client) -> ScrapflyError {
            match self {
                Self::Scrape => client.scrape(&scrape_config()).await.unwrap_err(),
                Self::ScrapeProxified => {
                    match client.scrape_proxified(&scrape_config()).await {
                        // It returns an answer with no reject code as it is.
                        Ok(resp) => {
                            let status = resp.status().as_u16();
                            from_response(status, &resp.bytes().await.unwrap(), 0, false)
                        }
                        Err(err) => err,
                    }
                }
                Self::Screenshot => client
                    .screenshot(
                        &ScreenshotConfig::builder("https://web-scraping.dev/product/1")
                            .build()
                            .unwrap(),
                    )
                    .await
                    .unwrap_err(),
                Self::Extract => client
                    .extract(
                        &ExtractionConfig::builder(b"<h1>Product</h1>".to_vec(), "text/html")
                            .extraction_prompt("the product name")
                            .build()
                            .unwrap(),
                    )
                    .await
                    .unwrap_err(),
                Self::CrawlsSearch => client
                    .crawls_search(&["crawl-1".to_string()], "product", None)
                    .await
                    .unwrap_err(),
                Self::CrawlCreate => client
                    .start_crawl(
                        &CrawlerConfig::builder("https://web-scraping.dev/products")
                            .build()
                            .unwrap(),
                    )
                    .await
                    .unwrap_err(),
                Self::CrawlCreateUrlList => client
                    .start_crawl(
                        &CrawlerConfig::builder_url_list(["https://web-scraping.dev/product/1"])
                            .build()
                            .unwrap(),
                    )
                    .await
                    .unwrap_err(),
                Self::Unblock => client
                    .cloud_browser_unblock(&crate::cloud_browser::UnblockConfig {
                        url: "https://web-scraping.dev".into(),
                        ..Default::default()
                    })
                    .await
                    .unwrap_err(),
                Self::SessionStop => client
                    .cloud_browser_session_stop("checkout-flow")
                    .await
                    .unwrap_err(),
                Self::RunStop => client.cloud_browser_run_stop("run-1").await.unwrap_err(),
                Self::SessionRead => client
                    .cloud_browser_session("checkout-flow")
                    .await
                    .unwrap_err(),
                Self::RunInfoRead => client.cloud_browser_run_info("run-1").await.unwrap_err(),
                Self::ExtensionUpload => client
                    .cloud_browser_extension_upload(
                        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"),
                    )
                    .await
                    .unwrap_err(),
                Self::ExtensionDelete => client
                    .cloud_browser_extension_delete("extension-1")
                    .await
                    .unwrap_err(),
                Self::VaultCreate => client
                    .cloud_browser_vault_create("vault", None)
                    .await
                    .unwrap_err(),
                Self::VaultUpdate => client
                    .cloud_browser_vault_update("vault-1", Some("renamed"), None)
                    .await
                    .unwrap_err(),
                Self::VaultDelete => client
                    .cloud_browser_vault_delete("vault-1")
                    .await
                    .unwrap_err(),
                Self::VaultRotate => client
                    .cloud_browser_vault_rotate("vault-1", "vault-key")
                    .await
                    .unwrap_err(),
                Self::VaultItemCreate => client
                    .cloud_browser_vault_item_create(
                        "vault-1",
                        "vault-key",
                        serde_json::json!({"type": "password", "label": "login"}),
                    )
                    .await
                    .unwrap_err(),
                Self::VaultItemUpdate => client
                    .cloud_browser_vault_item_update(
                        "vault-1",
                        "item-1",
                        None,
                        serde_json::json!({"label": "login"}),
                    )
                    .await
                    .unwrap_err(),
                Self::VaultItemDelete => client
                    .cloud_browser_vault_item_delete("vault-1", "item-1")
                    .await
                    .unwrap_err(),
                Self::ServiceLink => client
                    .cloud_browser_vault_service_link(
                        "vault-1",
                        "vault-key",
                        crate::enums::VaultLinkedService::OnePassword,
                        "token",
                        serde_json::json!({"vault_name": "Scrapfly"}),
                    )
                    .await
                    .unwrap_err(),
                Self::ServiceUpdate => client
                    .cloud_browser_vault_service_update(
                        "vault-1",
                        None,
                        None,
                        Some(serde_json::json!({"sync_mode": "manual"})),
                    )
                    .await
                    .unwrap_err(),
                Self::ServiceUnlink => client
                    .cloud_browser_vault_service_unlink("vault-1", true)
                    .await
                    .unwrap_err(),
                Self::ServiceSync => client
                    .cloud_browser_vault_service_sync("vault-1", "vault-key")
                    .await
                    .unwrap_err(),
                Self::ServiceTest => client
                    .cloud_browser_vault_service_test("vault-1", "vault-key", None, None)
                    .await
                    .unwrap_err(),
            }
        }
    }

    /// A call whose replay is not free is sent once: a scrape, a screenshot, an extraction, a search, a crawl create,
    /// an unblock, a stop, and each create, delete, rotate, link, unlink and sync. A read, a PATCH, which sets the same
    /// fields again, and a service test, which reads, are tried again on a 5xx and on a closed connection,
    /// `DEFAULT_RETRIES` times, a retry delay apart. Each returns the error of its last answer.
    #[tokio::test(start_paused = true)]
    async fn a_call_is_sent_as_often_as_its_replay_allows() {
        use ReplayCall::*;
        // The answers each call meets, with the error's status and code; `None`: a transport error.
        let failures = [
            (
                "a bad gateway",
                Answer::Reply(Duration::ZERO, BAD_GATEWAY.into()),
                Some((502, "")),
            ),
            ("a connection closed", Answer::Close, None),
        ];
        // Each call, and how many times it is sent on each of those answers.
        let calls = [
            ("a scrape", Scrape, 1),
            ("a proxified scrape", ScrapeProxified, 1),
            ("a screenshot", Screenshot, 1),
            ("an extraction", Extract, 1),
            ("a crawl search", CrawlsSearch, 1),
            ("a crawl create", CrawlCreate, 1),
            ("a crawl create with a URL list", CrawlCreateUrlList, 1),
            ("an unblock", Unblock, 1),
            ("a session stop", SessionStop, 1),
            ("a run stop", RunStop, 1),
            ("an extension upload", ExtensionUpload, 1),
            ("an extension delete", ExtensionDelete, 1),
            ("a vault create", VaultCreate, 1),
            ("a vault delete", VaultDelete, 1),
            ("a vault rotate", VaultRotate, 1),
            ("a vault item create", VaultItemCreate, 1),
            ("a vault item delete", VaultItemDelete, 1),
            ("a service link", ServiceLink, 1),
            ("a service unlink", ServiceUnlink, 1),
            ("a service sync", ServiceSync, 1),
            ("a session read", SessionRead, 3),
            ("a run info read", RunInfoRead, 3),
            ("a vault update", VaultUpdate, 3),
            ("a vault item update", VaultItemUpdate, 3),
            ("a service update", ServiceUpdate, 3),
            ("a service test", ServiceTest, 3),
        ];
        let rows = calls
            .into_iter()
            .flat_map(|(call_name, call, sends)| {
                failures
                    .clone()
                    .into_iter()
                    .map(move |(answer_name, answer, expected)| {
                        (
                            format!("{call_name}, {answer_name}"),
                            call,
                            answer,
                            sends,
                            expected,
                        )
                    })
            })
            .chain([
                (
                    "an unblock, a session lost".to_string(),
                    Unblock,
                    Answer::Reply(Duration::ZERO, UNBLOCK_SESSION_LOST.into()),
                    1,
                    Some((500, "ERR::BROWSER::UNBLOCK_SESSION_LOST")),
                ),
                (
                    "an unblock that failed".to_string(),
                    Unblock,
                    Answer::Reply(Duration::ZERO, UNBLOCK_FAILED.into()),
                    1,
                    Some((503, "ERR::BROWSER::UNBLOCK_FAILED")),
                ),
            ]);
        for (name, call, answer, sends, expected) in rows {
            let (host, hits) = serve(answer).await;
            // Counts the on_request calls whose headers carry the SDK's User-Agent.
            let hooked = Arc::new(AtomicUsize::new(0));
            let counter = hooked.clone();
            let client = Client::builder()
                .api_key("key")
                .host(host.clone())
                .cloud_browser_host(host)
                // Its only timers are the retry delays, so the paused clock moves by them alone.
                .http_client(
                    reqwest::Client::builder()
                        .pool_idle_timeout(None)
                        .build()
                        .unwrap(),
                )
                .on_request(Arc::new(move |_: &Method, _: &Url, h: &HeaderMap| {
                    if h.get(USER_AGENT).and_then(|v| v.to_str().ok()) == Some(SDK_USER_AGENT) {
                        counter.fetch_add(1, Ordering::SeqCst);
                    }
                }))
                .build()
                .unwrap();

            let started = tokio::time::Instant::now();

            let err = call.error(&client).await;

            let waited = Duration::from_secs(sends as u64 - 1);
            assert_eq!(started.elapsed(), waited, "{name}: waits");
            assert_eq!(hits.count(), sends, "{name}: sends");
            assert_eq!(hooked.load(Ordering::SeqCst), sends, "{name}: on_request");
            match (expected, &err) {
                (Some(want), ScrapflyError::ApiServer(e)) => {
                    assert_eq!((e.http_status, e.code.as_str()), want, "{name}")
                }
                (None, ScrapflyError::Transport(_)) => {}
                _ => panic!("{name}: {err:?}"),
            }
        }
    }

    #[tokio::test]
    async fn each_call_waits_for_the_timeout_of_its_api() {
        let (host, _) = serve(Answer::Reply(Duration::from_secs(1), BAD_REQUEST.into())).await;
        let short = client(&host, Duration::from_millis(200));
        let injected = Client::builder()
            .api_key("key")
            .host(&host)
            .http_client(
                reqwest::Client::builder()
                    .timeout(Duration::from_millis(200))
                    .build()
                    .unwrap(),
            )
            .build()
            .unwrap();
        let screenshot = ScreenshotConfig::builder("https://web-scraping.dev/product/1")
            .build()
            .unwrap();
        let extraction =
            ExtractionConfig::builder(b"<h1>Box of Chocolate Candy</h1>".to_vec(), "text/html")
                .extraction_prompt("the product name")
                .build()
                .unwrap();

        let rows = [
            ("a scrape", short.scrape(&scrape_config()).await.err(), true),
            (
                "a screenshot",
                short.screenshot(&screenshot).await.err(),
                true,
            ),
            (
                "an extraction",
                short.extract(&extraction).await.err(),
                false,
            ),
            (
                "a crawl artifact",
                short
                    .crawl_artifact("crawl-1", CrawlerArtifactType::Warc)
                    .await
                    .err(),
                false,
            ),
            (
                "an extraction on an injected client",
                injected.extract(&extraction).await.err(),
                true,
            ),
        ];

        for (name, err, timed_out) in rows {
            let err = err.unwrap_or_else(|| panic!("{name}: the call succeeded"));
            assert_eq!(is_timeout(&err), timed_out, "{name}: {err}");
        }
    }

    #[test]
    fn a_request_is_sent_with_the_timeout_its_api_needs() {
        let builder = || Client::builder().api_key("key");
        let default = builder().build().unwrap();
        let longer = builder().timeout(Duration::from_secs(600)).build().unwrap();

        // The request's own timeout; `None`: its client's applies.
        let rows = [
            (
                "an extraction on the default client",
                default.timeout_at_least(EXTRACTION_TIMEOUT),
                Some(165),
            ),
            (
                "a crawl artifact on the default client",
                default.timeout_at_least(CRAWL_ARTIFACT_TIMEOUT),
                Some(300),
            ),
            (
                "an extraction under a longer client timeout",
                longer.timeout_at_least(EXTRACTION_TIMEOUT),
                None,
            ),
            (
                "a crawl artifact under a longer client timeout",
                longer.timeout_at_least(CRAWL_ARTIFACT_TIMEOUT),
                None,
            ),
            (
                "a call that needs 160s on the default client",
                default.timeout_at_least(Duration::from_secs(160)),
                None,
            ),
            (
                "a call that needs 161s on the default client",
                default.timeout_at_least(Duration::from_secs(161)),
                Some(161),
            ),
        ];

        for (name, timeout, want) in rows {
            assert_eq!(timeout, want.map(Duration::from_secs), "{name}");
        }
    }

    #[tokio::test]
    async fn crawl_contents_batch_invalid_utf8() {
        const BODY: &[u8] = b"--b1\r\nContent-Type: text/markdown\r\nContent-Location: https://web-scraping.dev/a\r\n\r\ncaf\xe9\r\n--b1\r\nContent-Type: text/markdown\r\nContent-Location: https://web-scraping.dev/b\r\n\r\ncaf\xc3\xa9\r\n--b1--\r\n";
        let head = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: multipart/related; boundary=b1\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            BODY.len()
        );
        let answer = [head.as_bytes(), BODY].concat();
        let (host, _) = serve(Answer::Reply(Duration::ZERO, answer.into())).await;
        let client = Client::builder()
            .api_key("INVENTED")
            .host(host)
            .build()
            .unwrap();
        let urls = ["a", "b"].map(|page| format!("https://web-scraping.dev/{page}"));

        let pages = client
            .crawl_contents_batch(
                "crawl-1",
                &urls,
                &[crate::enums::CrawlerContentFormat::Markdown],
            )
            .await
            .unwrap();

        let texts: Vec<&str> = pages
            .values()
            .map(|page| page["markdown"].as_str())
            .collect();
        assert_eq!(texts, ["caf\u{fffd}", "caf\u{e9}"]);
    }

    #[test]
    fn multipart_related_distinguishes_axtree_from_text() {
        let body = "--b1\r\nContent-Type: text/plain\r\nContent-Location: https://web-scraping.dev/products\r\nX-Scrapfly-Content-Format: axtree\r\n\r\nh1: Products\r\n--b1\r\nContent-Type: text/plain\r\nContent-Location: https://web-scraping.dev/products\r\nX-Scrapfly-Content-Format: text\r\n\r\nProducts\r\n--b1--\r\n";
        let parsed =
            parse_multipart_related(body, "multipart/related; boundary=b1", &["axtree", "text"])
                .expect("parse multipart");
        let page = parsed
            .get("https://web-scraping.dev/products")
            .expect("page present");
        assert_eq!(page.get("axtree").map(String::as_str), Some("h1: Products"));
        assert_eq!(page.get("text").map(String::as_str), Some("Products"));

        let fallback_body = "--b1\r\nContent-Type: text/plain\r\nContent-Location: https://web-scraping.dev/products\r\n\r\nh1: Products\r\n--b1--\r\n";
        let fallback =
            parse_multipart_related(fallback_body, "multipart/related; boundary=b1", &["axtree"])
                .expect("parse fallback");
        let fallback_page = fallback
            .get("https://web-scraping.dev/products")
            .expect("fallback page");
        assert_eq!(
            fallback_page.get("axtree").map(String::as_str),
            Some("h1: Products")
        );
        assert!(!fallback_page.contains_key("text"));
    }
}

#[cfg(test)]
mod redirect_tests {
    use super::test_server::{serve, Answer, Requests};
    use super::*;

    fn answer(status: &str, headers: &str, body: &str) -> Answer {
        let answer = format!(
            "HTTP/1.1 {status}\r\n{headers}content-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        Answer::Reply(Duration::ZERO, answer.into_bytes().into())
    }

    fn client(host: &str) -> Client {
        Client::builder()
            .api_key("INVENTED")
            .host(host)
            .build()
            .unwrap()
    }

    fn scrape_config(method: HttpMethod) -> ScrapeConfig {
        ScrapeConfig::builder("https://web-scraping.dev/")
            .method(method)
            .build()
            .unwrap()
    }

    /// An API that answers 302 to a second server, on another host name: its host, that server's address and what it received.
    async fn redirecting() -> (String, String, Requests) {
        let (site, requests) = serve(answer("200 OK", "", "{}")).await;
        let location = format!("{}/next", site.replace("127.0.0.1", "localhost"));
        let redirect = answer("302 Found", &format!("location: {location}\r\n"), "");
        (serve(redirect).await.0, location, requests)
    }

    #[tokio::test]
    async fn scrape_redirect() {
        let (host, location, requests) = redirecting().await;

        for prefix in ["", "/gateway"] {
            let client = client(&format!("{host}{prefix}"));
            let head = client
                .scrape(&scrape_config(HttpMethod::Head))
                .await
                .unwrap();
            let proxified = client
                .scrape_proxified(&scrape_config(HttpMethod::Get))
                .await
                .unwrap();
            let get = client
                .scrape(&scrape_config(HttpMethod::Get))
                .await
                .unwrap_err();

            assert_eq!(head.result.status_code, 302);
            assert_eq!(head.result.response_headers["location"], location);
            assert_eq!(proxified.status().as_u16(), 302);
            assert_eq!(proxified.headers()["location"], location);
            assert!(
                matches!(&get, ScrapflyError::UnhandledApiResponse(e) if e.http_status == 302),
                "{get:?}"
            );
        }
        assert_eq!(requests.count(), 0, "requests to the redirect");
    }

    #[test]
    fn https_upgrade_address() {
        let asked = "http://api.web-scraping.dev/scrape?key=a&url=b";
        let https = "https://api.web-scraping.dev/scrape?key=a&url=b";
        let (get, head, post, delete) = (Method::GET, Method::HEAD, Method::POST, Method::DELETE);
        for (name, method, body, status, asked, to, want) in [
            ("308", &post, true, 308, asked, https, true),
            ("307", &post, true, 307, asked, https, true),
            ("get 301", &get, false, 301, asked, https, true),
            ("head 302", &head, false, 302, asked, https, true),
            ("get 303", &get, false, 303, asked, https, true),
            ("get body 301", &get, true, 301, asked, https, false),
            ("delete 301", &delete, false, 301, asked, https, false),
            ("201", &get, false, 201, asked, https, false),
            (
                "standard ports",
                &get,
                false,
                308,
                "http://web-scraping.dev:80/",
                "https://web-scraping.dev:443/",
                true,
            ),
            ("same scheme", &get, false, 308, asked, asked, false),
            ("https to http", &get, false, 308, https, asked, false),
            ("https to https", &get, false, 308, https, https, false),
            ("malformed", &get, false, 308, asked, "https://[bad", false),
            (
                "relative",
                &get,
                false,
                308,
                asked,
                "/scrape?key=a&url=b",
                false,
            ),
            (
                "host",
                &get,
                false,
                308,
                asked,
                "https://web-scraping.dev/scrape?key=a&url=b",
                false,
            ),
            (
                "path",
                &get,
                false,
                308,
                asked,
                "https://api.web-scraping.dev/next?key=a&url=b",
                false,
            ),
            (
                "path escape",
                &get,
                false,
                308,
                asked,
                "https://api.web-scraping.dev/scr%61pe?key=a&url=b",
                false,
            ),
            (
                "query",
                &get,
                false,
                308,
                asked,
                "https://api.web-scraping.dev/scrape?key=a",
                false,
            ),
            (
                "query escape",
                &get,
                false,
                308,
                asked,
                "https://api.web-scraping.dev/scrape?key=%61&url=b",
                false,
            ),
            (
                "fragment",
                &get,
                false,
                308,
                asked,
                "https://api.web-scraping.dev/scrape?key=a&url=b#c",
                false,
            ),
            (
                "user",
                &get,
                false,
                308,
                asked,
                "https://user@api.web-scraping.dev/scrape?key=a&url=b",
                false,
            ),
            (
                "password",
                &get,
                false,
                308,
                asked,
                "https://:pass@api.web-scraping.dev/scrape?key=a&url=b",
                false,
            ),
            (
                "port",
                &get,
                false,
                308,
                asked,
                "https://api.web-scraping.dev:8443/scrape?key=a&url=b",
                false,
            ),
            (
                "asked port",
                &get,
                false,
                308,
                "http://web-scraping.dev:8080/",
                "https://web-scraping.dev/",
                false,
            ),
            (
                "port kept",
                &get,
                false,
                308,
                "http://web-scraping.dev:8080/",
                "https://web-scraping.dev:8080/",
                false,
            ),
        ] {
            let asked = Url::parse(asked).unwrap();

            let address = https_upgrade(method, body, status, &asked, to);

            assert_eq!(address, want.then(|| Url::parse(to).unwrap()), "{name}");
        }
    }

    /// An HTTP client that follows no redirect and sends every request to `proxy`.
    fn proxied_http_client(proxy: &str) -> reqwest::Client {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .proxy(reqwest::Proxy::all(proxy).unwrap())
            .build()
            .unwrap()
    }

    /// The user of the host goes with the scrape to the https address, which the host answers without it.
    #[test]
    fn https_upgrade_user() {
        let asked = Url::parse("http://user:pass@web-scraping.dev/scrape?key=a").unwrap();
        let location = "https://web-scraping.dev/scrape?key=a";

        let https = https_upgrade(&Method::GET, false, 308, &asked, location).unwrap();

        assert_eq!(
            https.as_str(),
            "https://user:pass@web-scraping.dev/scrape?key=a"
        );
    }

    /// A scrape goes once to the https address of its host, with its method and its headers, the key still in the query
    /// alone. The proxy refuses each of the three tries of the tunnel to it.
    #[tokio::test]
    async fn scrape_https_upgrade() {
        for (method, body, proxified, status, sends) in [
            (HttpMethod::Head, None, false, 308, 4),
            (HttpMethod::Post, Some("a=b"), true, 308, 4),
            (HttpMethod::Get, None, true, 301, 4),
            (HttpMethod::Get, Some("a=b"), true, 301, 1),
        ] {
            let mut config = scrape_config(method);
            config.proxified_response = proxified;
            config.body = body.map(String::from);
            let url = client("http://api.web-scraping.dev")
                .build_url("/scrape", &config.to_query_pairs().unwrap())
                .unwrap();
            let https = url.as_str().replacen("http:", "https:", 1);
            let status = format!("{status} Status");
            let redirect = answer(&status, &format!("location: {https}\r\n"), "");
            let (proxy, _) = serve(redirect).await;
            let sent = Arc::new(std::sync::Mutex::new(Vec::new()));
            let seen = sent.clone();
            let mut client = Client::builder()
                .api_key("INVENTED")
                .host("http://api.web-scraping.dev")
                .on_request(Arc::new(
                    move |method: &Method, url: &Url, headers: &HeaderMap| {
                        let request = (method.clone(), url.to_string(), headers.clone());
                        seen.lock().unwrap().push(request);
                    },
                ))
                .build()
                .unwrap();
            client.http = proxied_http_client(&proxy);

            let failed = if proxified {
                client.scrape_proxified(&config).await.is_err()
            } else {
                client.scrape(&config).await.is_err()
            };

            assert_eq!(failed, sends > 1, "{method:?} {status}");
            let sent = sent.lock().unwrap();
            assert_eq!(sent.len(), sends, "{method:?} {status}");
            let (sent_method, sent_url, headers) = &sent[0];
            assert_eq!(sent_method.as_str(), method.as_str());
            assert_eq!(sent_url, url.as_str());
            assert_eq!(headers.contains_key(ACCEPT), !proxified);
            for again in &sent[1..] {
                assert_eq!(
                    again,
                    &(sent_method.clone(), https.clone(), headers.clone())
                );
            }
        }
    }

    #[tokio::test]
    async fn head_scrape_result() {
        let log = "x-scrapfly-log: 01HEAD\r\nx-scrapfly-log-url: https://web-scraping.dev/log\r\n";
        let hook = Some("my-webhook");
        for (name, status, webhook, log, want) in [
            ("done", "200 OK", None, log, ("DONE", true, 200)),
            ("no log", "200 OK", None, "", ("DONE", true, 200)),
            (
                "no content",
                "204 No Content",
                None,
                log,
                ("DONE", true, 204),
            ),
            ("redirect", "302 Found", None, log, ("DONE", true, 302)),
            ("webhook", "200 OK", hook, "", ("QUEUED", false, 0)),
            (
                "webhook redirect",
                "302 Found",
                hook,
                "",
                ("DONE", true, 302),
            ),
            ("webhook done", "200 OK", hook, log, ("DONE", true, 200)),
        ] {
            let headers = format!("{log}set-cookie: a=1\r\nset-cookie: b=2\r\n");
            let (host, requests) = serve(answer(status, &headers, "")).await;
            let mut config = scrape_config(HttpMethod::Head);
            config.webhook = webhook.map(str::to_string);

            let head = client(&host).scrape(&config).await.unwrap();

            let result = head.result;
            let got = (result.status.as_str(), result.success, result.status_code);
            assert_eq!(got, want, "{name}");
            let want_log = if log.is_empty() {
                ("", "")
            } else {
                ("01HEAD", "https://web-scraping.dev/log")
            };
            let got_log = (head.uuid.as_str(), result.log_url.as_str());
            assert_eq!(got_log, want_log, "{name}");
            assert_eq!(result.format, "text", "{name}");
            let cookies = &result.response_headers["set-cookie"];
            assert_eq!(cookies, "a=1, b=2", "{name}");
            assert_eq!(requests.count(), 1, "{name}");
        }
    }

    #[tokio::test]
    async fn followed_redirect_referer() {
        let (host, _, requests) = redirecting().await;

        // Its answer is no account: the request to the redirect is what counts.
        let _ = client(&host).account().await;

        let heads = requests.heads();
        assert_eq!(heads.len(), 1);
        assert!(
            !heads[0].to_ascii_lowercase().contains("referer"),
            "{}",
            heads[0]
        );
    }

    /// The values of the `Authorization` headers of a request's head.
    fn authorization(head: &str) -> Vec<&str> {
        head.lines()
            .filter_map(|line| line.split_once(": "))
            .filter(|(name, _)| name.eq_ignore_ascii_case("authorization"))
            .map(|(_, value)| value)
            .collect()
    }

    /// An http host on the standard port keeps the key in the query, for its redirect to https.
    #[test]
    fn key_scheme() {
        for (host, header) in [
            ("https://api.web-scraping.dev", true),
            ("http://api.web-scraping.dev:8080", true),
            ("http://api.web-scraping.dev", false),
            ("http://api.web-scraping.dev:80", false),
        ] {
            let client = client(host);
            let url = client.build_url("/account", &[]).unwrap();
            let headers = client.request_headers(&url, None);

            assert_eq!(headers.contains_key(AUTHORIZATION), header, "{host}");
            assert_eq!(url.query(), (!header).then_some("key=INVENTED"), "{host}");
        }
    }

    /// The key follows a redirect to the same host and port, and no other.
    #[tokio::test]
    async fn key_redirect() {
        let (host, same) = serve(answer("302 Found", "location: /again\r\n", "")).await;
        let _ = client(&host).account().await;

        assert!(same.count() > 1, "{} requests", same.count());
        for head in same.heads() {
            assert_eq!(authorization(&head), ["Bearer INVENTED"], "{head}");
        }

        for name in ["127.0.0.1", "localhost"] {
            let (site, other) = serve(answer("200 OK", "", "{}")).await;
            let location = format!("location: {}/next\r\n", site.replace("127.0.0.1", name));
            let (host, first) = serve(answer("302 Found", &location, "")).await;
            let _ = client(&host).account().await;

            assert_eq!(authorization(&first.heads()[0]), ["Bearer INVENTED"]);
            let heads = other.heads();
            assert_eq!(heads.len(), 1, "{name}");
            assert!(authorization(&heads[0]).is_empty(), "{name}: {}", heads[0]);
        }
    }

    #[tokio::test]
    async fn redirect_limit() {
        let (host, requests) = serve(answer("302 Found", "location: /again\r\n", "")).await;

        let err = client(&host).account().await.unwrap_err();

        assert!(
            matches!(&err, ScrapflyError::Transport(e) if e.is_redirect()),
            "{err:?}"
        );
        // 10 redirects: older reqwest versions count the first request too.
        assert!(
            (10..=11).contains(&requests.count()),
            "{} requests",
            requests.count()
        );
    }
}
