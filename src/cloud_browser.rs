//! Cloud Browser API — port of `sdk/go/cloud_browser.go`.

use std::collections::HashMap;

use reqwest::header::{HeaderMap, HeaderValue, CONTENT_TYPE};
use reqwest::{Method, Url};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::client::Client;
use crate::enums::VaultLinkedService;
use crate::error::{from_response, ScrapflyError};

/// Host rules for a Cloud Browser session. Domains include their subdomains.
#[derive(Debug, Clone, Default, Serialize)]
pub struct NetworkPolicy {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    allow: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    block: Vec<String>,
}

impl NetworkPolicy {
    /// Allow a domain or IP address.
    pub fn allow(mut self, host: impl Into<String>) -> Self {
        self.allow.push(host.into());
        self
    }

    /// Block a domain or IP address.
    pub fn block(mut self, host: impl Into<String>) -> Self {
        self.block.push(host.into());
        self
    }

    fn is_empty(&self) -> bool {
        self.allow.is_empty() && self.block.is_empty()
    }
}

/// Configuration for a Cloud Browser WebSocket session (passed to
/// [`Client::cloud_browser_url`]).
#[derive(Debug, Clone, Default, Serialize)]
pub struct BrowserConfig {
    /// Proxy pool: `datacenter`, `residential` or `tor` (BYOP goes through
    /// [`byop_proxy`](Self::byop_proxy), and runs as `byop`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy_pool: Option<String>,
    /// OS fingerprint: `linux`, `windows`, `macos`, `android`, `iphone`, `ipad`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    /// Proxy country.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    /// Browser UI language — the singular `navigator.language` base tag
    /// (e.g. "en"). `None` lets the server derive it from `country`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    /// Ordered language preference list driving `navigator.languages` and the
    /// q-weighted `Accept-Language` header (e.g. `["fr-FR", "fr", "en-US"]`).
    /// Sent comma-joined on the wire; capped server-side at 3 entries.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub languages: Vec<String>,
    /// Session name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// Join an existing named browser on a new tab.
    #[serde(skip_serializing_if = "is_false")]
    pub share_cdp: bool,
    /// Session timeout (seconds).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u32>,
    /// Block images.
    #[serde(skip_serializing_if = "is_false")]
    pub block_images: bool,
    /// Block stylesheets.
    #[serde(skip_serializing_if = "is_false")]
    pub block_styles: bool,
    /// Block fonts.
    #[serde(skip_serializing_if = "is_false")]
    pub block_fonts: bool,
    /// Block media.
    #[serde(skip_serializing_if = "is_false")]
    pub block_media: bool,
    /// Enable screenshot capability.
    #[serde(skip_serializing_if = "is_false")]
    pub screenshot: bool,
    /// Enable cache.
    #[serde(skip_serializing_if = "is_false")]
    pub cache: bool,
    /// Enable blacklist.
    #[serde(skip_serializing_if = "is_false")]
    pub blacklist: bool,
    /// Debug.
    #[serde(skip_serializing_if = "is_false")]
    pub debug: bool,
    /// Resolution.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolution: Option<String>,
    /// URL this session will scrape. It is not navigated to — the browser still
    /// goes wherever you drive it over CDP — but declaring it helps Scrapfly's
    /// proxy network route the traffic accordingly and pick the fingerprint for
    /// that site before the browser starts.
    ///
    /// Strongly recommended. Routing is decided once, when the session opens, so
    /// a session declared without a target cannot be re-routed afterwards.
    ///
    /// Must be an absolute URL including the scheme (`https://web-scraping.dev`); a
    /// bare hostname is rejected server-side.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_url: Option<String>,
    /// Restrict the domains and IP addresses this session can reach.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network_policy: Option<NetworkPolicy>,
    /// Browser brand.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub browser_brand: Option<String>,
    /// BYOP proxy URL.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub byop_proxy: Option<String>,
    /// Enable MCP (Model Context Protocol) support.
    #[serde(skip_serializing_if = "is_false")]
    pub enable_mcp: bool,
    /// Arm Scrapfly's built-in captcha detector + solver on the first page attach.
    /// Turnstile, DataDome slider, reCAPTCHA, GeeTest, PerimeterX hold, and
    /// puzzle captchas are handled automatically. Billed per solve; a failure
    /// costs nothing unless the captcha's solve had started. See
    /// <https://scrapfly.io/docs/cloud-browser-api/captcha-solver>.
    #[serde(skip_serializing_if = "is_false")]
    pub solve_captcha: bool,
    /// Cloud Browser credential vault NAME to attach to the session — the
    /// alphanumeric name given at create time. The server resolves the name
    /// to the vault scoped to the api-key's project and environment, decrypts
    /// its items with the caller-supplied [`BrowserConfig::vault_key`], and
    /// pushes them via CDP before the customer takes over. Pair with
    /// `vault_key`. See <https://scrapfly.io/docs/cloud-browser-api/vault>.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vault: Option<String>,
    /// Customer-held base64-encoded 32-byte vault key. Forwarded transiently
    /// on the WebSocket query string and zeroed by the server after items
    /// are decrypted. The SDK never logs or echoes this value — see the
    /// end-to-end-encryption notes at <https://scrapfly.io/docs/cloud-browser-api/vault>.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vault_key: Option<String>,

    /// Enable the human-in-the-loop VNC channel.
    #[serde(skip_serializing_if = "is_false")]
    pub enable_vnc: bool,
    /// Customer-chosen VNC password. Required when `enable_vnc` is true and
    /// `hitl_allowed_networks` is empty.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vnc_password: Option<String>,
    /// Enable the human-in-the-loop WebRTC channel.
    #[serde(skip_serializing_if = "is_false")]
    pub enable_rtc: bool,
    /// Optional WebRTC username (defaults to "scrapfly" server-side).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rtc_username: Option<String>,
    /// Customer-chosen WebRTC password. Required when `enable_rtc` is true
    /// and `hitl_allowed_networks` is empty.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rtc_password: Option<String>,
    /// Source IPs / CIDRs trusted to attach to HITL channels (VNC + WebRTC +
    /// downloads) without credentials. Sent on the wire as a comma-separated
    /// string.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hitl_allowed_networks: Vec<String>,
    /// Account browser extension ids to pre-install in the session, sent
    /// comma-joined. Upload and list them with the extension endpoints; ids
    /// the api key does not own are skipped server-side. PRO plan and above.
    /// See <https://scrapfly.io/docs/cloud-browser-api/extensions>.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub extensions: Vec<String>,
    /// Return large downloaded files from `ScrapiumBrowser.getDownloads` as IO
    /// stream handles instead of inline base64: read them with
    /// [`CloudBrowserDownloads`](crate::CloudBrowserDownloads).
    /// See <https://scrapfly.io/docs/cloud-browser-api/file-downloads#large-downloads>.
    #[serde(skip_serializing_if = "is_false")]
    pub downloads_stream: bool,
}

