//! Crawler endpoint configuration — ported from `sdk/go/config_crawler.go`.

use std::collections::{BTreeMap, HashSet};

use serde::{ser::Error, Serialize, Serializer};
use serde_json::Value;

use crate::enums::{CrawlerContentFormat, CrawlerWebhookEvent};
use crate::error::ScrapflyError;

/// Auto-refresh interval floor, in seconds (1 hour).
///
/// The floor decides the cost: a crawl refreshing every minute re-scrapes the
/// whole site 1,440 times a day.
pub const REFRESH_MIN_INTERVAL: u32 = 3600;
/// Auto-refresh interval ceiling, in seconds (90 days).
pub const REFRESH_MAX_INTERVAL: u32 = 90 * 24 * 3600;

/// Configuration for a `POST /crawl` request.
///
/// Exactly one URL source must be provided: `url` (seed crawl with
/// discovery), `url_list` (in-memory list, no discovery), or
/// `remote_url_list` (URL of a hosted text file fetched at crawl start, no
/// discovery). Other fields default to server-side values when zero.
#[derive(Debug, Clone, Default, Serialize)]
pub struct CrawlerConfig {
    /// Seed URL (must be HTTP/HTTPS). Mutually exclusive with `url_list`
    /// and `remote_url_list`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub url: String,
    /// Explicit URL list (no discovery). Mutually exclusive with `url`
    /// and `remote_url_list`. When set, the SDK posts the request as
    /// multipart/form-data so the URLs are uploaded as a streamed file
    /// payload rather than inlined into the JSON body.
    #[serde(skip)]
    pub url_list: Vec<String>,
    /// URL of a hosted text file (one URL per line) fetched at crawl
    /// start. Mutually exclusive with `url` and `url_list`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub remote_url_list: String,

    /// Max pages to crawl.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page_limit: Option<u32>,
    /// Max link-follow depth.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_depth: Option<u32>,
    /// Max duration (seconds, 15..=10800).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_duration: Option<u32>,
    /// Max API credit to spend (0 = no limit).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_api_credit: Option<u32>,

    /// Exclude these URL paths (≤100 entries).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub exclude_paths: Vec<String>,
    /// Restrict crawl to these paths (≤100 entries).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub include_only_paths: Vec<String>,

    /// Ignore the seed URL's base-path restriction.
    #[serde(skip_serializing_if = "is_false")]
    pub ignore_base_path_restriction: bool,
    /// Follow links to external domains.
    #[serde(skip_serializing_if = "is_false")]
    pub follow_external_links: bool,
    /// Whitelist of external domains (≤250 entries).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub allowed_external_domains: Vec<String>,

    /// Tri-state: None = unset (server default true), Some(v) = explicit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub follow_internal_subdomains: Option<bool>,
    /// Whitelist of internal subdomains (≤250 entries).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub allowed_internal_subdomains: Vec<String>,

    /// Request headers sent for every crawled page.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// Delay between requests (ms, 0..=15000).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delay: Option<u32>,
    /// Override User-Agent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_agent: Option<String>,
    /// Max concurrent workers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_concurrency: Option<u32>,
    /// Rendering delay (ms, 0..=25000).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rendering_delay: Option<u32>,

    /// Honor sitemaps.
    #[serde(skip_serializing_if = "is_false")]
    pub use_sitemaps: bool,
    /// Follow `nofollow` links anyway.
    #[serde(skip_serializing_if = "is_false")]
    pub ignore_no_follow: bool,

    /// Tri-state: None = server default (true).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub respect_robots_txt: Option<bool>,

    /// Enable cache.
    #[serde(skip_serializing_if = "is_false")]
    pub cache: bool,
    /// Cache TTL seconds (0..=604800).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_ttl: Option<u32>,
    /// Force cache refresh.
    #[serde(skip_serializing_if = "is_false")]
    pub cache_clear: bool,