/// Return the deterministic project salt for an api key (`sha256(api_key)[:8]`).
/// Matches the `X-Browser-Project-Salt` response header returned on
/// VNC-enabled Cloud Browser upgrades, where the salt is also the VNC
/// password prefix (`<salt>-<password>`).
pub fn project_salt(api_key: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(api_key.as_bytes());
    hex::encode(&digest[..4])
}

impl BrowserConfig {
    /// Return the password a native VNC client must type to attach to a
    /// session created with this config: `<project_salt>-<vnc_password>`.
    ///
    /// Required by the VNC TCP endpoint (port 5901), which the server salts at
    /// allocation. The WebSocket endpoint `/run/<run_id>/vnc` takes the raw
    /// `vnc_password` instead. `None` when the config carries no VNC credential
    /// to salt.
    pub fn vnc_client_password(&self, api_key: &str) -> Option<String> {
        if !self.enable_vnc {
            return None;
        }
        self.vnc_password
            .as_deref()
            .filter(|pw| !pw.is_empty())
            .map(|pw| format!("{}-{}", project_salt(api_key), pw))
    }
}

fn is_false(v: &bool) -> bool {
    !*v
}

/// Normalize an arbitrary Cloud Browser host to a `wss://` URL, regardless of
/// the scheme the caller configured. Accepted input schemes: `https://`
/// (default), `wss://`, `ws://`, `http://`, and bare `host[:port]`. Mirrors
/// `sdk/go/cloud_browser.go::wsBase`.
fn ws_base(host: &str) -> String {
    if let Some(rest) = host.strip_prefix("wss://") {
        format!("wss://{}", rest)
    } else if let Some(rest) = host.strip_prefix("ws://") {
        format!("ws://{}", rest)
    } else if let Some(rest) = host.strip_prefix("https://") {
        format!("wss://{}", rest)
    } else if let Some(rest) = host.strip_prefix("http://") {
        format!("ws://{}", rest)
    } else {
        format!("wss://{}", host)
    }
}

/// Normalize an arbitrary Cloud Browser host to its REST form (`https://` or
/// `http://`). Callers typically configure a `wss://` / `ws://` host (the CDP
/// entry point); the REST endpoints (`/unblock`, `/session/.../stop`) live on
/// the HTTP-equivalent origin. Mirrors `sdk/go/cloud_browser.go::restBase`.
fn rest_base(host: &str) -> String {
    if let Some(rest) = host.strip_prefix("wss://") {
        format!("https://{}", rest)
    } else if let Some(rest) = host.strip_prefix("ws://") {
        format!("http://{}", rest)
    } else if host.starts_with("https://") || host.starts_with("http://") {
        host.to_string()
    } else {
        format!("https://{}", host)
    }
}

/// Drop `token_item_id` from a caller-supplied `linked_service_data`.
///
/// The server owns that id on both /service routes: the link seals the token
/// blob and binds the id it just created, and the update keeps the stored one,
/// so a body can never redirect the token lookup at another row. A
/// get-modify-update round trip carries the field back, and sending it would
/// suggest a caller can choose it.
fn strip_token_item_id(mut data: serde_json::Value) -> serde_json::Value {
    if let Some(map) = data.as_object_mut() {
        map.remove("token_item_id");
    }
    data
}

/// Unblock request body.
#[derive(Debug, Clone, Default, Serialize)]
pub struct UnblockConfig {
    /// Target URL.
    pub url: String,
    /// Proxy country.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    /// Fingerprint OS: `linux`, `windows`, `macos`, `android`, `iphone`, `ipad`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    /// Fingerprint browser brand: `chrome`, `edge`, `brave`, `opera`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub browser_brand: Option<String>,
    /// Named session for reconnection — reuses an existing Unblocker session
    /// and disables auto-close on disconnect.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// Navigation timeout in seconds (max 300).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u32>,
    /// Browser session timeout in seconds (60 to 1800).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub browser_timeout: Option<u32>,
    /// Enable MCP support in the browser.
    #[serde(skip_serializing_if = "is_false")]
    pub enable_mcp: bool,
    /// Record the session for replay via [`Client::cloud_browser_playback`] /
    /// [`Client::cloud_browser_video`].
    #[serde(skip_serializing_if = "is_false")]
    pub debug: bool,
}

/// Response from `POST /unblock`.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct UnblockResult {
    /// WebSocket URL to connect to.
    #[serde(default)]
    pub ws_url: String,
    /// Session id.
    #[serde(default)]
    pub session_id: String,
    /// Run id.
    #[serde(default)]
    pub run_id: String,
    /// MCP endpoint (only when enable_mcp was set).
    #[serde(default)]
    pub mcp_endpoint: String,
}

/// One running Cloud Browser session, as [`Client::cloud_browser_session`] returns it.
#[derive(Debug, Clone, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct CloudBrowserSession {
    /// Session id, as the client named it when it connected.
    pub session_id: String,
    /// Run id of the session's current connection.
    pub run_id: String,
    /// Proxy pool of the session.
    pub proxy_pool: String,
    /// Start of the session (RFC 3339).
    pub start_time: String,
    /// Time the session has run, in milliseconds.
    pub runtime_ms: i64,
    /// Session timeout, in seconds.
    pub timeout: i64,
    /// Who is attached to the session, when someone is.
    pub attached_by: String,
    /// When they attached (RFC 3339): `0001-01-01T00:00:00Z` when no one did.
    pub attached_at: String,
    /// Environment of the key.
    pub env: String,
    /// Project of the key.
    pub project: String,
    /// Annotations set when the session started.
    pub annotations: HashMap<String, String>,
    /// Path that stops the run: `/run/{run_id}/stop`.
    pub stop_url: String,
    /// MCP endpoint (only when enable_mcp was set).
    pub mcp_endpoint: String,
    /// Whether VNC was enabled.
    pub vnc_enabled: bool,
    /// Whether WebRTC streaming was enabled.
    pub rtc_enabled: bool,
    /// VNC password of the session, in the salted form `<project_salt>-<vnc_password>`
    /// that [`Client::cloud_browser_vnc_password`] builds.
    pub vnc_password: String,
    /// WebRTC user name.
    pub rtc_username: String,
    /// WebRTC password.
    pub rtc_password: String,
    /// Bytes sent by the session so far.
    pub bandwidth_up: i64,
    /// Bytes received by the session so far.
    pub bandwidth_down: i64,
}

/// A Cloud Browser run, as [`Client::cloud_browser_run_info`] returns it. A running run answers its cost so far.
#[derive(Debug, Clone, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct CloudBrowserRunInfo {
    /// Run id.
    pub run_id: String,
    /// `running` or `finished`.
    pub state: String,
    /// Start of the run (RFC 3339).
    pub start_time: String,
    /// End of the run (RFC 3339): `0001-01-01T00:00:00Z` while it runs.
    pub end_time: String,
    /// Time the run took, in milliseconds.
    pub runtime_ms: u64,
    /// Bytes sent.
    pub bandwidth_up: u64,
    /// Bytes received.
    pub bandwidth_down: u64,
    /// Proxy pool of the run.
    pub proxy_pool: String,
    /// Session id of the run.
    pub session_id: String,
    /// Whether the run succeeded.
    pub success: bool,
    /// Error code of a failed run.
    pub error_code: String,
    /// API credits the run costs.
    pub api_credits: u64,
    /// URLs the run navigated to.
    pub navigated_urls: Vec<String>,
    /// First URL the run navigated to.
    pub first_url: String,
}

/// The answer to [`Client::cloud_browser_run_stop`].
#[derive(Debug, Clone, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct CloudBrowserStopResult {
    /// Whether the run was stopped.
    pub success: bool,
    /// Run id.
    pub run_id: String,
    /// Session id of the run.
    pub session_id: String,
    /// Message of the API.
    pub message: String,
}

impl Client {
    /// Build the WebSocket URL for a new Cloud Browser session.
    ///
    /// On rejection the server sends a JSON error frame then a close frame
    /// with code 1008/1011/1013 and a "ERR::BROWSER::CODE: reason" string.
    /// See <https://scrapfly.io/docs/cloud-browser-api/errors#websocket-close-frame>
    pub fn cloud_browser_url(&self, config: &BrowserConfig) -> String {
        let ws_host = ws_base(self.cloud_browser_host());
        let mut pairs: Vec<(String, String)> = vec![("api_key".into(), self.api_key().into())];
        if let Some(v) = &config.proxy_pool {
            pairs.push(("proxy_pool".into(), v.clone()));
        }
        if let Some(v) = &config.os {
            pairs.push(("os".into(), v.clone()));
        }
        if let Some(v) = &config.country {
            pairs.push(("country".into(), v.clone()));
        }
        if let Some(v) = &config.lang {
            pairs.push(("lang".into(), v.clone()));
        }
        if !config.languages.is_empty() {
            pairs.push(("languages".into(), config.languages.join(",")));
        }
        if !config.extensions.is_empty() {
            pairs.push(("extensions".into(), config.extensions.join(",")));
        }
        if let Some(v) = &config.session {
            pairs.push(("session".into(), v.clone()));
        }
        if config.share_cdp {
            pairs.push(("share_cdp".into(), "true".into()));
        }
        if let Some(v) = config.timeout {
            pairs.push(("timeout".into(), v.to_string()));
        }
        if config.block_images {
            pairs.push(("block_images".into(), "true".into()));
        }
        if config.block_styles {
            pairs.push(("block_styles".into(), "true".into()));
        }
        if config.block_fonts {
            pairs.push(("block_fonts".into(), "true".into()));
        }
        if config.block_media {
            pairs.push(("block_media".into(), "true".into()));
        }
        if config.screenshot {
            pairs.push(("screenshot".into(), "true".into()));
        }
        if config.cache {
            pairs.push(("cache".into(), "true".into()));
        }
        if config.blacklist {
            pairs.push(("blacklist".into(), "true".into()));
        }
        if config.debug {
            pairs.push(("debug".into(), "true".into()));
        }
        if let Some(policy) = config.network_policy.as_ref().filter(|p| !p.is_empty()) {
            let json = serde_json::to_string(policy).expect("network policy contains only strings");
            pairs.push(("network_policy".into(), json));
        }
        if let Some(v) = &config.target_url {
            pairs.push(("target_url".into(), v.clone()));
        }
        if let Some(v) = &config.resolution {
            pairs.push(("resolution".into(), v.clone()));
        }
        if let Some(v) = &config.browser_brand {
            pairs.push(("browser_brand".into(), v.clone()));
        }
        if let Some(v) = &config.byop_proxy {
            pairs.push(("byop_proxy".into(), v.clone()));
        }
        if config.enable_mcp {
            pairs.push(("enable_mcp".into(), "true".into()));
        }
        if config.solve_captcha {
            pairs.push(("solve_captcha".into(), "true".into()));
        }
        if let Some(v) = &config.vault {
            pairs.push(("vault".into(), v.clone()));
        }
        if let Some(v) = &config.vault_key {
            pairs.push(("vault_key".into(), v.clone()));
        }
        if config.enable_vnc {
            pairs.push(("enable_vnc".into(), "true".into()));
        }
        if let Some(v) = &config.vnc_password {
            pairs.push(("vnc_password".into(), v.clone()));
        }
        if config.enable_rtc {
            pairs.push(("enable_rtc".into(), "true".into()));
        }
        if let Some(v) = &config.rtc_username {
            pairs.push(("rtc_username".into(), v.clone()));
        }
        if let Some(v) = &config.rtc_password {
            pairs.push(("rtc_password".into(), v.clone()));
        }
        if config.downloads_stream {
            pairs.push(("downloads_stream".into(), "true".into()));
        }
        if !config.hitl_allowed_networks.is_empty() {
            pairs.push((
                "hitl_allowed_networks".into(),
                config.hitl_allowed_networks.join(","),
            ));
        }
        let qs = serde_urlencoded::to_string(&pairs).unwrap_or_default();
        // A WebSocket request needs a path before its query; a host may carry a query of its own.
        let authority = ws_host
            .split_once("://")
            .map(|(_, rest)| rest)
            .unwrap_or(&ws_host);
        let separator = if authority.contains('?') {
            "&"
        } else if authority.contains('/') {
            "?"
        } else {
            "/?"
        };
        format!("{}{}{}", ws_host, separator, qs)
    }

    /// Return the deterministic project salt for this client's api key.
    /// Matches the `X-Browser-Project-Salt` response header.
    pub fn cloud_browser_project_salt(&self) -> String {
        project_salt(self.api_key())
    }

    /// Return the password a native VNC client must type to attach to a
    /// session created with `config`: `<project_salt>-<vnc_password>`.
    ///
    /// Copy this value into your VNC client when connecting to the TCP
    /// endpoint (port 5901). The WebSocket endpoint `/run/<run_id>/vnc` takes
    /// the raw `vnc_password` instead.
    pub fn cloud_browser_vnc_password(&self, config: &BrowserConfig) -> Option<String> {
        config.vnc_client_password(self.api_key())
    }