    /// Desired content formats.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub content_formats: Vec<CrawlerContentFormat>,
    /// Extraction rules by path pattern: an object, or an array of
    /// `[pattern, rule]` pairs. An object is sent sorted by pattern, unless the
    /// program turns on serde_json's `preserve_order`. The pairs are sent as an
    /// object in the order given: use them, or
    /// [`CrawlerConfigBuilder::ordered_extraction_rules`], when patterns overlap.
    /// A config turned into a [`Value`], for a schedule, does not keep that order.
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "serialize_extraction_rules"
    )]
    pub extraction_rules: Option<Value>,

    /// Build a search index while the crawl runs. Query it with
    /// [`crate::Client::crawl_search`] / [`crate::Client::crawl_prompt`] once ready.
    #[serde(skip_serializing_if = "is_false")]
    pub search: bool,

    /// Keep this crawl fresh: re-scrape its own URLs in place on a period,
    /// under the same crawler UUID and the same artifacts. Only pages whose
    /// content changed are re-indexed and pages that disappeared are dropped.
    #[serde(skip_serializing_if = "is_false")]
    pub refresh: bool,

    /// Period between refresh runs, in seconds
    /// ([`REFRESH_MIN_INTERVAL`]..=[`REFRESH_MAX_INTERVAL`]). `None` leaves
    /// the server default period.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refresh_interval: Option<u32>,

    /// Enable the Unblocker (anti-bot bypass).
    ///
    /// The field keeps the deprecated `asp` name on purpose: this struct
    /// derives `Serialize`, so the Rust field name *is* the `POST /crawl`
    /// body key, and the wire key does not change in this release.
    /// `CrawlerConfigBuilder::unblocker` is the current input name and
    /// writes here; `#[serde(alias)]` would not help since it is
    /// deserialize-only. [`set_unblocker`](Self::set_unblocker) writes the
    /// same slot after `build()`.
    #[serde(skip_serializing_if = "is_false")]
    pub asp: bool,
    /// Proxy pool: `public_datacenter_pool` (the default),
    /// `public_residential_pool` or `public_tor_pool`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy_pool: Option<String>,
    /// Proxy country.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,

    /// Webhook name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub webhook_name: Option<String>,
    /// Webhook events.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub webhook_events: Vec<CrawlerWebhookEvent>,
}

fn is_false(v: &bool) -> bool {
    !*v
}

/// Read the `[pattern, rule]` pairs of the extraction rules. An entry that is
/// no pair and a pattern given twice are errors.
fn rule_pairs(entries: &[Value]) -> Result<Vec<(&str, &Value)>, String> {
    let mut patterns = HashSet::new();
    entries
        .iter()
        .map(|entry| {
            let Some([Value::String(pattern), rule]) = entry.as_array().map(Vec::as_slice) else {
                return Err(format!(
                    "extraction_rules must hold [pattern, rule] pairs, got {entry}"
                ));
            };
            if !patterns.insert(pattern) {
                return Err(format!(
                    "extraction_rules has two rules for the pattern {pattern:?}"
                ));
            }
            Ok((pattern.as_str(), rule))
        })
        .collect()
}

/// Write the extraction rules as an object, pairs in the order of the array.
fn serialize_extraction_rules<S: Serializer>(
    rules: &Option<Value>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match rules {
        Some(Value::Array(entries)) => {
            serializer.collect_map(rule_pairs(entries).map_err(S::Error::custom)?)
        }
        rules => rules.serialize(serializer),
    }
}

impl CrawlerConfig {
    /// Start a builder for `url` (seed-URL crawl with discovery).
    pub fn builder(url: impl Into<String>) -> CrawlerConfigBuilder {
        CrawlerConfigBuilder {
            cfg: CrawlerConfig {
                url: url.into(),
                ..Default::default()
            },
            unblocker_input: false,
            asp_set: false,
            unblocker_set: false,
            ordered_rules: None,
        }
    }