    /// Call `POST /unblock` to bypass anti-bot protection.
    ///
    /// The request is sent once, with no retry: an error, a 5xx or a dropped
    /// connection included, is returned to the caller, who decides whether to
    /// call again.
    pub async fn cloud_browser_unblock(
        &self,
        config: &UnblockConfig,
    ) -> Result<UnblockResult, ScrapflyError> {
        let url = format!(
            "{}/unblock?key={}",
            rest_base(self.cloud_browser_host()),
            self.api_key()
        );
        let url = Url::parse(&url)
            .map_err(|e| ScrapflyError::Config(format!("invalid unblock url: {}", e)))?;
        let body = serde_json::to_vec(config)?;
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        let resp = self
            .send_once(Method::POST, url, Some(headers), Some(body))
            .await?;
        let status = resp.status().as_u16();
        let body = resp.bytes().await.map_err(ScrapflyError::from)?;
        if status != 200 {
            return Err(from_response(status, &body, 0, false));
        }
        Ok(serde_json::from_slice(&body)?)
    }

    /// List browser extensions for the account.
    pub async fn cloud_browser_extension_list(&self) -> Result<serde_json::Value, ScrapflyError> {
        let url = format!(
            "{}/extension?key={}",
            rest_base(self.cloud_browser_host()),
            self.api_key()
        );
        let url = Url::parse(&url)
            .map_err(|e| ScrapflyError::Config(format!("invalid extension url: {}", e)))?;
        let resp = self.send_with_retry(Method::GET, url, None, None).await?;
        let status = resp.status().as_u16();
        let body = resp.bytes().await.map_err(ScrapflyError::from)?;
        if status != 200 {
            return Err(from_response(status, &body, 0, false));
        }
        Ok(serde_json::from_slice(&body)?)
    }

    /// Get details of a specific browser extension.
    pub async fn cloud_browser_extension_get(
        &self,
        extension_id: &str,
    ) -> Result<serde_json::Value, ScrapflyError> {
        let url = format!(
            "{}/extension/{}?key={}",
            rest_base(self.cloud_browser_host()),
            extension_id,
            self.api_key()
        );
        let url = Url::parse(&url)
            .map_err(|e| ScrapflyError::Config(format!("invalid extension url: {}", e)))?;
        let resp = self.send_with_retry(Method::GET, url, None, None).await?;
        let status = resp.status().as_u16();
        let body = resp.bytes().await.map_err(ScrapflyError::from)?;
        if status != 200 {
            return Err(from_response(status, &body, 0, false));
        }
        Ok(serde_json::from_slice(&body)?)
    }