    /// Start a builder for an explicit `url_list` (no discovery). The SDK
    /// will post this configuration as multipart/form-data so the URLs are
    /// uploaded as a streamed file payload.
    pub fn builder_url_list(
        urls: impl IntoIterator<Item = impl Into<String>>,
    ) -> CrawlerConfigBuilder {
        CrawlerConfigBuilder {
            cfg: CrawlerConfig {
                url_list: urls.into_iter().map(Into::into).collect(),
                ..Default::default()
            },
            unblocker_input: false,
            asp_set: false,
            unblocker_set: false,
            ordered_rules: None,
        }
    }

    /// Start a builder for `remote_url_list` (no discovery, list fetched
    /// from the given URL at crawl start).
    pub fn builder_remote_url_list(url: impl Into<String>) -> CrawlerConfigBuilder {
        CrawlerConfigBuilder {
            cfg: CrawlerConfig {
                remote_url_list: url.into(),
                ..Default::default()
            },
            unblocker_input: false,
            asp_set: false,
            unblocker_set: false,
            ordered_rules: None,
        }
    }

    /// Whether the Unblocker is on for this crawl.
    ///
    /// Reads the [`asp`](Self::asp) field, which is the resolved value:
    /// [`CrawlerConfigBuilder`] collapses the `unblocker` and `asp` inputs
    /// onto it at `build()` time.
    pub fn unblocker_enabled(&self) -> bool {
        self.asp
    }

    /// Turn the Unblocker on or off after `build()`, under the current name.
    ///
    /// Writes the same single slot the [`asp`](Self::asp) field is, so the
    /// two names can never disagree.
    pub fn set_unblocker(&mut self, v: bool) {
        self.asp = v;
    }

    /// Validate numeric bounds + list sizes. Ported from
    /// `sdk/go/config_crawler.go::validateBounds`.
    pub fn validate(&self) -> Result<(), ScrapflyError> {
        let has_seed = !self.url.is_empty();
        let has_list = !self.url_list.is_empty();
        let has_remote = !self.remote_url_list.is_empty();
        let count = (has_seed as u8) + (has_list as u8) + (has_remote as u8);
        if count == 0 {
            return Err(ScrapflyError::Config(
                "provide one of url, url_list, or remote_url_list".into(),
            ));
        }
        if count > 1 {
            return Err(ScrapflyError::Config(
                "only one of url, url_list, or remote_url_list can be set".into(),
            ));
        }
        if let Some(d) = self.max_duration {
            if !(15..=10800).contains(&d) {
                return Err(ScrapflyError::Config(format!(
                    "max_duration must be between 15 and 10800 seconds, got {}",
                    d
                )));
            }
        }
        if let Some(rd) = self.rendering_delay {
            if rd > 25000 {
                return Err(ScrapflyError::Config(format!(
                    "rendering_delay must be between 0 and 25000 ms, got {}",
                    rd
                )));
            }
        }
        if let Some(delay) = self.delay {
            if delay > 15000 {
                return Err(ScrapflyError::Config(format!(
                    "delay must be between 0 and 15000 ms, got {}",
                    delay
                )));
            }
        }
        if let Some(ttl) = self.cache_ttl {
            if ttl > 604800 {
                return Err(ScrapflyError::Config(format!(
                    "cache_ttl must be between 0 and 604800 seconds, got {}",
                    ttl
                )));
            }
        }
        if self.exclude_paths.len() > 100 {
            return Err(ScrapflyError::Config(format!(
                "exclude_paths is limited to 100 entries, got {}",
                self.exclude_paths.len()
            )));
        }
        if self.include_only_paths.len() > 100 {
            return Err(ScrapflyError::Config(format!(
                "include_only_paths is limited to 100 entries, got {}",
                self.include_only_paths.len()
            )));
        }
        if !self.exclude_paths.is_empty() && !self.include_only_paths.is_empty() {
            return Err(ScrapflyError::Config(
                "exclude_paths and include_only_paths are mutually exclusive".into(),
            ));
        }
        if self.allowed_external_domains.len() > 250 {
            return Err(ScrapflyError::Config(format!(
                "allowed_external_domains is limited to 250 entries, got {}",
                self.allowed_external_domains.len()
            )));
        }
        if self.allowed_internal_subdomains.len() > 250 {
            return Err(ScrapflyError::Config(format!(
                "allowed_internal_subdomains is limited to 250 entries, got {}",
                self.allowed_internal_subdomains.len()
            )));
        }
        if let Some(Value::Array(entries)) = &self.extraction_rules {
            rule_pairs(entries).map_err(ScrapflyError::Config)?;
        }
        if let Some(interval) = self.refresh_interval {
            if !(REFRESH_MIN_INTERVAL..=REFRESH_MAX_INTERVAL).contains(&interval) {
                return Err(ScrapflyError::Config(format!(
                    "refresh_interval must be between {} and {} seconds, got {}",
                    REFRESH_MIN_INTERVAL, REFRESH_MAX_INTERVAL, interval
                )));
            }
            // A period with the feature off would silently never run.
            if !self.refresh {
                return Err(ScrapflyError::Config(
                    "refresh_interval requires refresh = true".into(),
                ));
            }
        }
        Ok(())
    }

    /// Serialize into the JSON body the crawler endpoint expects. Used
    /// for seed-URL crawls and remote_url_list crawls. For in-memory URL
    /// lists the SDK switches to multipart (see `to_multipart_body`).
    pub fn to_json_body(&self) -> Result<Vec<u8>, ScrapflyError> {
        self.validate()?;
        Ok(serde_json::to_vec(self)?)
    }

    /// Build a multipart/form-data body for `POST /crawl` when an in-memory
    /// `url_list` is supplied. The `config` part carries the JSON config
    /// (without url_list) and the `urls` part carries the URLs as
    /// text/plain, one per line. Returns the body bytes and the matching
    /// Content-Type header (with the boundary baked in).
    pub fn to_multipart_body(&self) -> Result<(Vec<u8>, String), ScrapflyError> {
        self.validate()?;
        if self.url_list.is_empty() {
            return Err(ScrapflyError::Config(
                "to_multipart_body requires url_list to be set".into(),
            ));
        }

        // Boundary derived from the SDK name + a short random tail. The
        // value is opaque to the server; it just needs to be unique within
        // the request and absent from the body content (URLs and JSON).
        let boundary = format!("scrapfly-rs-{:016x}", rand_u64());
        let config_json = serde_json::to_vec(self)?;
        let urls_blob = self.url_list.join("\n");

        let mut buf: Vec<u8> = Vec::with_capacity(config_json.len() + urls_blob.len() + 256);
        buf.extend_from_slice(format!("--{}\r\n", boundary).as_bytes());
        buf.extend_from_slice(
            b"Content-Disposition: form-data; name=\"config\"; filename=\"config.json\"\r\n",
        );
        buf.extend_from_slice(b"Content-Type: application/json\r\n\r\n");
        buf.extend_from_slice(&config_json);
        buf.extend_from_slice(b"\r\n");
        buf.extend_from_slice(format!("--{}\r\n", boundary).as_bytes());
        buf.extend_from_slice(
            b"Content-Disposition: form-data; name=\"urls\"; filename=\"urls.txt\"\r\n",
        );
        buf.extend_from_slice(b"Content-Type: text/plain\r\n\r\n");
        buf.extend_from_slice(urls_blob.as_bytes());
        buf.extend_from_slice(b"\r\n");
        buf.extend_from_slice(format!("--{}--\r\n", boundary).as_bytes());

        Ok((buf, format!("multipart/form-data; boundary={}", boundary)))
    }
}

// Small non-crypto random for the multipart boundary. We use a fast,
// dependency-free PRNG seeded from the system clock — the boundary just
// needs to be unique within the request, not cryptographically secure.
fn rand_u64() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    // splitmix64 step from the source paper — adequate for boundary tags.
    let mut z = nanos.wrapping_add(0x9E3779B97F4A7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
    z ^ (z >> 31)
}