    /// Upload a browser extension from a local file (.zip or .crx).
    pub async fn cloud_browser_extension_upload(
        &self,
        file_path: &std::path::Path,
    ) -> Result<serde_json::Value, ScrapflyError> {
        let url = format!(
            "{}/extension?key={}",
            rest_base(self.cloud_browser_host()),
            self.api_key()
        );
        let url = Url::parse(&url)
            .map_err(|e| ScrapflyError::Config(format!("invalid extension url: {}", e)))?;
        let file_bytes = std::fs::read(file_path)
            .map_err(|e| ScrapflyError::Config(format!("failed to read extension file: {}", e)))?;
        let file_name = file_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("extension.zip")
            .to_string();
        // Build multipart body manually (reqwest multipart feature not enabled)
        let boundary = format!(
            "----ScrapflyBoundary{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis()
        );
        let mut body = Vec::new();
        body.extend_from_slice(format!("--{}\r\n", boundary).as_bytes());
        body.extend_from_slice(
            format!(
                "Content-Disposition: form-data; name=\"file\"; filename=\"{}\"\r\n\
                 Content-Type: application/octet-stream\r\n\r\n",
                file_name
            )
            .as_bytes(),
        );
        body.extend_from_slice(&file_bytes);
        body.extend_from_slice(format!("\r\n--{}--\r\n", boundary).as_bytes());
        let mut headers = HeaderMap::new();
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_str(&format!("multipart/form-data; boundary={}", boundary))
                .map_err(|e| ScrapflyError::Config(format!("invalid content-type: {}", e)))?,
        );
        let resp = self
            .send_with_retry(Method::POST, url, Some(headers), Some(body))
            .await?;
        let status = resp.status().as_u16();
        let body = resp.bytes().await.map_err(ScrapflyError::from)?;
        if status != 200 && status != 201 {
            return Err(from_response(status, &body, 0, false));
        }
        Ok(serde_json::from_slice(&body)?)
    }

    /// Delete a browser extension by ID.
    pub async fn cloud_browser_extension_delete(
        &self,
        extension_id: &str,
    ) -> Result<serde_json::Value, ScrapflyError> {
        let url = format!(
            "{}/extension/{}?key={}",
            rest_base(self.cloud_browser_host()),
            extension_id,
            self.api_key()
        );
        let url = Url::parse(&url)
            .map_err(|e| ScrapflyError::Config(format!("invalid extension url: {}", e)))?;
        let resp = self
            .send_with_retry(Method::DELETE, url, None, None)
            .await?;
        let status = resp.status().as_u16();
        let body = resp.bytes().await.map_err(ScrapflyError::from)?;
        if status != 200 {
            return Err(from_response(status, &body, 0, false));
        }
        Ok(serde_json::from_slice(&body)?)
    }

    // ------------------------------------------------------------------
    // Cloud Browser credential vault — E2EE customer-held keys.
    //
    // The vault key returned by `cloud_browser_vault_create` /
    // `cloud_browser_vault_rotate` is the ONLY copy. The SDK forwards it
    // transiently in the `X-Vault-Key` header on the few endpoints that
    // need it (item create/update with secret rotation, vault rotate)
    // and never logs, prints, formats, or otherwise persists it. Any
    // change here must preserve that property.
    // ------------------------------------------------------------------

    /// Create a new credential vault. The server returns a freshly
    /// generated vault key under the `key` field of the response — this
    /// is the only time the key is shown. Save it locally; the server
    /// cannot recover it.
    pub async fn cloud_browser_vault_create(
        &self,
        name: &str,
        description: Option<&str>,
    ) -> Result<serde_json::Value, ScrapflyError> {
        let url = format!(
            "{}/vault?key={}",
            rest_base(self.cloud_browser_host()),
            self.api_key()
        );
        let url = Url::parse(&url)
            .map_err(|e| ScrapflyError::Config(format!("invalid vault url: {}", e)))?;
        let body = serde_json::json!({
            "name": name,
            "description": description.unwrap_or(""),
        });
        let body_bytes = serde_json::to_vec(&body)?;
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        let resp = self
            .send_with_retry(Method::POST, url, Some(headers), Some(body_bytes))
            .await?;
        let status = resp.status().as_u16();
        let body = resp.bytes().await.map_err(ScrapflyError::from)?;
        if status != 200 && status != 201 {
            return Err(from_response(status, &body, 0, false));
        }
        Ok(serde_json::from_slice(&body)?)
    }

    /// List all credential vaults for the account.
    pub async fn cloud_browser_vault_list(&self) -> Result<serde_json::Value, ScrapflyError> {
        let url = format!(
            "{}/vault?key={}",
            rest_base(self.cloud_browser_host()),
            self.api_key()
        );
        let url = Url::parse(&url)
            .map_err(|e| ScrapflyError::Config(format!("invalid vault url: {}", e)))?;
        let resp = self.send_with_retry(Method::GET, url, None, None).await?;
        let status = resp.status().as_u16();
        let body = resp.bytes().await.map_err(ScrapflyError::from)?;
        if status != 200 {
            return Err(from_response(status, &body, 0, false));
        }
        Ok(serde_json::from_slice(&body)?)
    }

    /// Get vault metadata. Does NOT include any secret material.
    pub async fn cloud_browser_vault_get(
        &self,
        vault_id: &str,
    ) -> Result<serde_json::Value, ScrapflyError> {
        let url = format!(
            "{}/vault/{}?key={}",
            rest_base(self.cloud_browser_host()),
            vault_id,
            self.api_key()
        );
        let url = Url::parse(&url)
            .map_err(|e| ScrapflyError::Config(format!("invalid vault url: {}", e)))?;
        let resp = self.send_with_retry(Method::GET, url, None, None).await?;
        let status = resp.status().as_u16();
        let body = resp.bytes().await.map_err(ScrapflyError::from)?;
        if status != 200 {
            return Err(from_response(status, &body, 0, false));
        }
        Ok(serde_json::from_slice(&body)?)
    }

    /// Rename a vault (and/or update its description). Only the
    /// non-`None` fields are sent.
    pub async fn cloud_browser_vault_update(
        &self,
        vault_id: &str,
        name: Option<&str>,
        description: Option<&str>,
    ) -> Result<serde_json::Value, ScrapflyError> {
        let url = format!(
            "{}/vault/{}?key={}",
            rest_base(self.cloud_browser_host()),
            vault_id,
            self.api_key()
        );
        let url = Url::parse(&url)
            .map_err(|e| ScrapflyError::Config(format!("invalid vault url: {}", e)))?;
        let mut body_map = serde_json::Map::new();
        if let Some(v) = name {
            body_map.insert("name".into(), serde_json::Value::String(v.into()));
        }
        if let Some(v) = description {
            body_map.insert("description".into(), serde_json::Value::String(v.into()));
        }
        let body_bytes = serde_json::to_vec(&serde_json::Value::Object(body_map))?;
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        let resp = self
            .send_with_retry(Method::PATCH, url, Some(headers), Some(body_bytes))
            .await?;
        let status = resp.status().as_u16();
        let body = resp.bytes().await.map_err(ScrapflyError::from)?;
        if status != 200 {
            return Err(from_response(status, &body, 0, false));
        }
        Ok(serde_json::from_slice(&body)?)
    }

    /// Delete a vault by id (cascades to all items).
    pub async fn cloud_browser_vault_delete(
        &self,
        vault_id: &str,
    ) -> Result<serde_json::Value, ScrapflyError> {
        let url = format!(
            "{}/vault/{}?key={}",
            rest_base(self.cloud_browser_host()),
            vault_id,
            self.api_key()
        );
        let url = Url::parse(&url)
            .map_err(|e| ScrapflyError::Config(format!("invalid vault url: {}", e)))?;
        let resp = self
            .send_with_retry(Method::DELETE, url, None, None)
            .await?;
        let status = resp.status().as_u16();
        let body = resp.bytes().await.map_err(ScrapflyError::from)?;
        if status != 200 {
            return Err(from_response(status, &body, 0, false));
        }
        Ok(serde_json::from_slice(&body)?)
    }

    /// Rotate a vault's key. Requires the CURRENT key in the
    /// `X-Vault-Key` header; the server returns a fresh key in the
    /// response body. After this call the old key is permanently
    /// invalid for this vault. The current key is forwarded to the
    /// server transiently and never logged by the SDK.
    pub async fn cloud_browser_vault_rotate(
        &self,
        vault_id: &str,
        current_vault_key: &str,
    ) -> Result<serde_json::Value, ScrapflyError> {
        let url = format!(
            "{}/vault/{}/rotate?key={}",
            rest_base(self.cloud_browser_host()),
            vault_id,
            self.api_key()
        );
        let url = Url::parse(&url)
            .map_err(|e| ScrapflyError::Config(format!("invalid vault url: {}", e)))?;
        let mut headers = HeaderMap::new();
        headers.insert(
            "X-Vault-Key",
            HeaderValue::from_str(current_vault_key)
                // Generic message — never echo the key value back.
                .map_err(|_| ScrapflyError::Config("X-Vault-Key contained invalid bytes".into()))?,
        );
        let resp = self
            .send_with_retry(Method::POST, url, Some(headers), None)
            .await?;
        let status = resp.status().as_u16();
        let body = resp.bytes().await.map_err(ScrapflyError::from)?;
        if status != 200 {
            return Err(from_response(status, &body, 0, false));
        }
        Ok(serde_json::from_slice(&body)?)
    }

    /// List items in a vault. Items include the encrypted `secret_blob`
    /// but not plaintext — the blob is meaningless without the
    /// customer-held key.
    pub async fn cloud_browser_vault_item_list(
        &self,
        vault_id: &str,
    ) -> Result<serde_json::Value, ScrapflyError> {
        let url = format!(
            "{}/vault/{}/item?key={}",
            rest_base(self.cloud_browser_host()),
            vault_id,
            self.api_key()
        );
        let url = Url::parse(&url)
            .map_err(|e| ScrapflyError::Config(format!("invalid vault url: {}", e)))?;
        let resp = self.send_with_retry(Method::GET, url, None, None).await?;
        let status = resp.status().as_u16();
        let body = resp.bytes().await.map_err(ScrapflyError::from)?;
        if status != 200 {
            return Err(from_response(status, &body, 0, false));
        }
        Ok(serde_json::from_slice(&body)?)
    }

    /// Create a new item in a vault. The vault key is required to
    /// envelope-encrypt the per-item DEK; it is forwarded transiently
    /// in the `X-Vault-Key` header. Caller-supplied `item` JSON shape
    /// follows the documented item contract at
    /// <https://scrapfly.io/docs/cloud-browser-api/vault> — typically:
    ///
    /// ```json
    /// {
    ///   "type": "password",
    ///   "label": "...",
    ///   "origin": "https://web-scraping.dev",
    ///   "username": "user",
    ///   "secret": {"password": "hunter2"}
    /// }
    /// ```
    pub async fn cloud_browser_vault_item_create(
        &self,
        vault_id: &str,
        vault_key: &str,
        item: serde_json::Value,
    ) -> Result<serde_json::Value, ScrapflyError> {
        let url = format!(
            "{}/vault/{}/item?key={}",
            rest_base(self.cloud_browser_host()),
            vault_id,
            self.api_key()
        );
        let url = Url::parse(&url)
            .map_err(|e| ScrapflyError::Config(format!("invalid vault url: {}", e)))?;
        let body_bytes = serde_json::to_vec(&item)?;
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(
            "X-Vault-Key",
            HeaderValue::from_str(vault_key)
                .map_err(|_| ScrapflyError::Config("X-Vault-Key contained invalid bytes".into()))?,
        );
        let resp = self
            .send_with_retry(Method::POST, url, Some(headers), Some(body_bytes))
            .await?;
        let status = resp.status().as_u16();
        let body = resp.bytes().await.map_err(ScrapflyError::from)?;
        if status != 200 && status != 201 {
            return Err(from_response(status, &body, 0, false));
        }
        Ok(serde_json::from_slice(&body)?)
    }

    /// Patch an existing item. `vault_key` is REQUIRED iff the patch
    /// rotates the secret payload (i.e. `secret` is present in
    /// `patch`); for pure metadata edits (label, origin, username,
    /// metadata) the server accepts the request without an
    /// `X-Vault-Key` header. The SDK forwards the key only when
    /// supplied — it does not auto-detect the patch shape.
    pub async fn cloud_browser_vault_item_update(
        &self,
        vault_id: &str,
        item_id: &str,
        vault_key: Option<&str>,
        patch: serde_json::Value,
    ) -> Result<serde_json::Value, ScrapflyError> {
        let url = format!(
            "{}/vault/{}/item/{}?key={}",
            rest_base(self.cloud_browser_host()),
            vault_id,
            item_id,
            self.api_key()
        );
        let url = Url::parse(&url)
            .map_err(|e| ScrapflyError::Config(format!("invalid vault url: {}", e)))?;
        let body_bytes = serde_json::to_vec(&patch)?;
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        if let Some(k) = vault_key {
            headers.insert(
                "X-Vault-Key",
                HeaderValue::from_str(k).map_err(|_| {
                    ScrapflyError::Config("X-Vault-Key contained invalid bytes".into())
                })?,
            );
        }
        let resp = self
            .send_with_retry(Method::PATCH, url, Some(headers), Some(body_bytes))
            .await?;
        let status = resp.status().as_u16();
        let body = resp.bytes().await.map_err(ScrapflyError::from)?;
        if status != 200 {
            return Err(from_response(status, &body, 0, false));
        }
        Ok(serde_json::from_slice(&body)?)
    }

    /// Delete a single vault item.
    pub async fn cloud_browser_vault_item_delete(
        &self,
        vault_id: &str,
        item_id: &str,
    ) -> Result<serde_json::Value, ScrapflyError> {
        let url = format!(
            "{}/vault/{}/item/{}?key={}",
            rest_base(self.cloud_browser_host()),
            vault_id,
            item_id,
            self.api_key()
        );
        let url = Url::parse(&url)
            .map_err(|e| ScrapflyError::Config(format!("invalid vault url: {}", e)))?;
        let resp = self
            .send_with_retry(Method::DELETE, url, None, None)
            .await?;
        let status = resp.status().as_u16();
        let body = resp.bytes().await.map_err(ScrapflyError::from)?;
        if status != 200 {
            return Err(from_response(status, &body, 0, false));
        }
        Ok(serde_json::from_slice(&body)?)
    }

    // ------------------------------------------------------------------
    // Linked secret manager — /vault/{id}/service (1Password today).
    //
    // The provider's service-account token is sealed as a vault item like
    // any other, so `X-Vault-Key` travels with every call that seals or
    // opens one (link, token rotation, sync, probe) and is handled exactly
    // as above: forwarded transiently, never logged or persisted.
    // ------------------------------------------------------------------

    /// Link a vault to an external secret manager. `linked_service` is the
    /// provider discriminator, `token` its service-account token, and
    /// `linked_service_data` the non-secret selection rules —
    /// `vault_id` or `vault_name` is required, `sync_mode`
    /// (`manual`/`on_session`) and `sync_ttl_s` are optional:
    ///
    /// ```json
    /// {"vault_name": "Scrapfly", "sync_mode": "on_session", "sync_ttl_s": 900}
    /// ```
    ///
    /// `vault_key` is REQUIRED although nothing is read back: the server
    /// verifies it before sealing the token, because a well-formed wrong
    /// key would link the vault and leave a token every later sync fails
    /// to open.
    ///
    /// Linking does not contact the provider — a bad token surfaces on the
    /// first [`Client::cloud_browser_vault_service_sync`], so probe with
    /// [`Client::cloud_browser_vault_service_test`] first.
    pub async fn cloud_browser_vault_service_link(
        &self,
        vault_id: &str,
        vault_key: &str,
        linked_service: VaultLinkedService,
        token: &str,
        linked_service_data: serde_json::Value,
    ) -> Result<serde_json::Value, ScrapflyError> {
        let url = format!(
            "{}/vault/{}/service?key={}",
            rest_base(self.cloud_browser_host()),
            vault_id,
            self.api_key()
        );
        let url = Url::parse(&url)
            .map_err(|e| ScrapflyError::Config(format!("invalid vault url: {}", e)))?;
        let body = serde_json::json!({
            "linked_service": linked_service.as_str(),
            "token": token,
            "linked_service_data": strip_token_item_id(linked_service_data),
        });
        let body_bytes = serde_json::to_vec(&body)?;
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(
            "X-Vault-Key",
            HeaderValue::from_str(vault_key)
                .map_err(|_| ScrapflyError::Config("X-Vault-Key contained invalid bytes".into()))?,
        );
        let resp = self
            .send_with_retry(Method::POST, url, Some(headers), Some(body_bytes))
            .await?;
        let status = resp.status().as_u16();
        let body = resp.bytes().await.map_err(ScrapflyError::from)?;
        if status != 200 {
            return Err(from_response(status, &body, 0, false));
        }
        Ok(serde_json::from_slice(&body)?)
    }

    /// Update an existing link: rotate the service-account token, replace
    /// the selection rules, or both. `vault_key` is REQUIRED iff `token`
    /// is `Some` — a metadata-only update needs no key, the same rule as
    /// [`Client::cloud_browser_vault_item_update`].
    ///
    /// The provider itself cannot be switched here (the server keeps the
    /// stored `linked_service`), which is why there is no
    /// `linked_service` parameter.
    pub async fn cloud_browser_vault_service_update(
        &self,
        vault_id: &str,
        vault_key: Option<&str>,
        token: Option<&str>,
        linked_service_data: Option<serde_json::Value>,
    ) -> Result<serde_json::Value, ScrapflyError> {
        let url = format!(
            "{}/vault/{}/service?key={}",
            rest_base(self.cloud_browser_host()),
            vault_id,
            self.api_key()
        );
        let url = Url::parse(&url)
            .map_err(|e| ScrapflyError::Config(format!("invalid vault url: {}", e)))?;
        let mut body_map = serde_json::Map::new();
        if let Some(t) = token {
            body_map.insert("token".into(), serde_json::Value::String(t.into()));
        }
        if let Some(data) = linked_service_data {
            body_map.insert("linked_service_data".into(), strip_token_item_id(data));
        }
        let body_bytes = serde_json::to_vec(&serde_json::Value::Object(body_map))?;
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        if let Some(k) = vault_key {
            headers.insert(
                "X-Vault-Key",
                HeaderValue::from_str(k).map_err(|_| {
                    ScrapflyError::Config("X-Vault-Key contained invalid bytes".into())
                })?,
            );
        }
        let resp = self
            .send_with_retry(Method::PATCH, url, Some(headers), Some(body_bytes))
            .await?;
        let status = resp.status().as_u16();
        let body = resp.bytes().await.map_err(ScrapflyError::from)?;
        if status != 200 {
            return Err(from_response(status, &body, 0, false));
        }
        Ok(serde_json::from_slice(&body)?)
    }

    /// Unlink the provider. `keep_items = true` releases the mirrored rows
    /// as manual items; `false` DELETES them, which cannot be undone. The
    /// sealed service-account token is removed either way.
    ///
    /// The flag is always put on the wire: the server defaults to keeping
    /// the items, and no omission or transport quirk here may turn that
    /// into a delete. No vault key — nothing is sealed or opened.
    pub async fn cloud_browser_vault_service_unlink(
        &self,
        vault_id: &str,
        keep_items: bool,
    ) -> Result<serde_json::Value, ScrapflyError> {
        let url = format!(
            "{}/vault/{}/service?keep_items={}&key={}",
            rest_base(self.cloud_browser_host()),
            vault_id,
            keep_items,
            self.api_key()
        );
        let url = Url::parse(&url)
            .map_err(|e| ScrapflyError::Config(format!("invalid vault url: {}", e)))?;
        let resp = self
            .send_with_retry(Method::DELETE, url, None, None)
            .await?;
        let status = resp.status().as_u16();
        let body = resp.bytes().await.map_err(ScrapflyError::from)?;
        if status != 200 {
            return Err(from_response(status, &body, 0, false));
        }
        Ok(serde_json::from_slice(&body)?)
    }

    /// Force a sync now, bypassing both the TTL and the hour-long
    /// back-off a failed run leaves behind. Returns the flat report:
    /// `imported`, `updated`, `deleted`, `skipped`, `unmirrored`,
    /// `status`, `warnings`.
    ///
    /// The server's own budget is 25 s, inside the client's 160 s default
    /// timeout; a [`crate::client::ClientBuilder::timeout`] set below that
    /// budget cuts the call off before the server can answer.
    pub async fn cloud_browser_vault_service_sync(
        &self,
        vault_id: &str,
        vault_key: &str,
    ) -> Result<serde_json::Value, ScrapflyError> {
        let url = format!(
            "{}/vault/{}/service/sync?key={}",
            rest_base(self.cloud_browser_host()),
            vault_id,
            self.api_key()
        );
        let url = Url::parse(&url)
            .map_err(|e| ScrapflyError::Config(format!("invalid vault url: {}", e)))?;
        let mut headers = HeaderMap::new();
        headers.insert(
            "X-Vault-Key",
            HeaderValue::from_str(vault_key)
                .map_err(|_| ScrapflyError::Config("X-Vault-Key contained invalid bytes".into()))?,
        );
        let resp = self
            .send_with_retry(Method::POST, url, Some(headers), None)
            .await?;
        let status = resp.status().as_u16();
        let body = resp.bytes().await.map_err(ScrapflyError::from)?;
        if status != 200 {
            return Err(from_response(status, &body, 0, false));
        }
        Ok(serde_json::from_slice(&body)?)
    }

    /// Probe the provider credentials and enumerate what the service
    /// account can reach: `vaults_visible`, `item_count`, `warnings`.
    ///
    /// Both `linked_service` and `token` are optional; the server defaults an
    /// absent discriminator to [`VaultLinkedService::OnePassword`], so this is
    /// the only call taking it as an `Option`. Passing a `token`
    /// probes a vault that is not linked yet, which is how an upstream
    /// vault is chosen before committing to a link; `None` for both probes
    /// the token already sealed in the vault and therefore requires the
    /// vault to be linked. Nothing is persisted either way.
    ///
    /// The server's own budget is 10 s, inside the client's 160 s default
    /// timeout; a [`crate::client::ClientBuilder::timeout`] set below that
    /// budget cuts the call off before the server can answer.
    pub async fn cloud_browser_vault_service_test(
        &self,
        vault_id: &str,
        vault_key: &str,
        linked_service: Option<VaultLinkedService>,
        token: Option<&str>,
    ) -> Result<serde_json::Value, ScrapflyError> {
        let url = format!(
            "{}/vault/{}/service/test?key={}",
            rest_base(self.cloud_browser_host()),
            vault_id,
            self.api_key()
        );
        let url = Url::parse(&url)
            .map_err(|e| ScrapflyError::Config(format!("invalid vault url: {}", e)))?;
        let mut headers = HeaderMap::new();
        headers.insert(
            "X-Vault-Key",
            HeaderValue::from_str(vault_key)
                .map_err(|_| ScrapflyError::Config("X-Vault-Key contained invalid bytes".into()))?,
        );
        let mut body_map = serde_json::Map::new();
        if let Some(s) = linked_service {
            body_map.insert(
                "linked_service".into(),
                serde_json::Value::String(s.as_str().into()),
            );
        }
        if let Some(t) = token {
            body_map.insert("token".into(), serde_json::Value::String(t.into()));
        }
        // An empty request body is what selects the sealed-token probe, so
        // nothing is sent when neither field is set.
        let body_bytes = if body_map.is_empty() {
            None
        } else {
            headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
            Some(serde_json::to_vec(&serde_json::Value::Object(body_map))?)
        };
        let resp = self
            .send_with_retry(Method::POST, url, Some(headers), body_bytes)
            .await?;
        let status = resp.status().as_u16();
        let body = resp.bytes().await.map_err(ScrapflyError::from)?;
        if status != 200 {
            return Err(from_response(status, &body, 0, false));
        }
        Ok(serde_json::from_slice(&body)?)
    }

    /// Get debug recording playback metadata for a run. The response carries
    /// `available`, `status` (one of `ready`, `uploading`, `unavailable`,
    /// `disabled`), `metadata`, `video_url`, and `retry_after_ms`.
    pub async fn cloud_browser_playback(
        &self,
        run_id: &str,
    ) -> Result<serde_json::Value, ScrapflyError> {
        let url = format!(
            "{}/run/{}/playback?key={}",
            rest_base(self.cloud_browser_host()),
            run_id,
            self.api_key()
        );
        let url = Url::parse(&url)
            .map_err(|e| ScrapflyError::Config(format!("invalid playback url: {}", e)))?;
        let resp = self.send_with_retry(Method::GET, url, None, None).await?;
        let status = resp.status().as_u16();
        let body = resp.bytes().await.map_err(ScrapflyError::from)?;
        if status != 200 {
            return Err(from_response(status, &body, 0, false));
        }
        Ok(serde_json::from_slice(&body)?)
    }

    /// Poll the playback endpoint until the recording resolves to a terminal
    /// state (`ready` or `unavailable`) or the timeout elapses. Honours the
    /// server's `retry_after_ms` hint when present.
    pub async fn cloud_browser_wait_for_playback(
        &self,
        run_id: &str,
        timeout: std::time::Duration,
        fallback_interval: std::time::Duration,
    ) -> Result<serde_json::Value, ScrapflyError> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let playback = self.cloud_browser_playback(run_id).await?;
            let status = playback
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if status != "uploading" {
                return Ok(playback);
            }
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                return Ok(playback);
            }
            let retry_after_ms = playback
                .get("retry_after_ms")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            let next = if retry_after_ms > 0 {
                std::time::Duration::from_millis(retry_after_ms)
            } else {
                fallback_interval
            };
            tokio::time::sleep(next.min(remaining)).await;
        }
    }

    /// Terminate a Cloud Browser session.
    pub async fn cloud_browser_session_stop(&self, session_id: &str) -> Result<(), ScrapflyError> {
        if session_id.is_empty() {
            return Err(ScrapflyError::Config("session_id is required".into()));
        }
        let url = format!(
            "{}/session/{}/stop?key={}",
            rest_base(self.cloud_browser_host()),
            session_id,
            self.api_key()
        );
        let url = Url::parse(&url)
            .map_err(|e| ScrapflyError::Config(format!("invalid session url: {}", e)))?;
        let resp = self.send_with_retry(Method::POST, url, None, None).await?;
        let status = resp.status().as_u16();
        if status != 200 {
            let body = resp.bytes().await.map_err(ScrapflyError::from)?;
            return Err(from_response(status, &body, 0, false));
        }
        Ok(())
    }

    /// List all running Cloud Browser sessions.
    pub async fn cloud_browser_sessions(&self) -> Result<serde_json::Value, ScrapflyError> {
        let url = format!(
            "{}/sessions?key={}",
            rest_base(self.cloud_browser_host()),
            self.api_key()
        );
        let url = Url::parse(&url)
            .map_err(|e| ScrapflyError::Config(format!("invalid sessions url: {}", e)))?;
        let resp = self.send_with_retry(Method::GET, url, None, None).await?;
        let status = resp.status().as_u16();
        let body = resp.bytes().await.map_err(ScrapflyError::from)?;
        if status != 200 {
            return Err(from_response(status, &body, 0, false));
        }
        Ok(serde_json::from_slice(&body)?)
    }

    /// Download a debug session recording video (raw bytes).
    pub async fn cloud_browser_video(&self, run_id: &str) -> Result<Vec<u8>, ScrapflyError> {
        let url = format!(
            "{}/run/{}/video?key={}",
            rest_base(self.cloud_browser_host()),
            run_id,
            self.api_key()
        );
        let url = Url::parse(&url)
            .map_err(|e| ScrapflyError::Config(format!("invalid video url: {}", e)))?;
        let resp = self.send_with_retry(Method::GET, url, None, None).await?;
        let status = resp.status().as_u16();
        let body = resp.bytes().await.map_err(ScrapflyError::from)?;
        if status != 200 {
            return Err(from_response(status, &body, 0, false));
        }
        Ok(body.to_vec())
    }

    /// Get one running Cloud Browser session of the key's project and environment.
    pub async fn cloud_browser_session(
        &self,
        session_id: &str,
    ) -> Result<CloudBrowserSession, ScrapflyError> {
        let url = self.cloud_browser_rest_url(&[
            "session",
            Self::cloud_browser_id("session_id", session_id)?,
        ])?;
        let resp = self.send_with_retry(Method::GET, url, None, None).await?;
        Self::cloud_browser_answer(resp).await
    }

    /// Get a Cloud Browser run: its state, its time and bandwidth, and the API credits it costs.
    pub async fn cloud_browser_run_info(
        &self,
        run_id: &str,
    ) -> Result<CloudBrowserRunInfo, ScrapflyError> {
        let url = self.cloud_browser_rest_url(&[
            "run",
            Self::cloud_browser_id("run_id", run_id)?,
            "info",
        ])?;
        let resp = self.send_with_retry(Method::GET, url, None, None).await?;
        Self::cloud_browser_answer(resp).await
    }

    /// Stop a Cloud Browser run. It is sent once: a stop that went through answers 404 when it is sent again.
    pub async fn cloud_browser_run_stop(
        &self,
        run_id: &str,
    ) -> Result<CloudBrowserStopResult, ScrapflyError> {
        let url = self.cloud_browser_rest_url(&[
            "run",
            Self::cloud_browser_id("run_id", run_id)?,
            "stop",
        ])?;
        let resp = self.send_once(Method::POST, url, None, None).await?;
        Self::cloud_browser_answer(resp).await
    }

    /// `id` as one segment of a Cloud Browser REST path, refused before any request when it is empty, `.` or `..`:
    /// the path would name another route.
    fn cloud_browser_id<'a>(name: &str, id: &'a str) -> Result<&'a str, ScrapflyError> {
        match id {
            "" => Err(ScrapflyError::Config(format!("{name} is required"))),
            "." | ".." => Err(ScrapflyError::Config(format!("{name} {id:?} is not an id"))),
            _ => Ok(id),
        }
    }

    /// The Cloud Browser REST URL of `segments`, each one percent-encoded, with the key in the query.
    fn cloud_browser_rest_url(&self, segments: &[&str]) -> Result<Url, ScrapflyError> {
        let mut url = Url::parse(&rest_base(self.cloud_browser_host()))
            .map_err(|e| ScrapflyError::Config(format!("invalid cloud browser host: {}", e)))?;
        url.path_segments_mut()
            .map_err(|_| ScrapflyError::Config("invalid cloud browser host".into()))?
            .pop_if_empty()
            .extend(segments);
        url.query_pairs_mut().append_pair("key", self.api_key());
        Ok(url)
    }

    /// The 200 answer of a Cloud Browser REST call, decoded; any other status as its error.
    async fn cloud_browser_answer<T: DeserializeOwned>(
        resp: reqwest::Response,
    ) -> Result<T, ScrapflyError> {
        let status = resp.status().as_u16();
        let body = resp.bytes().await.map_err(ScrapflyError::from)?;
        if status != 200 {
            return Err(from_response(status, &body, 0, false));
        }
        Ok(serde_json::from_slice(&body)?)
    }
}