/// Builder for [`CrawlerConfig`].
#[derive(Debug, Clone)]
pub struct CrawlerConfigBuilder {
    cfg: CrawlerConfig,
    // `CrawlerConfig` has no `unblocker` field — it derives Serialize, so a
    // field of that name would put `unblocker` in the POST /crawl body. The
    // input is parked here and folded onto `cfg.asp` at build() time.
    unblocker_input: bool,
    // Which of the two input names the caller actually reached for. A plain
    // `bool` cannot tell "not supplied" from "supplied false", and the
    // decided precedence needs that distinction to let `.asp(false)` veto
    // `.unblocker(true)` regardless of call order.
    asp_set: bool,
    unblocker_set: bool,
    // `[pattern, rule]` pairs, folded onto `cfg.extraction_rules` at build() time.
    ordered_rules: Option<Vec<Value>>,
}

impl CrawlerConfigBuilder {
    /// Set page limit.
    pub fn page_limit(mut self, v: u32) -> Self {
        self.cfg.page_limit = Some(v);
        self
    }
    /// Set max depth.
    pub fn max_depth(mut self, v: u32) -> Self {
        self.cfg.max_depth = Some(v);
        self
    }
    /// Set max duration (seconds).
    pub fn max_duration(mut self, v: u32) -> Self {
        self.cfg.max_duration = Some(v);
        self
    }
    /// Set max API credit.
    pub fn max_api_credit(mut self, v: u32) -> Self {
        self.cfg.max_api_credit = Some(v);
        self
    }
    /// Set exclude paths.
    pub fn exclude_paths(mut self, v: Vec<String>) -> Self {
        self.cfg.exclude_paths = v;
        self
    }
    /// Set include-only paths.
    pub fn include_only_paths(mut self, v: Vec<String>) -> Self {
        self.cfg.include_only_paths = v;
        self
    }
    /// Ignore base-path restriction.
    pub fn ignore_base_path_restriction(mut self, v: bool) -> Self {
        self.cfg.ignore_base_path_restriction = v;
        self
    }
    /// Follow external links.
    pub fn follow_external_links(mut self, v: bool) -> Self {
        self.cfg.follow_external_links = v;
        self
    }
    /// Set allowed external domains.
    pub fn allowed_external_domains(mut self, v: Vec<String>) -> Self {
        self.cfg.allowed_external_domains = v;
        self
    }
    /// Tri-state follow-internal-subdomains.
    pub fn follow_internal_subdomains(mut self, v: bool) -> Self {
        self.cfg.follow_internal_subdomains = Some(v);
        self
    }
    /// Set allowed internal subdomains.
    pub fn allowed_internal_subdomains(mut self, v: Vec<String>) -> Self {
        self.cfg.allowed_internal_subdomains = v;
        self
    }
    /// Add header.
    pub fn header(mut self, k: impl Into<String>, v: impl Into<String>) -> Self {
        self.cfg.headers.insert(k.into(), v.into());
        self
    }
    /// Set delay (ms).
    pub fn delay(mut self, v: u32) -> Self {
        self.cfg.delay = Some(v);
        self
    }
    /// Set User-Agent.
    pub fn user_agent(mut self, v: impl Into<String>) -> Self {
        self.cfg.user_agent = Some(v.into());
        self
    }
    /// Set max concurrency.
    pub fn max_concurrency(mut self, v: u32) -> Self {
        self.cfg.max_concurrency = Some(v);
        self
    }
    /// Set rendering delay (ms).
    pub fn rendering_delay(mut self, v: u32) -> Self {
        self.cfg.rendering_delay = Some(v);
        self
    }
    /// Honor sitemaps.
    pub fn use_sitemaps(mut self, v: bool) -> Self {
        self.cfg.use_sitemaps = v;
        self
    }
    /// Ignore nofollow.
    pub fn ignore_no_follow(mut self, v: bool) -> Self {
        self.cfg.ignore_no_follow = v;
        self
    }
    /// Tri-state respect-robots-txt.
    pub fn respect_robots_txt(mut self, v: bool) -> Self {
        self.cfg.respect_robots_txt = Some(v);
        self
    }
    /// Enable cache.
    pub fn cache(mut self, v: bool) -> Self {
        self.cfg.cache = v;
        self
    }
    /// Cache TTL.
    pub fn cache_ttl(mut self, v: u32) -> Self {
        self.cfg.cache_ttl = Some(v);
        self
    }
    /// Force cache refresh.
    pub fn cache_clear(mut self, v: bool) -> Self {
        self.cfg.cache_clear = v;
        self
    }
    /// Add content format.
    pub fn content_format(mut self, v: CrawlerContentFormat) -> Self {
        self.cfg.content_formats.push(v);
        self
    }
    /// Set the extraction rules by path pattern. Use
    /// [`ordered_extraction_rules`](Self::ordered_extraction_rules) when patterns
    /// overlap: an object is sent sorted by pattern, unless the program turns on
    /// serde_json's `preserve_order`.
    pub fn extraction_rules(mut self, v: Value) -> Self {
        self.cfg.extraction_rules = Some(v);
        self
    }
    /// Set the extraction rules as pairs of a path pattern and its rule, sent
    /// in the order given.
    pub fn ordered_extraction_rules(
        mut self,
        rules: impl IntoIterator<Item = (impl Into<String>, Value)>,
    ) -> Self {
        self.ordered_rules = Some(
            rules
                .into_iter()
                .map(|(pattern, rule)| Value::Array(vec![Value::String(pattern.into()), rule]))
                .collect(),
        );
        self
    }
    /// Build a search index while the crawl runs.
    pub fn search(mut self, v: bool) -> Self {
        self.cfg.search = v;
        self
    }
    /// Keep this crawl fresh by re-scraping its own URLs in place.
    pub fn refresh(mut self, v: bool) -> Self {
        self.cfg.refresh = v;
        self
    }
    /// Period between refresh runs, in seconds.
    pub fn refresh_interval(mut self, v: u32) -> Self {
        self.cfg.refresh_interval = Some(v);
        self
    }
    /// Enable the Unblocker (anti-bot bypass).
    pub fn unblocker(mut self, v: bool) -> Self {
        self.unblocker_input = v;
        self.unblocker_set = true;
        self
    }
    /// Enable the Unblocker under its deprecated name: use
    /// [`unblocker`](Self::unblocker).
    ///
    /// When both names are supplied this one wins, in either call order.
    pub fn asp(mut self, v: bool) -> Self {
        self.cfg.asp = v;
        self.asp_set = true;
        self
    }
    /// Set the proxy pool of every crawled page, e.g.
    /// `ProxyPool::PublicResidentialPool`.
    pub fn proxy_pool(mut self, v: impl Into<String>) -> Self {
        self.cfg.proxy_pool = Some(v.into());
        self
    }
    /// Set country.
    pub fn country(mut self, v: impl Into<String>) -> Self {
        self.cfg.country = Some(v.into());
        self
    }
    /// Set webhook name.
    pub fn webhook_name(mut self, v: impl Into<String>) -> Self {
        self.cfg.webhook_name = Some(v.into());
        self
    }
    /// Add webhook event.
    pub fn webhook_event(mut self, v: CrawlerWebhookEvent) -> Self {
        self.cfg.webhook_events.push(v);
        self
    }
    /// Finalize the builder.
    pub fn build(self) -> Result<CrawlerConfig, ScrapflyError> {
        let CrawlerConfigBuilder {
            mut cfg,
            unblocker_input,
            asp_set,
            unblocker_set,
            ordered_rules,
        } = self;

        // Fixed precedence, identical in every Scrapfly SDK: a supplied
        // `asp` wins, `unblocker` decides only when `asp` was not supplied.
        // The result lands on `cfg.asp` because that field name is the wire
        // key (this struct derives Serialize) and the wire key does not
        // change in this release.
        if !asp_set && unblocker_set {
            cfg.asp = unblocker_input;
        }

        if let Some(entries) = ordered_rules {
            if cfg.extraction_rules.is_some() {
                return Err(ScrapflyError::Config(
                    "extraction_rules and ordered_extraction_rules are mutually exclusive".into(),
                ));
            }
            if !entries.is_empty() {
                cfg.extraction_rules = Some(Value::Array(entries));
            }
        }

        cfg.validate()?;
        Ok(cfg)
    }
}
