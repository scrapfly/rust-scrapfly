//! Offline unit tests — serialization, bounds validation, parser, error classifier.

use scrapfly_sdk::config::crawler::{REFRESH_MAX_INTERVAL, REFRESH_MIN_INTERVAL};
use scrapfly_sdk::config::scrape::ScrapeConfig;
use scrapfly_sdk::result::crawler::CrawlerUrls;
use scrapfly_sdk::{
    BrowserConfig, Client, CrawlPromptOptions, CrawlRefreshSettings, CrawlSearchOptions,
    CrawlerConfig, CrawlerPromptDone, CrawlerPromptEvent, CrawlerRefreshState, CrawlerSearchMode,
    CrawlerSearchResponse, CrawlerStatus, CrawlerWebhook, CrawlerWebhookEvent, NetworkPolicy,
    ScrapflyError, VaultLinkedService,
};

#[test]
fn scrape_config_query_pairs_basic() {
    let cfg = ScrapeConfig::builder("https://web-scraping.dev")
        .render_js(true)
        .asp(true)
        .country("US")
        .header("X-Test", "value")
        .cookie("sid", "abc")
        .tag("a")
        .tag("b")
        .build()
        .expect("build");
    let pairs = cfg.to_query_pairs().expect("pairs");
    let as_map: std::collections::HashMap<_, _> = pairs.iter().cloned().collect();
    assert_eq!(
        as_map.get("url"),
        Some(&"https://web-scraping.dev".to_string())
    );
    assert_eq!(as_map.get("render_js"), Some(&"true".to_string()));
    assert_eq!(as_map.get("asp"), Some(&"true".to_string()));
    assert_eq!(as_map.get("country"), Some(&"us".to_string()));
    assert_eq!(as_map.get("headers[x-test]"), Some(&"value".to_string()));
    assert_eq!(as_map.get("headers[cookie]"), Some(&"sid=abc".to_string()));
    assert_eq!(as_map.get("tags"), Some(&"a,b".to_string()));
}

#[test]
fn scrape_config_cookie_merges_with_existing_cookie_header() {
    let cfg = ScrapeConfig::builder("https://web-scraping.dev")
        .header("Cookie", "existing=1")
        .cookie("sid", "abc")
        .build()
        .expect("build");
    let pairs = cfg.to_query_pairs().expect("pairs");
    let cookie = pairs
        .iter()
        .find(|(k, _)| k == "headers[cookie]")
        .map(|(_, v)| v.clone())
        .expect("cookie header");
    assert!(cookie.contains("existing=1"));
    assert!(cookie.contains("sid=abc"));
}

#[test]
fn scrape_config_js_base64() {
    let cfg = ScrapeConfig::builder("https://web-scraping.dev")
        .render_js(true)
        .js("window.foo = 1;")
        .build()
        .expect("build");
    let pairs = cfg.to_query_pairs().expect("pairs");
    let js_val = pairs
        .iter()
        .find(|(k, _)| k == "js")
        .map(|(_, v)| v.clone())
        .expect("js param");
    // base64url without padding
    assert!(!js_val.contains('='));
    assert!(!js_val.contains('+'));
    assert!(!js_val.contains('/'));
}

#[test]
fn scrape_config_extraction_mutual_exclusion() {
    let err = ScrapeConfig::builder("https://web-scraping.dev")
        .extraction_prompt("x")
        .extraction_template("y")
        .build()
        .err();
    assert!(matches!(err, Some(ScrapflyError::Config(_))));
}

#[test]
fn crawler_bounds_max_duration_out_of_range() {
    let err = CrawlerConfig::builder("https://web-scraping.dev")
        .max_duration(5)
        .build()
        .err();
    assert!(matches!(err, Some(ScrapflyError::Config(_))));
    let err = CrawlerConfig::builder("https://web-scraping.dev")
        .max_duration(99999)
        .build()
        .err();
    assert!(matches!(err, Some(ScrapflyError::Config(_))));
}

#[test]
fn crawler_bounds_rendering_delay() {
    let err = CrawlerConfig::builder("https://web-scraping.dev")
        .rendering_delay(30000)
        .build()
        .err();
    assert!(matches!(err, Some(ScrapflyError::Config(_))));
}

#[test]
fn crawler_bounds_exclude_paths_limit() {
    let paths: Vec<String> = (0..101).map(|i| format!("/p{}", i)).collect();
    let err = CrawlerConfig::builder("https://web-scraping.dev")
        .exclude_paths(paths)
        .build()
        .err();
    assert!(matches!(err, Some(ScrapflyError::Config(_))));
}

#[test]
fn crawler_urls_parse_visited() {
    let body =
        "https://web-scraping.dev/1\nhttps://web-scraping.dev/2\n\nhttps://web-scraping.dev/3\n";
    let parsed = CrawlerUrls::from_text(body, "visited", 1, 100);
    assert_eq!(parsed.urls.len(), 3);
    assert_eq!(parsed.urls[0].url, "https://web-scraping.dev/1");
    assert_eq!(parsed.urls[0].status, "visited");
    assert_eq!(parsed.urls[0].reason, "");
}

#[test]
fn crawler_urls_parse_failed_with_reason() {
    let body = "https://web-scraping.dev/1,connect timeout\nhttps://web-scraping.dev/2,dns error\n";
    let parsed = CrawlerUrls::from_text(body, "failed", 2, 50);
    assert_eq!(parsed.urls.len(), 2);
    assert_eq!(parsed.urls[0].url, "https://web-scraping.dev/1");
    assert_eq!(parsed.urls[0].reason, "connect timeout");
    assert_eq!(parsed.page, 2);
    assert_eq!(parsed.per_page, 50);
}

#[test]
fn error_classifier_429() {
    let body = br#"{"message":"slow down","code":"ERR::THROTTLE::TOO_MANY_REQUESTS"}"#;
    let err = scrapfly_sdk::error::from_response(429, body, 5000, false);
    assert!(matches!(err, ScrapflyError::TooManyRequests(_)));
}

#[test]
fn error_classifier_401() {
    let body = br#"{"message":"bad key","code":"ERR::AUTH::INVALID_KEY"}"#;
    let err = scrapfly_sdk::error::from_response(401, body, 0, false);
    assert!(matches!(err, ScrapflyError::ApiClient(_)));
}

#[test]
fn error_classifier_scrape_failed() {
    let body = br#"{"message":"target refused","code":"ERR::SCRAPE::NETWORK_ERROR"}"#;
    let err = scrapfly_sdk::error::from_response(400, body, 0, false);
    assert!(matches!(err, ScrapflyError::ScrapeFailed(_)));
}

#[test]
fn error_classifier_crawler() {
    let body = br#"{"message":"not found","code":"ERR::CRAWLER::NOT_FOUND"}"#;
    let err = scrapfly_sdk::error::from_response(404, body, 0, true);
    assert!(matches!(err, ScrapflyError::CrawlerFailed(_)));
}

#[test]
fn error_classifier_5xx() {
    let err = scrapfly_sdk::error::from_response(503, b"{}", 0, false);
    assert!(matches!(err, ScrapflyError::ApiServer(_)));
}

#[test]
fn session_sticky_proxy_false_is_sent() {
    // false must reach the wire — omitting it lets the API default to
    // sticky=true with a session, so the user could never disable it.
    let cfg = ScrapeConfig::builder("https://web-scraping.dev")
        .session("s1")
        .session_sticky_proxy(false)
        .build()
        .expect("build");
    let pairs = cfg.to_query_pairs().expect("pairs");
    let as_map: std::collections::HashMap<_, _> = pairs.iter().cloned().collect();
    assert_eq!(
        as_map.get("session_sticky_proxy"),
        Some(&"false".to_string())
    );
}

#[test]
fn session_sticky_proxy_true_is_sent() {
    let cfg = ScrapeConfig::builder("https://web-scraping.dev")
        .session("s1")
        .session_sticky_proxy(true)
        .build()
        .expect("build");
    let pairs = cfg.to_query_pairs().expect("pairs");
    let as_map: std::collections::HashMap<_, _> = pairs.iter().cloned().collect();
    assert_eq!(
        as_map.get("session_sticky_proxy"),
        Some(&"true".to_string())
    );
}

#[test]
fn session_sticky_proxy_default_is_true() {
    // Builder defaults sticky on; a session config that never sets it must
    // still send true (matches the API default).
    let cfg = ScrapeConfig::builder("https://web-scraping.dev")
        .session("s1")
        .build()
        .expect("build");
    let pairs = cfg.to_query_pairs().expect("pairs");
    let as_map: std::collections::HashMap<_, _> = pairs.iter().cloned().collect();
    assert_eq!(
        as_map.get("session_sticky_proxy"),
        Some(&"true".to_string())
    );
}

#[test]
fn session_sticky_proxy_omitted_without_session() {
    let cfg = ScrapeConfig::builder("https://web-scraping.dev")
        .session_sticky_proxy(true)
        .build()
        .expect("build");
    let pairs = cfg.to_query_pairs().expect("pairs");
    assert!(!pairs.iter().any(|(k, _)| k == "session_sticky_proxy"));
}

// The API stores "<project_salt>-<vnc_password>" and native VNC clients must
// send that exact string, so the separator and the 8-char salt width are a wire
// contract. VNC_TEST_SALT is hardcoded rather than recomputed so a change to the
// derivation fails the test instead of moving with it.
const VNC_TEST_API_KEY: &str = "scp-test-0000000000000000000000000000000000";
const VNC_TEST_SALT: &str = "701018da";

#[test]
fn vnc_client_password_matches_server_salting() {
    let cfg = BrowserConfig {
        enable_vnc: true,
        vnc_password: Some("hunter2".into()),
        ..Default::default()
    };
    assert_eq!(
        cfg.vnc_client_password(VNC_TEST_API_KEY),
        Some(format!("{VNC_TEST_SALT}-hunter2"))
    );
}

#[test]
fn vnc_client_password_none_when_server_would_not_salt() {
    let cases = [
        ("password unset", true, None),
        ("password empty", true, Some(String::new())),
        ("vnc disabled", false, Some("hunter2".to_string())),
    ];

    for (case, enable_vnc, vnc_password) in cases {
        let cfg = BrowserConfig {
            enable_vnc,
            vnc_password,
            ..Default::default()
        };
        assert_eq!(cfg.vnc_client_password(VNC_TEST_API_KEY), None, "{case}");
    }
}

#[test]
fn cloud_browser_network_policy() {
    let client = Client::builder().api_key(VNC_TEST_API_KEY).build().unwrap();
    for (policy, expected) in [
        (None, None),
        (Some(NetworkPolicy::default()), None),
        (
            Some(NetworkPolicy::default().block("httpbin.dev")),
            Some(serde_json::json!({"block": ["httpbin.dev"]})),
        ),
        (
            Some(NetworkPolicy::default().allow("web-scraping.dev")),
            Some(serde_json::json!({"allow": ["web-scraping.dev"]})),
        ),
        (
            Some(
                NetworkPolicy::default()
                    .allow("web-scraping.dev")
                    .allow("2001:db8::1")
                    .block("ads.web-scraping.dev"),
            ),
            Some(serde_json::json!({
                "allow": ["web-scraping.dev", "2001:db8::1"],
                "block": ["ads.web-scraping.dev"],
            })),
        ),
    ] {
        let config = BrowserConfig {
            network_policy: policy,
            ..Default::default()
        };
        let url = url::Url::parse(&client.cloud_browser_url(&config)).unwrap();
        let values: Vec<serde_json::Value> = url
            .query_pairs()
            .filter(|(name, _)| name == "network_policy")
            .map(|(_, json)| serde_json::from_str(&json).unwrap())
            .collect();
        assert_eq!(values, expected.into_iter().collect::<Vec<_>>());
    }
}

// target_url is what lets the server route the session to a proxy that serves
// the destination, and routing is decided once when the session opens, so the
// parameter has to reach the wire rather than merely being stored on the
// config.
#[test]
fn cloud_browser_url_sends_target_url() {
    let client = Client::builder()
        .api_key(VNC_TEST_API_KEY.to_string())
        .build()
        .expect("client");
    let cfg = BrowserConfig {
        target_url: Some("https://web-scraping.dev/products".to_string()),
        ..Default::default()
    };

    let url = client.cloud_browser_url(&cfg);

    assert!(
        url.contains("target_url=https%3A%2F%2Fweb-scraping.dev%2Fproducts"),
        "target_url missing or unescaped in {url}"
    );
}

#[test]
fn cloud_browser_url_has_a_path_before_its_query() {
    for host in [
        "wss://browser.scrapfly.io",
        "https://browser.scrapfly.io",
        "browser.scrapfly.io:8443",
    ] {
        let client = Client::builder()
            .api_key(VNC_TEST_API_KEY.to_string())
            .cloud_browser_host(host)
            .build()
            .expect("client");
        let url = client.cloud_browser_url(&BrowserConfig::default());
        let request_target = url.split_once("://").map(|(_, rest)| rest).unwrap_or(&url);
        assert!(
            request_target.contains("/?api_key="),
            "no path before the query in {url}"
        );
    }

    let client = Client::builder()
        .api_key(VNC_TEST_API_KEY.to_string())
        .cloud_browser_host("wss://browser.scrapfly.io/cdp")
        .build()
        .expect("client");
    let url = client.cloud_browser_url(&BrowserConfig::default());
    assert!(
        url.starts_with("wss://browser.scrapfly.io/cdp?api_key="),
        "path changed in {url}"
    );

    let client = Client::builder()
        .api_key(VNC_TEST_API_KEY.to_string())
        .cloud_browser_host("wss://browser.scrapfly.io/?region=eu")
        .build()
        .expect("client");
    let url = client.cloud_browser_url(&BrowserConfig::default());
    assert!(
        url.starts_with("wss://browser.scrapfly.io/?region=eu&api_key="),
        "host query lost in {url}"
    );
}

#[test]
fn cloud_browser_url_sends_downloads_stream() {
    let client = Client::builder()
        .api_key(VNC_TEST_API_KEY.to_string())
        .build()
        .expect("client");
    let cfg = BrowserConfig {
        downloads_stream: true,
        ..Default::default()
    };
    assert!(client
        .cloud_browser_url(&cfg)
        .contains("downloads_stream=true"));
    assert!(!client
        .cloud_browser_url(&BrowserConfig::default())
        .contains("downloads_stream"));
}

#[test]
fn cloud_browser_basic_auth() {
    let cfg = BrowserConfig {
        proxy_pool: Some("datacenter".into()),
        ..Default::default()
    };
    for (basic_auth, url, authorization) in [
        (
            true,
            "wss://browser.scrapfly.io/?proxy_pool=datacenter",
            Some("Basic c2NwLXRlc3Qta2V5Og=="),
        ),
        (
            false,
            "wss://browser.scrapfly.io/?api_key=scp-test-key&proxy_pool=datacenter",
            None,
        ),
    ] {
        let client = Client::builder()
            .api_key("scp-test-key".to_string())
            .cloud_browser_basic_auth(basic_auth)
            .build()
            .expect("client");

        let headers = client.cloud_browser_headers();

        assert_eq!(client.cloud_browser_url(&cfg), url);
        let value = headers.get("authorization");
        assert_eq!(value.map(|v| v.to_str().unwrap()), authorization);
        assert_eq!(headers.len(), usize::from(authorization.is_some()));
        if let Some(v) = value {
            assert!(v.is_sensitive());
        }
        let bare = client.cloud_browser_url(&BrowserConfig::default());
        assert_eq!(bare.contains("api_key"), !basic_auth);
    }
}

#[test]
fn cloud_browser_url_sends_share_cdp_for_joiners() {
    let client = Client::builder()
        .api_key(VNC_TEST_API_KEY.to_string())
        .build()
        .expect("client");
    let cfg = BrowserConfig {
        session: Some("shared-shop".into()),
        share_cdp: true,
        ..Default::default()
    };
    let joined = client.cloud_browser_url(&cfg);
    assert!(joined.contains("session=shared-shop"));
    assert!(joined.contains("share_cdp=true"));
    assert!(!client
        .cloud_browser_url(&BrowserConfig::default())
        .contains("share_cdp"));
}

#[test]
fn cloud_browser_url_omits_target_url_when_unset() {
    let client = Client::builder()
        .api_key(VNC_TEST_API_KEY.to_string())
        .build()
        .expect("client");

    let url = client.cloud_browser_url(&BrowserConfig::default());

    assert!(
        !url.contains("target_url"),
        "target_url must not be sent when unset, got {url}"
    );
}

#[test]
fn crawler_search_serializes_to_wire_payload() {
    let cfg = CrawlerConfig::builder("https://web-scraping.dev")
        .search(true)
        .build()
        .expect("valid config");
    let body: serde_json::Value =
        serde_json::from_slice(&cfg.to_json_body().expect("serializable")).expect("valid json");
    assert_eq!(body["search"], serde_json::Value::Bool(true));
}

#[test]
fn crawler_search_omitted_when_off() {
    // Unset means server default: never emit a field to send its default.
    let cfg = CrawlerConfig::builder("https://web-scraping.dev")
        .build()
        .expect("valid config");
    let body: serde_json::Value =
        serde_json::from_slice(&cfg.to_json_body().expect("serializable")).expect("valid json");
    assert!(body.get("search").is_none());
}

#[test]
fn crawler_search_webhook_events_round_trip() {
    let cfg = CrawlerConfig::builder("https://web-scraping.dev")
        .webhook_name("hook")
        .webhook_event(CrawlerWebhookEvent::CrawlerSearchReady)
        .webhook_event(CrawlerWebhookEvent::CrawlerSearchFailed)
        .build()
        .expect("valid config");
    let body: serde_json::Value =
        serde_json::from_slice(&cfg.to_json_body().expect("serializable")).expect("valid json");
    assert_eq!(
        body["webhook_events"],
        serde_json::json!(["crawler_search_ready", "crawler_search_failed"])
    );

    // The wire name comes from serde's snake_case rename; as_str() must agree
    // or a webhook name would differ depending on which path produced it.
    assert_eq!(
        CrawlerWebhookEvent::CrawlerSearchReady.as_str(),
        "crawler_search_ready"
    );
    assert_eq!(
        CrawlerWebhookEvent::CrawlerSearchFailed.as_str(),
        "crawler_search_failed"
    );
}

#[test]
fn crawler_search_webhook_events_deserialize() {
    let event: CrawlerWebhookEvent =
        serde_json::from_str("\"crawler_search_ready\"").expect("known event");
    assert_eq!(event, CrawlerWebhookEvent::CrawlerSearchReady);
    let event: CrawlerWebhookEvent =
        serde_json::from_str("\"crawler_search_failed\"").expect("known event");
    assert_eq!(event, CrawlerWebhookEvent::CrawlerSearchFailed);
}

#[test]
fn crawler_updated_webhook_event_round_trips() {
    let cfg = CrawlerConfig::builder("https://web-scraping.dev")
        .webhook_name("hook")
        .webhook_event(CrawlerWebhookEvent::CrawlerUpdated)
        .build()
        .expect("valid config");
    let body: serde_json::Value =
        serde_json::from_slice(&cfg.to_json_body().expect("serializable")).expect("valid json");
    assert_eq!(
        body["webhook_events"],
        serde_json::json!(["crawler_updated"])
    );

    assert_eq!(
        CrawlerWebhookEvent::CrawlerUpdated.as_str(),
        "crawler_updated"
    );
    let event: CrawlerWebhookEvent =
        serde_json::from_str("\"crawler_updated\"").expect("known event");
    assert_eq!(event, CrawlerWebhookEvent::CrawlerUpdated);
}

#[test]
fn crawler_search_response_parses_the_envelope() {
    let body = br#"{
      "query": "TLS fingerprint",
      "mode": "hybrid",
      "limit": 20,
      "completeness": "exact",
      "crawls": [{"crawler_uuid": "0198aaaa", "documents": 412, "vectors": 18432, "index": "IVF_PQ"}],
      "skipped": [{"crawler_uuid": "0198bbbb", "reason": "search_not_ready", "status": "BUILDING"}],
      "results": [{
        "rank": 1, "score": 0.927,
        "scores": {"vector": 0.91, "fts": 12.4, "rrf": 0.0312},
        "crawler_uuid": "0198aaaa", "url": "https://web-scraping.dev/foo", "title": "Foo Product",
        "source_format": "markdown", "content_type": "application/markdown",
        "chunk_id": 3, "text": "the matched chunk",
        "warc_offset": 728271, "warc_end": 746643,
        "contents_url": "https://api.scrapfly.io/crawl/0198aaaa/contents?url=x"
      }],
      "stats": {"duration_ms": 412, "crawls_searched": 1, "candidates": 150, "gcs_gets": 27},
      "crawls_requested": 2, "crawls_searched": 1, "theta": 0.42, "cursor": null,
      "crawls_skipped_deadline": [], "crawls_failed": []
    }"#;
    let parsed: CrawlerSearchResponse = serde_json::from_slice(body).expect("valid envelope");

    assert!(parsed.is_exact());
    assert_eq!(parsed.results.len(), 1);
    assert_eq!(parsed.results[0].url, "https://web-scraping.dev/foo");
    assert_eq!(parsed.results[0].scores.rrf, Some(0.0312));
    assert_eq!(parsed.results[0].warc_end, Some(746643));
    assert_eq!(parsed.skipped[0].reason, "search_not_ready");
    assert_eq!(parsed.crawls[0].vectors, 18432);
    assert_eq!(parsed.cursor, None);
    assert!(parsed.crawls_skipped_deadline.is_empty());
    assert!(parsed.crawls_failed.is_empty());
}

#[test]
fn crawler_search_response_names_the_deadline_and_failed_crawls() {
    // Both fields are lists on the wire: they name the crawls that did not
    // contribute so the caller can retry them. Typing either as a counter is
    // not a lossy decode, it is a hard serde error on every real response.
    let body = br#"{
      "query": "q", "mode": "hybrid", "limit": 20, "completeness": "partial",
      "crawls": [], "skipped": [], "results": [],
      "stats": {"duration_ms": 5000, "crawls_searched": 0, "candidates": 0, "gcs_gets": 0},
      "crawls_requested": 3, "crawls_searched": 0, "crawls_pruned_exact": 0,
      "crawls_skipped_deadline": ["0198cccc", "0198dddd"],
      "crawls_failed": [{"crawler_uuid": "0198eeee", "reason": "incompatible_index",
                         "status": "READY"}],
      "theta": null, "max_ub_unsearched": null, "cursor": null
    }"#;
    let parsed: CrawlerSearchResponse = serde_json::from_slice(body).expect("valid envelope");

    assert!(!parsed.is_exact());
    assert_eq!(
        parsed.crawls_skipped_deadline,
        vec!["0198cccc".to_string(), "0198dddd".to_string()]
    );
    assert_eq!(parsed.crawls_failed.len(), 1);
    assert_eq!(parsed.crawls_failed[0].crawler_uuid, "0198eeee");
    assert_eq!(parsed.crawls_failed[0].reason, "incompatible_index");
    // null is not the claim that the bound was zero.
    assert_eq!(parsed.theta, None);
    assert_eq!(parsed.max_ub_unsearched, None);
}

#[test]
fn crawler_status_parses_the_search_block() {
    let body = br#"{
      "crawler_uuid": "abc", "status": "DONE", "is_finished": true, "is_success": true,
      "state": {"urls_visited": 1, "urls_extracted": 1, "duration": 1},
      "search": {"status": "READY", "documents": 412, "vectors": 18432,
                 "index": "IVF_PQ", "generation": 1}
    }"#;
    let parsed: CrawlerStatus = serde_json::from_slice(body).expect("valid status");
    let search = parsed.search.expect("search block present");
    assert!(search.is_searchable());
    assert_eq!(search.vectors, 18432);
    assert_eq!(search.generation, Some(1));
}

#[test]
fn crawler_status_search_absent_on_a_crawl_without_it() {
    let body = br#"{
      "crawler_uuid": "abc", "status": "DONE", "is_finished": true, "is_success": true,
      "state": {"urls_visited": 1, "urls_extracted": 1, "duration": 1}
    }"#;
    let parsed: CrawlerStatus = serde_json::from_slice(body).expect("valid status");
    assert!(parsed.search.is_none());
}

#[tokio::test]
async fn crawl_search_rejects_bad_input_before_any_request() {
    // The host is unreachable on purpose: a request would fail with a
    // transport error, so a Config error proves nothing was sent.
    let client = Client::builder()
        .api_key("scp-live-key")
        .host("http://127.0.0.1:1")
        .build()
        .expect("client");

    let err = client.crawls_search(&[], "q", None).await.err();
    assert!(matches!(err, Some(ScrapflyError::Config(_))));

    let dup = vec!["a".to_string(), "a".to_string()];
    let err = client.crawls_search(&dup, "q", None).await.err();
    assert!(matches!(err, Some(ScrapflyError::Config(_))));

    let one = vec!["a".to_string()];
    let err = client.crawls_search(&one, "", None).await.err();
    assert!(matches!(err, Some(ScrapflyError::Config(_))));

    let err = client.crawls_prompt(&[], "p", None).await.err();
    assert!(matches!(err, Some(ScrapflyError::Config(_))));

    let err = client.crawls_prompt(&one, "", None).await.err();
    assert!(matches!(err, Some(ScrapflyError::Config(_))));
}

#[test]
fn crawler_search_mode_wire_values() {
    assert_eq!(CrawlerSearchMode::Vector.as_str(), "vector");
    assert_eq!(CrawlerSearchMode::Fts.as_str(), "fts");
    assert_eq!(CrawlerSearchMode::Hybrid.as_str(), "hybrid");
}

#[tokio::test]
async fn crawl_search_options_reject_a_non_object_filter_before_any_request() {
    // CrawlSearchOptions::apply is private, so drive it through the public
    // call: an unreachable host means a Config error can only come from
    // option validation, never from the wire.
    let client = Client::builder()
        .api_key("scp-live-key")
        .host("http://127.0.0.1:1")
        .build()
        .expect("client");
    let ids = vec!["a".to_string()];

    let opts = CrawlSearchOptions {
        filters: Some(serde_json::json!(["url_prefix"])),
        ..Default::default()
    };
    let err = client.crawls_search(&ids, "q", Some(&opts)).await.err();
    assert!(matches!(err, Some(ScrapflyError::Config(_))));

    // A well-formed option set gets past validation and fails on transport.
    let opts = CrawlSearchOptions {
        limit: Some(20),
        mode: Some(CrawlerSearchMode::Hybrid),
        filters: Some(serde_json::json!({"url_prefix": "https://web-scraping.dev/docs/"})),
        cursor: Some("abc".into()),
    };
    let err = client.crawls_search(&ids, "q", Some(&opts)).await.err();
    assert!(!matches!(err, Some(ScrapflyError::Config(_))));
}

#[test]
fn crawler_refresh_serializes_to_wire_payload() {
    let cfg = CrawlerConfig::builder("https://web-scraping.dev")
        .refresh(true)
        .refresh_interval(86400)
        .build()
        .expect("valid config");
    let body: serde_json::Value =
        serde_json::from_slice(&cfg.to_json_body().expect("serializable")).expect("valid json");
    assert_eq!(body["refresh"], serde_json::Value::Bool(true));
    assert_eq!(body["refresh_interval"], serde_json::json!(86400));
}

#[test]
fn crawler_refresh_omitted_when_off() {
    // Unset means server default: never emit a field to send its default.
    let cfg = CrawlerConfig::builder("https://web-scraping.dev")
        .build()
        .expect("valid config");
    let body: serde_json::Value =
        serde_json::from_slice(&cfg.to_json_body().expect("serializable")).expect("valid json");
    assert!(body.get("refresh").is_none());
    assert!(body.get("refresh_interval").is_none());

    // Refresh on with no interval leaves the server period alone.
    let cfg = CrawlerConfig::builder("https://web-scraping.dev")
        .refresh(true)
        .build()
        .expect("valid config");
    let body: serde_json::Value =
        serde_json::from_slice(&cfg.to_json_body().expect("serializable")).expect("valid json");
    assert_eq!(body["refresh"], serde_json::Value::Bool(true));
    assert!(body.get("refresh_interval").is_none());
}

#[test]
fn crawler_refresh_interval_bounds_are_enforced() {
    // The floor decides the cost; reject before a round trip.
    for interval in [1u32, REFRESH_MIN_INTERVAL - 1, REFRESH_MAX_INTERVAL + 1] {
        let err = CrawlerConfig::builder("https://web-scraping.dev")
            .refresh(true)
            .refresh_interval(interval)
            .build()
            .err();
        assert!(
            matches!(err, Some(ScrapflyError::Config(_))),
            "interval {} accepted",
            interval
        );
    }
    for interval in [REFRESH_MIN_INTERVAL, 86400, REFRESH_MAX_INTERVAL] {
        assert!(
            CrawlerConfig::builder("https://web-scraping.dev")
                .refresh(true)
                .refresh_interval(interval)
                .build()
                .is_ok(),
            "interval {} rejected",
            interval
        );
    }
    // A period with the feature off would silently never run.
    let err = CrawlerConfig::builder("https://web-scraping.dev")
        .refresh_interval(86400)
        .build()
        .err();
    assert!(matches!(err, Some(ScrapflyError::Config(_))));
}

#[test]
fn crawler_status_parses_the_refresh_block() {
    let body = br#"{
      "crawler_uuid": "abc", "status": "DONE", "is_finished": true, "is_success": true,
      "state": {"urls_visited": 1, "urls_extracted": 1, "duration": 1},
      "refresh": {"enabled": true, "interval_seconds": 86400, "status": "SCHEDULED",
                  "generation": 2, "next_run_at": "2026-09-02T04:00:00Z",
                  "started_at": null, "consecutive_failures": 0,
                  "history": [{"at": "2026-09-01T04:00:00Z", "generation": 2, "added": 3,
                               "updated": 7, "removed": 1, "unchanged": 404,
                               "sample_removed": ["https://web-scraping.dev/old"]}]}
    }"#;
    let parsed: CrawlerStatus = serde_json::from_slice(body).expect("valid status");
    let refresh = parsed.refresh.expect("refresh block present");
    assert!(refresh.enabled);
    assert_eq!(refresh.interval_seconds, 86400);
    assert!(!refresh.is_running());
    // No run is in flight, so the schedule names its next date and not a start.
    assert_eq!(refresh.started_at, None);
    assert_eq!(refresh.consecutive_failures, 0);
    let last = refresh.last_run().expect("one run recorded");
    assert_eq!(last.changed(), 11);
    assert_eq!(last.unchanged, 404);
    assert_eq!(last.sample_removed, vec!["https://web-scraping.dev/old"]);
}

#[test]
fn crawler_status_refresh_reports_an_in_flight_run_and_its_failure_streak() {
    // started_at and consecutive_failures reach the customer on the status
    // route only. Dropping them leaves a RUNNING refresh with no start time
    // and a repeatedly failing schedule indistinguishable from a healthy one.
    let body = br#"{
      "crawler_uuid": "abc", "status": "DONE", "is_finished": true, "is_success": true,
      "state": {"urls_visited": 1, "urls_extracted": 1, "duration": 1},
      "refresh": {"enabled": true, "interval_seconds": 3600, "status": "RUNNING",
                  "generation": 4, "last_run_at": "2026-09-03T21:00:00Z",
                  "next_run_at": "2026-09-03T22:00:00Z",
                  "started_at": "2026-09-03T21:31:03.851147Z",
                  "consecutive_failures": 3,
                  "error": "upstream 503", "history": []}
    }"#;
    let parsed: CrawlerStatus = serde_json::from_slice(body).expect("valid status");
    let refresh = parsed.refresh.expect("refresh block present");
    assert!(refresh.is_running());
    assert_eq!(
        refresh.started_at.as_deref(),
        Some("2026-09-03T21:31:03.851147Z")
    );
    assert_eq!(refresh.consecutive_failures, 3);
}

#[test]
fn crawler_status_refresh_absent_on_a_crawl_without_it() {
    let body = br#"{
      "crawler_uuid": "abc", "status": "DONE", "is_finished": true, "is_success": true,
      "state": {"urls_visited": 1, "urls_extracted": 1, "duration": 1}
    }"#;
    let parsed: CrawlerStatus = serde_json::from_slice(body).expect("valid status");
    assert!(parsed.refresh.is_none());
}

#[tokio::test]
async fn crawl_refresh_rejects_bad_input_before_any_request() {
    // The host is unreachable on purpose: a request would fail with a
    // transport error, so a Config error proves nothing was sent.
    let client = Client::builder()
        .api_key("scp-live-key")
        .host("http://127.0.0.1:1")
        .build()
        .expect("client");

    let empty = CrawlRefreshSettings::default();
    let err = client.crawl_refresh_settings("abc", &empty).await.err();
    assert!(matches!(err, Some(ScrapflyError::Config(_))));

    let too_short = CrawlRefreshSettings {
        interval_seconds: Some(60),
        ..Default::default()
    };
    let err = client.crawl_refresh_settings("abc", &too_short).await.err();
    assert!(matches!(err, Some(ScrapflyError::Config(_))));

    // A well-formed patch gets past validation and fails on transport.
    let ok = CrawlRefreshSettings {
        enabled: Some(true),
        interval_seconds: Some(86400),
    };
    let err = client.crawl_refresh_settings("abc", &ok).await.err();
    assert!(!matches!(err, Some(ScrapflyError::Config(_))));
}

#[test]
fn crawler_refresh_envelope_accepts_both_shapes() {
    // The refresh endpoints answer with the state at the top level; /status
    // nests it under "refresh". Both must decode to the same thing.
    let flat_body = br#"{
      "enabled": true, "interval_seconds": 86400, "status": "SCHEDULED", "generation": 2,
      "history": [{"generation": 2, "added": 3, "updated": 7, "removed": 1, "unchanged": 404}]
    }"#;
    let flat = CrawlerRefreshState::from_envelope(flat_body).expect("flat envelope");

    let nested_body = br#"{
      "crawler_uuid": "abc",
      "refresh": {
        "enabled": true, "interval_seconds": 86400, "status": "SCHEDULED", "generation": 2,
        "history": [{"generation": 2, "added": 3, "updated": 7, "removed": 1, "unchanged": 404}]
      }
    }"#;
    let nested = CrawlerRefreshState::from_envelope(nested_body).expect("nested envelope");

    assert_eq!(flat.generation, nested.generation);
    assert_eq!(flat.interval_seconds, nested.interval_seconds);
    assert_eq!(flat.history.len(), nested.history.len());
    assert_eq!(nested.last_run().expect("one run").changed(), 11);

    // The refresh routes render a typed block that has no started_at and no
    // consecutive_failures. One type serves both routes, so both fields have
    // to survive their absence rather than reject the flat envelope.
    assert_eq!(flat.started_at, None);
    assert_eq!(flat.consecutive_failures, 0);

    // A crawl with no refresh block reads as disabled, never as enabled.
    let absent = CrawlerRefreshState::from_envelope(b"{}").expect("empty envelope");
    assert!(!absent.enabled);
    assert_eq!(absent.interval_seconds, 0);
    assert!(absent.next_run_at.is_none());
    assert!(absent.last_run().is_none());
}

/// One-shot HTTP server: accepts a single request, returns `response_body` as
/// JSON, and hands back the raw request bytes it read.
async fn capture_one_request(
    listener: tokio::net::TcpListener,
    response_body: &'static str,
) -> String {
    capture_one_request_as(listener, "application/json", response_body).await
}

/// One-shot HTTP server answering with an arbitrary `Content-Type`, so the
/// SSE path can be driven through the same accept-read-reply shape.
async fn capture_one_request_as(
    listener: tokio::net::TcpListener,
    content_type: &'static str,
    response_body: &'static str,
) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let (mut socket, _) = listener.accept().await.expect("accept");
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];

    // Headers then body. reqwest sends a Content-Length, so read until the
    // body is as long as that header says rather than until EOF: the client
    // keeps the connection open waiting for our response.
    loop {
        let n = socket.read(&mut buf).await.expect("read");
        raw.extend_from_slice(&buf[..n]);
        let text = String::from_utf8_lossy(&raw).to_string();
        if let Some(headers_end) = text.find("\r\n\r\n") {
            let want = text
                .to_ascii_lowercase()
                .find("content-length:")
                .map(|i| {
                    text[i + "content-length:".len()..]
                        .lines()
                        .next()
                        .unwrap_or("0")
                        .trim()
                        .parse::<usize>()
                        .unwrap_or(0)
                })
                .unwrap_or(0);
            if raw.len() - (headers_end + 4) >= want {
                break;
            }
        }
        if n == 0 {
            break;
        }
    }

    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        content_type,
        response_body.len(),
        response_body
    );
    socket.write_all(response.as_bytes()).await.expect("write");
    socket.flush().await.expect("flush");

    String::from_utf8_lossy(&raw).to_string()
}

#[tokio::test]
async fn crawl_refresh_settings_patches_the_public_field_names() {
    // The API decodes this body with unknown fields rejected, and its public
    // keys are the ones POST /crawl takes. Sending the state block's own
    // spelling (enabled / interval_seconds) is a 400, not a no-op.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let server = tokio::spawn(capture_one_request(
        listener,
        r#"{"crawler_uuid":"abc","refresh":{"enabled":true,"interval_seconds":86400,"status":"SCHEDULED"}}"#,
    ));

    let client = Client::builder()
        .api_key("scp-live-key")
        .host(format!("http://127.0.0.1:{}", port))
        .build()
        .expect("client");

    let state = client
        .crawl_refresh_settings(
            "abc",
            &CrawlRefreshSettings {
                enabled: Some(true),
                interval_seconds: Some(86400),
            },
        )
        .await
        .expect("patch");

    let raw = server.await.expect("server");
    assert!(raw.starts_with("PATCH /crawl/abc/refresh"), "raw: {}", raw);
    assert!(
        raw.contains(r#""refresh":true"#),
        "public key `refresh` missing from the body: {}",
        raw
    );
    assert!(
        raw.contains(r#""refresh_interval":86400"#),
        "public key `refresh_interval` missing from the body: {}",
        raw
    );
    assert!(
        !raw.contains(r#""enabled""#) && !raw.contains(r#""interval_seconds""#),
        "state-block spelling leaked into the request body: {}",
        raw
    );

    // The answer is the nested envelope, decoded through from_envelope.
    assert!(state.enabled);
    assert_eq!(state.interval_seconds, 86400);
}

#[tokio::test]
async fn crawl_refresh_settings_disable_does_not_leak_an_interval() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let server = tokio::spawn(capture_one_request(
        listener,
        r#"{"crawler_uuid":"abc","refresh":{"enabled":false,"interval_seconds":86400,"status":"DISABLED"}}"#,
    ));

    let client = Client::builder()
        .api_key("scp-live-key")
        .host(format!("http://127.0.0.1:{}", port))
        .build()
        .expect("client");

    client
        .crawl_refresh_settings(
            "abc",
            &CrawlRefreshSettings {
                enabled: Some(false),
                interval_seconds: None,
            },
        )
        .await
        .expect("patch");

    let raw = server.await.expect("server");
    assert!(raw.contains(r#""refresh":false"#), "raw: {}", raw);
    assert!(
        !raw.contains("refresh_interval"),
        "interval leaked into a disable-only patch: {}",
        raw
    );
}

/// The SSE body the API relays from the engine frame for frame: sources, then
/// tokens, then one terminal `done`.
const PROMPT_STREAM_BODY: &str = concat!(
    "event: source\n",
    "data: {\"id\": 1, \"crawler_uuid\": \"0198aaaa\", \"url\": \"https://web-scraping.dev/foo\", \"title\": \"Foo\", \"score\": 0.91}\n",
    "\n",
    "event: token\n",
    "data: \"Foo \"\n",
    "\n",
    "event: token\n",
    "data: \"is a product.\"\n",
    "\n",
    "event: done\n",
    "data: {\"usage\": {\"prompt_token_count\": 4312, \"candidates_token_count\": 96, \"thoughts_token_count\": 512, \"total_token_count\": 4920, \"cost\": {\"input\": 0.000431, \"output\": 0.000243}, \"model\": \"provider-model-id\"}, \"sources_used\": [1], \"sources_dropped\": 2, \"truncated\": false}\n",
    "\n",
);

#[tokio::test]
async fn crawl_prompt_done_frame_keeps_public_fields_and_drops_provider_details() {
    use futures_util::StreamExt;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let server = tokio::spawn(capture_one_request_as(
        listener,
        "text/event-stream",
        PROMPT_STREAM_BODY,
    ));

    let client = Client::builder()
        .api_key("scp-live-key")
        .host(format!("http://127.0.0.1:{}", port))
        .build()
        .expect("client");

    let stream = client
        .crawl_prompt("abc", "what is foo?", None)
        .await
        .expect("stream opened");
    let mut stream = Box::pin(stream);

    let mut sources = Vec::new();
    let mut answer = String::new();
    let mut done: Option<CrawlerPromptDone> = None;
    while let Some(item) = stream.next().await {
        match item.expect("no error frame") {
            CrawlerPromptEvent::Source(source) => sources.push(source),
            CrawlerPromptEvent::Token(token) => answer.push_str(&token),
            CrawlerPromptEvent::Done(frame) => done = Some(frame),
        }
    }

    let raw = server.await.expect("server");
    assert!(raw.starts_with("POST /crawl/prompt"), "raw: {}", raw);

    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].url, "https://web-scraping.dev/foo");
    assert_eq!(answer, "Foo is a product.");

    let done = done.expect("terminal done frame");
    assert_eq!(done.sources_used, vec![1]);
    // Retrieval found more than the context budget took, and the answer was
    // written from the subset. A caller that cannot see the drop cannot tell
    // a fully-grounded answer from a partly-grounded one.
    assert_eq!(done.sources_dropped, 2);
    // The frame reports the flat price and nothing about how the answer was
    // produced. The fixture still sends usage/tokens/cost/model because an
    // older API will; a type with no such field is what drops them.
    let rendered = format!("{:?}", done);
    assert!(
        !rendered.contains("gemini"),
        "done frame leaks the model: {}",
        rendered
    );
    assert!(
        !rendered.contains("token_count"),
        "done frame leaks tokens: {}",
        rendered
    );
}

#[tokio::test]
async fn crawl_prompt_requires_done_frame() {
    use futures_util::StreamExt;

    for body in [
        "",
        ":keepalive\n\n",
        "event: token\ndata: \"partial\"\n\n",
        "event: token\ndata: \"partial\"\n\nevent: done\ndata: {}\n",
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(capture_one_request_as(listener, "text/event-stream", body));
        let client = Client::builder()
            .api_key("review-placeholder")
            .host(format!("http://{address}"))
            .build()
            .unwrap();
        let stream = client.crawl_prompt("abc", "question", None).await.unwrap();
        let mut stream = Box::pin(stream);
        let mut answer = String::new();
        let mut failure = None;
        while let Some(item) = stream.next().await {
            match item {
                Ok(CrawlerPromptEvent::Token(token)) => answer.push_str(&token),
                Err(err) => failure = Some(err),
                _ => {}
            }
        }
        server.await.unwrap();
        let error = failure.unwrap_or_else(|| panic!("accepted incomplete stream: {body:?}"));
        assert!(error.to_string().contains("done"), "{error}");
        assert_eq!(
            answer,
            if body.contains("partial") {
                "partial"
            } else {
                ""
            }
        );
    }
}

#[test]
fn crawler_prompt_done_preserves_reported_charge() {
    for (json, expected) in [
        (r#"{"api_credit": 3}"#, Some(3)),
        (r#"{"api_credit": 0}"#, Some(0)),
        (r#"{"api_credit": null}"#, None),
        (r#"{}"#, None),
    ] {
        let done: CrawlerPromptDone = serde_json::from_str(json).unwrap();
        assert_eq!(done.api_credit, expected);
    }
}

#[test]
fn crawler_search_response_tolerates_null_lists() {
    // The API renders CrawlSearchResponse from Go slices declared without
    // omitempty, so a nil slice reaches the wire as null. Decoding that as a
    // hard type error would turn a successful search into a client-side
    // failure on the first engine build that omits one key.
    let body = br#"{
      "query": "q", "mode": "hybrid", "limit": 20, "completeness": "exact",
      "crawls": null, "skipped": null, "results": null,
      "stats": {"duration_ms": 1, "crawls_searched": 0, "candidates": 0, "gcs_gets": 0},
      "crawls_requested": 1, "crawls_searched": 0,
      "crawls_skipped_deadline": null, "crawls_failed": null,
      "theta": null, "max_ub_unsearched": null, "cursor": null
    }"#;
    let parsed: CrawlerSearchResponse = serde_json::from_slice(body).expect("valid envelope");

    assert!(parsed.crawls.is_empty());
    assert!(parsed.skipped.is_empty());
    assert!(parsed.results.is_empty());
    assert!(parsed.crawls_skipped_deadline.is_empty());
    assert!(parsed.crawls_failed.is_empty());
}

#[test]
fn crawler_refresh_timeline_tolerates_null_lists() {
    // sample_updated and sample_removed are not normalized server-side the
    // way history is, so a run that touched nothing sends null there.
    let body = br#"{
      "crawler_uuid": "abc", "status": "DONE", "is_finished": true, "is_success": true,
      "state": {"urls_visited": 1},
      "refresh": {"enabled": true, "interval_seconds": 3600, "status": "SCHEDULED",
                  "generation": 1,
                  "history": [{"generation": 1, "added": 0, "updated": 0, "removed": 0,
                               "unchanged": 5, "sample_updated": null,
                               "sample_removed": null}]}
    }"#;
    let parsed: CrawlerStatus = serde_json::from_slice(body).expect("valid status");
    let refresh = parsed.refresh.expect("refresh block present");
    let last = refresh.last_run().expect("one run recorded");
    assert!(last.sample_updated.is_empty());
    assert!(last.sample_removed.is_empty());

    let no_history = br#"{"enabled": false, "interval_seconds": 0, "status": "DISABLED",
                          "history": null}"#;
    let state = CrawlerRefreshState::from_envelope(no_history).expect("flat envelope");
    assert!(state.history.is_empty());
    assert!(state.last_run().is_none());
}

#[test]
fn crawler_prompt_done_tolerates_a_null_citation_list() {
    let frame = br#"{"usage": {"prompt_token_count": 10, "candidates_token_count": 2,
                               "total_token_count": 12, "model": "provider-model-id"},
                     "sources_used": null, "sources_dropped": 0, "truncated": false}"#;
    let done: CrawlerPromptDone = serde_json::from_slice(frame).expect("valid done frame");
    assert!(done.sources_used.is_empty());
    // An absent citation list is not evidence the model cited nothing, but it
    // must not cost the caller the rest of the frame.
    assert_eq!(done.sources_dropped, 0);
    assert!(!done.truncated);
}

/// Body of the captured request, after the header block.
fn captured_json_body(raw: &str) -> serde_json::Value {
    let (_, body) = raw.split_once("\r\n\r\n").expect("header block");
    serde_json::from_str(body).expect("json body")
}

#[tokio::test]
async fn crawl_prompt_answer_asks_for_one_json_object() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let server = tokio::spawn(capture_one_request(
        listener,
        r#"{"prompt":"Which product is cheapest?","answer":"The Box of Chocolate Candy [1].",
            "sources":[{"id":1,"crawler_uuid":"abc","url":"https://web-scraping.dev/product/1","title":"Box","score":0.9}],
            "sources_used":[1],"sources_dropped":0,"truncated":false,
            "search":{"completeness":"exact","crawls_requested":1,"crawls_searched":1,"crawls_pruned_exact":0,"skipped":null},
            "api_credit":5}"#,
    ));
    let client = Client::builder()
        .api_key("scp-live-key")
        .host(format!("http://127.0.0.1:{}", port))
        .build()
        .expect("client");

    let opts = CrawlPromptOptions {
        search: Some(CrawlSearchOptions {
            limit: Some(5),
            ..Default::default()
        }),
        model: None,
    };
    let answer = client
        .crawl_prompt_answer("abc", "Which product is cheapest?", Some(&opts))
        .await
        .expect("answer");

    let raw = server.await.expect("server");
    assert!(raw.starts_with("POST /crawl/prompt HTTP/1.1"), "raw: {raw}");
    assert!(
        raw.to_ascii_lowercase()
            .contains("accept: application/json"),
        "raw: {raw}"
    );
    let body = captured_json_body(&raw);
    assert_eq!(body["generation"], serde_json::json!({"stream": false}));
    assert_eq!(body["crawl_ids"], serde_json::json!(["abc"]));
    assert_eq!(body["search"], serde_json::json!({"limit": 5}));

    assert_eq!(answer.answer, "The Box of Chocolate Candy [1].");
    assert_eq!(answer.sources[0].url, "https://web-scraping.dev/product/1");
    assert_eq!(answer.sources_used, vec![1]);
    assert_eq!(answer.search.completeness, "exact");
    assert!(answer.search.skipped.is_empty());
    assert_eq!(answer.api_credit, Some(5));
}

#[tokio::test]
async fn crawl_extract_sends_the_schema_and_decodes_data() {
    #[derive(serde::Deserialize)]
    struct Product {
        name: String,
        price: f64,
    }
    #[derive(serde::Deserialize)]
    struct Products {
        products: Vec<Product>,
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let server = tokio::spawn(capture_one_request(
        listener,
        r#"{"prompt":"Every product with its price","data":{"products":[{"name":"Box","price":24.99}]},
            "sources":[],"sources_used":[],"sources_dropped":0,"truncated":false,
            "search":{"completeness":"partial","crawls_requested":2,"crawls_searched":1,"crawls_pruned_exact":0,
                      "skipped":[{"crawler_uuid":"def","reason":"search_not_ready","status":"BUILDING"}]}}"#,
    ));
    let client = Client::builder()
        .api_key("scp-live-key")
        .host(format!("http://127.0.0.1:{}", port))
        .build()
        .expect("client");

    let schema = serde_json::json!({
        "type": "object",
        "properties": {"products": {"type": "array"}},
        "required": ["products"],
    });
    let ids = vec!["abc".to_string(), "def".to_string()];
    let res = client
        .crawls_extract(&ids, "Every product with its price", &schema, None)
        .await
        .expect("extract");

    let raw = server.await.expect("server");
    assert!(
        raw.starts_with("POST /crawl/extract HTTP/1.1"),
        "raw: {raw}"
    );
    let body = captured_json_body(&raw);
    assert_eq!(body["schema"], schema);
    assert_eq!(body["crawl_ids"], serde_json::json!(["abc", "def"]));
    assert!(body.get("search").is_none(), "no override, no search block");
    assert!(body.get("generation").is_none());

    let out: Products = res.decode().expect("decode");
    assert_eq!(out.products[0].name, "Box");
    assert_eq!(out.products[0].price, 24.99);
    assert_eq!(res.search.skipped[0].reason, "search_not_ready");
}

#[tokio::test]
async fn crawl_extract_rejects_bad_input_before_any_request() {
    let client = Client::builder()
        .api_key("scp-live-key")
        .host("http://127.0.0.1:1")
        .build()
        .expect("client");
    let one = vec!["a".to_string()];
    let schema = serde_json::json!({"type": "object"});

    let err = client.crawls_extract(&[], "p", &schema, None).await.err();
    assert!(matches!(err, Some(ScrapflyError::Config(_))));
    let err = client.crawls_extract(&one, "", &schema, None).await.err();
    assert!(matches!(err, Some(ScrapflyError::Config(_))));
    for bad in [
        serde_json::json!({}),
        serde_json::json!([]),
        serde_json::json!("x"),
    ] {
        let err = client.crawls_extract(&one, "p", &bad, None).await.err();
        assert!(matches!(err, Some(ScrapflyError::Config(_))), "{bad}");
    }
    let err = client.crawl_extract("", "p", &schema, None).await.err();
    assert!(matches!(err, Some(ScrapflyError::Config(_))));

    let err = client.crawls_prompt_answer(&[], "p", None).await.err();
    assert!(matches!(err, Some(ScrapflyError::Config(_))));
    let err = client.crawls_prompt_answer(&one, "", None).await.err();
    assert!(matches!(err, Some(ScrapflyError::Config(_))));

    // The search block of a prompt or an extraction has no cursor.
    let paged = CrawlSearchOptions {
        cursor: Some("next".into()),
        ..Default::default()
    };
    let opts = scrapfly_sdk::CrawlExtractOptions {
        search: Some(paged.clone()),
    };
    let err = client
        .crawls_extract(&one, "p", &schema, Some(&opts))
        .await
        .err();
    assert!(matches!(err, Some(ScrapflyError::Config(_))));
    let opts = CrawlPromptOptions {
        search: Some(paged),
        model: None,
    };
    let err = client
        .crawls_prompt_answer(&one, "p", Some(&opts))
        .await
        .err();
    assert!(matches!(err, Some(ScrapflyError::Config(_))));
    let err = client.crawls_prompt(&one, "p", Some(&opts)).await.err();
    assert!(matches!(err, Some(ScrapflyError::Config(_))));

    // A valid request gets past validation and fails on transport.
    let err = client.crawls_extract(&one, "p", &schema, None).await.err();
    assert!(!matches!(err, Some(ScrapflyError::Config(_))));
}

#[test]
fn crawler_engine_failure_keeps_its_message_and_code() {
    // The engine relays its failures as {error: message, code}; the schedule
    // API puts the code under `error`. Both must decode.
    let engine = br#"{"error": "the model returned no text", "code": "ERR::CRAWLER::PROMPT_GENERATION_FAILED"}"#;
    match scrapfly_sdk::error::from_response(500, engine, 0, true) {
        ScrapflyError::CrawlerFailed(api) => {
            assert_eq!(api.message, "the model returned no text");
            assert_eq!(api.code, "ERR::CRAWLER::PROMPT_GENERATION_FAILED");
        }
        other => panic!("expected CrawlerFailed, got {other:?}"),
    }

    let schedule = br#"{"error": "ERR::SCHEDULER::NOT_FOUND", "message": "no such schedule"}"#;
    match scrapfly_sdk::error::from_response(404, schedule, 0, false) {
        ScrapflyError::ScheduleFailed(api) => {
            assert_eq!(api.code, "ERR::SCHEDULER::NOT_FOUND");
            assert_eq!(api.message, "no such schedule");
        }
        other => panic!("expected ScheduleFailed, got {other:?}"),
    }
}

/// A `crawler_updated` delivery as the webhook sender emits it.
const CRAWLER_UPDATED_WEBHOOK: &[u8] = br#"{
  "event": "crawler_updated",
  "payload": {
    "crawler_uuid": "b4867c50-318c-47cd-bfc9-bed67f24771a",
    "project": "default",
    "env": "LIVE",
    "action": "updated",
    "seed_url": "https://web-scraping.dev/products",
    "state": {"urls_visited": 5},
    "refresh": {"at": "2026-09-03T04:12:46.912430Z", "generation": 12, "added": 1,
                "updated": 2, "removed": 1, "unchanged": 2, "failed": 0,
                "duration_ms": 41870, "search_status": "READY"},
    "documents": {"updated": ["https://web-scraping.dev/product/25",
                              "https://web-scraping.dev/products"],
                  "removed": ["https://web-scraping.dev/product/9"],
                  "truncated": true},
    "links": {"status": "https://api.scrapfly.io/crawl/b4867c50/status"}
  }
}"#;

#[test]
fn crawler_webhook_decodes_the_updated_delivery() {
    let webhook = CrawlerWebhook::from_slice(CRAWLER_UPDATED_WEBHOOK).expect("known event");
    assert_eq!(webhook.event(), CrawlerWebhookEvent::CrawlerUpdated);
    assert_eq!(
        webhook.common().crawler_uuid,
        "b4867c50-318c-47cd-bfc9-bed67f24771a"
    );

    let CrawlerWebhook::CrawlerUpdated(payload) = webhook else {
        panic!("crawler_updated must decode into its own payload");
    };
    assert_eq!(payload.seed_url, "https://web-scraping.dev/products");
    assert_eq!(payload.common.state.urls_visited, 5);
    assert_eq!(payload.refresh.generation, 12);
    assert_eq!(payload.refresh.changed(), 4);
    assert_eq!(payload.documents.updated.len(), 2);
    assert_eq!(payload.documents.removed.len(), 1);
    // Truncated is the only signal that the counts outrun the lists.
    assert!(payload.documents.truncated);
    assert!(!payload.links.status.is_empty());
}

#[test]
fn crawler_webhook_decodes_the_lifecycle_deliveries() {
    // The four lifecycle events are one payload shape and differ only by
    // event name, so the variant is what the caller matches on.
    for (event, expected) in [
        ("crawler_started", CrawlerWebhookEvent::CrawlerStarted),
        ("crawler_stopped", CrawlerWebhookEvent::CrawlerStopped),
        ("crawler_cancelled", CrawlerWebhookEvent::CrawlerCancelled),
        ("crawler_finished", CrawlerWebhookEvent::CrawlerFinished),
    ] {
        let body = format!(
            r#"{{"event": "{}", "payload": {{"crawler_uuid": "abc", "project": "default",
                 "env": "TEST", "action": "finished", "seed_url": "https://web-scraping.dev",
                 "state": {{"urls_visited": 3, "urls_failed": 1}},
                 "links": {{"status": "https://api.scrapfly.io/crawl/abc/status"}}}}}}"#,
            event
        );
        let webhook = CrawlerWebhook::from_slice(body.as_bytes()).expect("known event");
        assert_eq!(webhook.event(), expected);
        assert_eq!(webhook.common().state.urls_visited, 3);
        assert_eq!(webhook.common().env, "TEST");
    }
}

#[test]
fn crawler_webhook_decodes_the_search_deliveries_without_an_action() {
    // The index publishes after the crawl's own classification, so these two
    // are emitted outside the lifecycle and carry no action tag.
    let body = br#"{
      "event": "crawler_search_ready",
      "payload": {"crawler_uuid": "abc", "project": "default", "env": "LIVE",
                  "seed_url": "https://web-scraping.dev",
                  "state": {"urls_visited": 5},
                  "links": {"status": "https://api.scrapfly.io/crawl/abc/status"},
                  "search": {"status": "READY", "documents": 5, "vectors": 41,
                             "embedding_model": "provider-embedding-model",
                             "embedding_dimension": 1536}}
    }"#;
    let webhook = CrawlerWebhook::from_slice(body).expect("known event");
    assert_eq!(webhook.event(), CrawlerWebhookEvent::CrawlerSearchReady);
    assert!(webhook.common().action.is_empty());

    let CrawlerWebhook::CrawlerSearchReady(payload) = webhook else {
        panic!("crawler_search_ready must decode into the search payload");
    };
    assert!(payload.search.is_searchable());
    assert_eq!(payload.search.vectors, 41);
    // Which model we embed with is not the customer's business.
    let search_rendered = format!("{:?}", payload.search);
    assert!(
        !search_rendered.contains("gemini"),
        "status leaks the embedding model: {}",
        search_rendered
    );
}

#[test]
fn crawler_webhook_decodes_a_failed_url_with_a_null_log_link() {
    // links.log is null when the attempt died before a log was written, and
    // scrape_config carries the whole scrape surface rather than a
    // crawler-specific shape.
    let body = br#"{
      "event": "crawler_url_failed",
      "payload": {"crawler_uuid": "abc", "project": "default", "env": "LIVE",
                  "action": "failed", "state": {"urls_failed": 1},
                  "url": "https://web-scraping.dev/gone",
                  "error": "ERR::SCRAPE::BAD_UPSTREAM_RESPONSE",
                  "scrape_config": {"render_js": true, "country": "us"},
                  "links": {"log": null}}
    }"#;
    let webhook = CrawlerWebhook::from_slice(body).expect("known event");
    assert_eq!(webhook.event(), CrawlerWebhookEvent::CrawlerUrlFailed);

    let CrawlerWebhook::CrawlerUrlFailed(payload) = webhook else {
        panic!("crawler_url_failed must decode into its own payload");
    };
    assert_eq!(payload.error, "ERR::SCRAPE::BAD_UPSTREAM_RESPONSE");
    assert!(payload.links.log.is_empty());
    assert_eq!(payload.scrape_config["country"], "us");
}

#[test]
fn crawler_webhook_decodes_the_url_deliveries() {
    // The markdown body carries a heading, so the literal takes the wider
    // raw-string fence: "# closes a br#"..."# on the first stored format.
    let visited = br##"{
      "event": "crawler_url_visited",
      "payload": {"crawler_uuid": "abc", "project": "default", "env": "LIVE",
                  "action": "visited", "state": {"urls_visited": 1},
                  "url": "https://web-scraping.dev/a",
                  "scrape": {"status_code": 200, "country": "us",
                             "content": {"markdown": "# a", "extracted_data": null}}}
    }"##;
    let webhook = CrawlerWebhook::from_slice(visited).expect("known event");
    let CrawlerWebhook::CrawlerUrlVisited(payload) = webhook else {
        panic!("crawler_url_visited must decode into its own payload");
    };
    assert_eq!(payload.scrape.status_code, 200);
    assert_eq!(payload.scrape.content["markdown"], "# a");
    // A format the page could not produce arrives null; the caller checks
    // emptiness rather than presence.
    assert_eq!(payload.scrape.content["extracted_data"], "");

    let skipped = br#"{
      "event": "crawler_url_skipped",
      "payload": {"crawler_uuid": "abc", "state": {},
                  "urls": {"https://web-scraping.dev/b": "page_limit"}}
    }"#;
    let webhook = CrawlerWebhook::from_slice(skipped).expect("known event");
    let CrawlerWebhook::CrawlerUrlSkipped(payload) = webhook else {
        panic!("crawler_url_skipped must decode into its own payload");
    };
    assert_eq!(payload.urls["https://web-scraping.dev/b"], "page_limit");

    let discovered = br#"{
      "event": "crawler_url_discovered",
      "payload": {"crawler_uuid": "abc", "state": {},
                  "origin": "https://web-scraping.dev/",
                  "discovered_urls": null}
    }"#;
    let webhook = CrawlerWebhook::from_slice(discovered).expect("known event");
    let CrawlerWebhook::CrawlerUrlDiscovered(payload) = webhook else {
        panic!("crawler_url_discovered must decode into its own payload");
    };
    assert_eq!(payload.origin, "https://web-scraping.dev/");
    assert!(payload.discovered_urls.is_empty());
}

#[test]
fn crawler_webhook_rejects_a_body_it_cannot_type() {
    // An event this SDK does not model must not decode into a neighbouring
    // variant: the payload shapes differ, so a silent match would hand the
    // caller fields that describe a different delivery.
    let unknown = br#"{"event": "crawler_teleported", "payload": {"crawler_uuid": "abc"}}"#;
    assert!(CrawlerWebhook::from_slice(unknown).is_err());

    let no_event = br#"{"payload": {"crawler_uuid": "abc"}}"#;
    assert!(CrawlerWebhook::from_slice(no_event).is_err());
}

// ---------------------------------------------------------------------------
// `unblocker` — the customer-facing name for the anti-bot feature. `asp` is
// the deprecated alias that keeps working, and stays the key on the wire.
// ---------------------------------------------------------------------------

fn scrape_pairs(cfg: &ScrapeConfig) -> std::collections::HashMap<String, String> {
    cfg.to_query_pairs()
        .expect("pairs")
        .into_iter()
        .collect::<std::collections::HashMap<_, _>>()
}

fn crawl_body(cfg: &CrawlerConfig) -> serde_json::Value {
    serde_json::from_slice(&cfg.to_json_body().expect("serializable")).expect("valid json")
}

#[test]
fn scrape_unblocker_is_sent_under_the_asp_wire_key() {
    let cfg = ScrapeConfig::builder("https://web-scraping.dev")
        .unblocker(true)
        .build()
        .expect("build");
    let pairs = scrape_pairs(&cfg);
    assert_eq!(pairs.get("asp"), Some(&"true".to_string()));
    // Emitting `unblocker` against a deployment that has not learned it on
    // this parser would silently drop a paid feature. Not this release.
    assert_eq!(pairs.get("unblocker"), None);
}

#[test]
fn scrape_asp_alias_is_still_sent_under_the_asp_wire_key() {
    let cfg = ScrapeConfig::builder("https://web-scraping.dev")
        .asp(true)
        .build()
        .expect("build");
    let pairs = scrape_pairs(&cfg);
    assert_eq!(pairs.get("asp"), Some(&"true".to_string()));
    assert_eq!(pairs.get("unblocker"), None);
}

#[test]
fn scrape_build_collapses_both_names_onto_one_decision() {
    let cfg = ScrapeConfig::builder("https://web-scraping.dev")
        .unblocker(true)
        .build()
        .expect("build");
    assert!(
        cfg.asp,
        "the one anti-bot slot must carry the resolved value"
    );
    assert!(cfg.unblocker_enabled());
}

#[test]
fn scrape_explicit_asp_false_vetoes_unblocker_true_in_either_order() {
    for cfg in [
        ScrapeConfig::builder("https://web-scraping.dev")
            .unblocker(true)
            .asp(false)
            .build()
            .expect("build"),
        ScrapeConfig::builder("https://web-scraping.dev")
            .asp(false)
            .unblocker(true)
            .build()
            .expect("build"),
    ] {
        assert!(!cfg.unblocker_enabled());
        assert_eq!(scrape_pairs(&cfg).get("asp"), None);
    }
}

#[test]
fn scrape_explicit_asp_true_wins_over_unblocker_false_in_either_order() {
    for cfg in [
        ScrapeConfig::builder("https://web-scraping.dev")
            .unblocker(false)
            .asp(true)
            .build()
            .expect("build"),
        ScrapeConfig::builder("https://web-scraping.dev")
            .asp(true)
            .unblocker(false)
            .build()
            .expect("build"),
    ] {
        assert!(cfg.unblocker_enabled());
        assert_eq!(scrape_pairs(&cfg).get("asp"), Some(&"true".to_string()));
    }
}

#[test]
fn scrape_unblocker_false_leaves_the_feature_off() {
    let cfg = ScrapeConfig::builder("https://web-scraping.dev")
        .unblocker(false)
        .build()
        .expect("build");
    assert_eq!(scrape_pairs(&cfg).get("asp"), None);
}

#[test]
fn scrape_neither_name_leaves_the_feature_off() {
    let cfg = ScrapeConfig::builder("https://web-scraping.dev")
        .build()
        .expect("build");
    assert_eq!(scrape_pairs(&cfg).get("asp"), None);
}

#[test]
fn scrape_unblocker_works_on_the_struct_literal_path() {
    // One slot, under its wire name. There is deliberately no second
    // `unblocker` field: two fields could disagree, and then neither name
    // alone could turn the feature off.
    let cfg = ScrapeConfig {
        url: "https://web-scraping.dev".to_string(),
        asp: true,
        ..Default::default()
    };
    assert!(cfg.unblocker_enabled());
    assert_eq!(scrape_pairs(&cfg).get("asp"), Some(&"true".to_string()));
}

#[test]
fn scrape_disabling_after_build_turns_the_feature_off_under_either_name() {
    // A shared template built once and opted out of per request is existing
    // customer code. Whichever name the caller reaches for, the write has to
    // land on the same slot the serializer reads, or the paid feature stays
    // on and is billed against an explicit opt-out.
    let mut legacy = ScrapeConfig::builder("https://web-scraping.dev")
        .asp(true)
        .build()
        .expect("build");
    legacy.asp = false;
    assert!(!legacy.unblocker_enabled());
    assert_eq!(scrape_pairs(&legacy).get("asp"), None);

    let mut current = ScrapeConfig::builder("https://web-scraping.dev")
        .unblocker(true)
        .build()
        .expect("build");
    current.set_unblocker(false);
    assert!(!current.unblocker_enabled());
    assert_eq!(scrape_pairs(&current).get("asp"), None);

    // Clone-and-tweak off a template hits the same path.
    let template = ScrapeConfig::builder("https://web-scraping.dev")
        .unblocker(true)
        .build()
        .expect("build");
    let mut tweaked = template.clone();
    tweaked.set_unblocker(false);
    assert_eq!(scrape_pairs(&tweaked).get("asp"), None);
    assert_eq!(
        scrape_pairs(&template).get("asp"),
        Some(&"true".to_string()),
        "the template itself must be untouched"
    );
}

#[test]
fn scrape_enabling_after_build_turns_the_feature_on_under_either_name() {
    let mut by_field = ScrapeConfig::builder("https://web-scraping.dev")
        .build()
        .expect("build");
    by_field.asp = true;
    assert_eq!(
        scrape_pairs(&by_field).get("asp"),
        Some(&"true".to_string())
    );

    let mut by_setter = ScrapeConfig::builder("https://web-scraping.dev")
        .build()
        .expect("build");
    by_setter.set_unblocker(true);
    assert!(by_setter.asp, "set_unblocker writes the one slot");
    assert_eq!(
        scrape_pairs(&by_setter).get("asp"),
        Some(&"true".to_string())
    );
}

#[test]
fn scrape_asp_literal_still_works_and_defaults_stay_off() {
    let on = ScrapeConfig {
        url: "https://web-scraping.dev".to_string(),
        asp: true,
        ..Default::default()
    };
    assert_eq!(scrape_pairs(&on).get("asp"), Some(&"true".to_string()));

    let off = ScrapeConfig {
        url: "https://web-scraping.dev".to_string(),
        ..Default::default()
    };
    assert_eq!(scrape_pairs(&off).get("asp"), None);
}

#[test]
fn crawler_unblocker_is_sent_under_the_asp_body_key() {
    let cfg = CrawlerConfig::builder("https://web-scraping.dev")
        .unblocker(true)
        .build()
        .expect("build");
    let body = crawl_body(&cfg);
    assert_eq!(body["asp"], serde_json::Value::Bool(true));
    assert!(body.get("unblocker").is_none());
    assert!(cfg.unblocker_enabled());
}

#[test]
fn crawler_asp_alias_is_still_sent_under_the_asp_body_key() {
    let cfg = CrawlerConfig::builder("https://web-scraping.dev")
        .asp(true)
        .build()
        .expect("build");
    let body = crawl_body(&cfg);
    assert_eq!(body["asp"], serde_json::Value::Bool(true));
    assert!(body.get("unblocker").is_none());
}

#[test]
fn crawler_explicit_asp_false_vetoes_unblocker_true_in_either_order() {
    for cfg in [
        CrawlerConfig::builder("https://web-scraping.dev")
            .unblocker(true)
            .asp(false)
            .build()
            .expect("build"),
        CrawlerConfig::builder("https://web-scraping.dev")
            .asp(false)
            .unblocker(true)
            .build()
            .expect("build"),
    ] {
        assert!(!cfg.unblocker_enabled());
        assert!(crawl_body(&cfg).get("asp").is_none());
    }
}

#[test]
fn crawler_explicit_asp_true_wins_over_unblocker_false_in_either_order() {
    for cfg in [
        CrawlerConfig::builder("https://web-scraping.dev")
            .unblocker(false)
            .asp(true)
            .build()
            .expect("build"),
        CrawlerConfig::builder("https://web-scraping.dev")
            .asp(true)
            .unblocker(false)
            .build()
            .expect("build"),
    ] {
        assert!(cfg.unblocker_enabled());
        assert_eq!(crawl_body(&cfg)["asp"], serde_json::Value::Bool(true));
    }
}

#[test]
fn crawler_unblocker_off_omits_the_key() {
    let cfg = CrawlerConfig::builder("https://web-scraping.dev")
        .unblocker(false)
        .build()
        .expect("build");
    assert!(crawl_body(&cfg).get("asp").is_none());
}

#[test]
fn crawler_disabling_after_build_turns_the_feature_off_under_either_name() {
    let mut legacy = CrawlerConfig::builder("https://web-scraping.dev")
        .asp(true)
        .build()
        .expect("build");
    legacy.asp = false;
    assert!(!legacy.unblocker_enabled());
    assert!(crawl_body(&legacy).get("asp").is_none());

    let mut current = CrawlerConfig::builder("https://web-scraping.dev")
        .unblocker(true)
        .build()
        .expect("build");
    current.set_unblocker(false);
    assert!(!current.unblocker_enabled());
    assert!(crawl_body(&current).get("asp").is_none());
}

#[test]
fn crawler_unblocker_reaches_the_multipart_config_part() {
    let cfg = CrawlerConfig::builder_url_list(["https://web-scraping.dev/a"])
        .unblocker(true)
        .build()
        .expect("build");
    let (body, _content_type) = cfg.to_multipart_body().expect("multipart");
    let body = String::from_utf8(body).expect("utf8");
    assert!(body.contains("\"asp\":true"), "body was: {}", body);
    assert!(!body.contains("unblocker"), "body was: {}", body);
}

// ---------------------------------------------------------------------------
// `unblocker` / `asp` PARITY MATRIX
//
// The guarantee a customer migrating from `asp` to `unblocker` relies on is
// not "unblocker sets the flag" — it is that the two names are
// INDISTINGUISHABLE. So the tests below compare WHOLE emitted outputs (the
// full query-pair list, the full JSON body, the full multipart body, plus the
// whole stored struct) for two configs that differ only in which name the
// caller reached for. Comparing everything is the point: a divergence in any
// other field fails here, where a targeted assertion on the one key would
// pass. The truth table then walks every combination of the two names,
// including the conflicting rows.
// ---------------------------------------------------------------------------

use scrapfly_sdk::config::crawler::CrawlerConfigBuilder;
use scrapfly_sdk::config::scrape::ScrapeConfigBuilder;
use scrapfly_sdk::{
    CrawlerContentFormat, ExtractionModel, Format, FormatOption, HttpMethod, ProxyPool,
    ScreenshotFlag,
};

/// Which of the two input names a case reaches for.
#[derive(Clone, Copy, Debug)]
enum Input {
    /// The deprecated name, kept working forever.
    Asp,
    /// The current customer-facing name.
    Unblocker,
}

/// Order in which both names are applied when a case supplies both.
#[derive(Clone, Copy, Debug)]
enum Order {
    AspFirst,
    UnblockerFirst,
}

/// One row of the truth table: what the caller supplied under each name, and
/// the outcome the decided precedence produces.
struct ParityRow {
    case: &'static str,
    asp: Option<bool>,
    unblocker: Option<bool>,
    enabled: bool,
}

/// Precedence, identical in every Scrapfly SDK: an explicitly supplied `asp`
/// wins; `unblocker` is consulted only when `asp` was not supplied; the two
/// are never OR-ed.
///
/// CROSS-SDK NOTE on the two conflict rows. Python, TypeScript and Rust all
/// resolve `asp=false, unblocker=true` to OFF, as pinned here. GO ANSWERS ON
/// for that one row: its `ASP` field is a plain `bool`, so a supplied `false`
/// is byte-identical to the zero value and cannot be honoured. That divergence
/// is documented in the Go SDK's `unblocker.go` and README, and the Go test row that
/// pins it is named
/// GO_LANGUAGE_FORCED_EXCEPTION_documented_divergence_not_a_bug. It is the ONLY
/// cell where the four SDKs disagree; nothing here may be "fixed" to match Go.
const PARITY_MATRIX: &[ParityRow] = &[
    ParityRow {
        case: "neither name supplied",
        asp: None,
        unblocker: None,
        enabled: false,
    },
    ParityRow {
        case: "unblocker only = true",
        asp: None,
        unblocker: Some(true),
        enabled: true,
    },
    ParityRow {
        case: "unblocker only = false",
        asp: None,
        unblocker: Some(false),
        enabled: false,
    },
    ParityRow {
        case: "asp only = true",
        asp: Some(true),
        unblocker: None,
        enabled: true,
    },
    ParityRow {
        case: "asp only = false",
        asp: Some(false),
        unblocker: None,
        enabled: false,
    },
    ParityRow {
        case: "both supplied, agreeing on true",
        asp: Some(true),
        unblocker: Some(true),
        enabled: true,
    },
    ParityRow {
        case: "both supplied, agreeing on false",
        asp: Some(false),
        unblocker: Some(false),
        enabled: false,
    },
    ParityRow {
        case: "conflict: asp=false vetoes unblocker=true",
        asp: Some(false),
        unblocker: Some(true),
        enabled: false,
    },
    ParityRow {
        case: "conflict: asp=true wins over unblocker=false",
        asp: Some(true),
        unblocker: Some(false),
        enabled: true,
    },
];

/// Call order only matters when both names are supplied; the precedence is
/// order-independent, so both orders are exercised for those rows.
fn orders(row: &ParityRow) -> &'static [Order] {
    if row.asp.is_some() && row.unblocker.is_some() {
        &[Order::AspFirst, Order::UnblockerFirst]
    } else {
        &[Order::AspFirst]
    }
}

fn apply_scrape(b: ScrapeConfigBuilder, row: &ParityRow, order: Order) -> ScrapeConfigBuilder {
    match (row.asp, row.unblocker, order) {
        (Some(a), Some(u), Order::AspFirst) => b.asp(a).unblocker(u),
        (Some(a), Some(u), Order::UnblockerFirst) => b.unblocker(u).asp(a),
        (Some(a), None, _) => b.asp(a),
        (None, Some(u), _) => b.unblocker(u),
        (None, None, _) => b,
    }
}

fn apply_crawler(b: CrawlerConfigBuilder, row: &ParityRow, order: Order) -> CrawlerConfigBuilder {
    match (row.asp, row.unblocker, order) {
        (Some(a), Some(u), Order::AspFirst) => b.asp(a).unblocker(u),
        (Some(a), Some(u), Order::UnblockerFirst) => b.unblocker(u).asp(a),
        (Some(a), None, _) => b.asp(a),
        (None, Some(u), _) => b.unblocker(u),
        (None, None, _) => b,
    }
}

/// Emitted query pairs in emission order — the whole output, not a lookup.
/// `to_query_pairs` pushes in a fixed sequence and the map-backed fields are
/// `BTreeMap`s, so the order is deterministic and part of the contract.
fn scrape_pairs_ordered(cfg: &ScrapeConfig) -> Vec<(String, String)> {
    cfg.to_query_pairs().expect("pairs")
}

/// The literal query string the request would carry, built the way
/// `Client::build_url` builds it (percent-encoding included).
fn scrape_query_string(cfg: &ScrapeConfig) -> String {
    let mut u = url::Url::parse("https://api.scrapfly.io/scrape").expect("base url");
    {
        let mut q = u.query_pairs_mut();
        for (k, v) in scrape_pairs_ordered(cfg) {
            q.append_pair(&k, &v);
        }
    }
    u.query().unwrap_or_default().to_string()
}

/// A whole-output comparison is only as strong as the output has fields to
/// diverge in. If a fixture is ever trimmed, or a serializer regresses to
/// emitting almost nothing, every equality below would still pass while its
/// name claimed it compared "the whole output". This floor stops that; the Go
/// SDK's matrix carries the same guard (`len(legacy) < 25`).
const MIN_LOADED_PAIRS: usize = 25;

fn assert_not_vacuous<T>(emitted: &[T], what: &str) {
    assert!(
        emitted.len() >= MIN_LOADED_PAIRS,
        "{what} emits only {} entries; a whole-output comparison over that proves \
         almost nothing. Expected at least {MIN_LOADED_PAIRS}.",
        emitted.len()
    );
}

/// A config exercising a wide slice of the surface, so that whole-output
/// equality proves the two input names diverge in NOTHING, not just in the
/// anti-bot key.
fn loaded_scrape(input: Input, v: bool) -> ScrapeConfig {
    let b = loaded_scrape_builder();
    let b = match input {
        Input::Asp => b.asp(v),
        Input::Unblocker => b.unblocker(v),
    };
    b.build().expect("build")
}

/// The loaded scrape surface WITHOUT the anti-bot toggle, so the truth table
/// can apply both names to it in either order.
fn loaded_scrape_builder() -> ScrapeConfigBuilder {
    ScrapeConfig::builder("https://web-scraping.dev/parity")
        .method(HttpMethod::Post)
        .body("payload=1")
        .header("X-Test", "value")
        .cookie("sid", "abc")
        .country("US")
        .proxy_pool(ProxyPool::PublicResidentialPool)
        .render_js(true)
        .wait_for_selector(".ready")
        .rendering_wait(250)
        .rendering_stage("domcontentloaded")
        .geolocation("48.85,2.35")
        .auto_scroll(true)
        .js("window.x = 1;")
        .js_scenario(serde_json::json!([{"click": {"selector": ".more"}}]))
        .screenshot("hero", "fullpage")
        .screenshot_flag(ScreenshotFlag::HighQuality)
        .cache(true)
        .cache_ttl(60)
        .cache_clear(true)
        .timeout(30000)
        .cost_budget(25)
        .retry(false)
        .session("parity")
        .session_sticky_proxy(false)
        .tag("a")
        .tag("b")
        .webhook("hook")
        .debug(true)
        .ssl(true)
        .dns(true)
        .correlation_id("cid-1")
        .format(Format::Markdown)
        .format_option(FormatOption::OnlyContent)
        .extraction_model(ExtractionModel::Product)
        .os("linux")
        .lang("fr")
        .lang("en")
        .browser_brand("chrome")
        .proxified_response()
}

fn loaded_crawler(input: Input, v: bool) -> CrawlerConfig {
    let b = loaded_crawler_builder();
    let b = match input {
        Input::Asp => b.asp(v),
        Input::Unblocker => b.unblocker(v),
    };
    b.build().expect("build")
}

/// The loaded crawler surface WITHOUT the anti-bot toggle.
fn loaded_crawler_builder() -> CrawlerConfigBuilder {
    CrawlerConfig::builder("https://web-scraping.dev/parity")
        .page_limit(10)
        .max_depth(3)
        .max_duration(600)
        .max_api_credit(100)
        .exclude_paths(vec!["/private".to_string()])
        .ignore_base_path_restriction(true)
        .follow_external_links(true)
        .allowed_external_domains(vec!["httpbin.dev".to_string()])
        .follow_internal_subdomains(false)
        .allowed_internal_subdomains(vec!["shop.web-scraping.dev".to_string()])
        .header("X-Test", "value")
        .delay(100)
        .user_agent("parity/1.0")
        .max_concurrency(4)
        .rendering_delay(500)
        .use_sitemaps(true)
        .ignore_no_follow(true)
        .respect_robots_txt(false)
        .cache(true)
        .cache_ttl(60)
        .cache_clear(true)
        .content_format(CrawlerContentFormat::Markdown)
        .extraction_rules(serde_json::json!({"title": "h1"}))
        .search(true)
        .refresh(true)
        .refresh_interval(REFRESH_MIN_INTERVAL)
        .proxy_pool("public_residential_pool")
        .country("us")
        .webhook_name("hook")
        .webhook_event(CrawlerWebhookEvent::CrawlerStarted)
}

fn loaded_crawler_url_list(input: Input, v: bool) -> CrawlerConfig {
    let b = CrawlerConfig::builder_url_list([
        "https://web-scraping.dev/a",
        "https://web-scraping.dev/b",
    ])
    .page_limit(10)
    .header("X-Test", "value")
    .content_format(CrawlerContentFormat::Markdown)
    .country("us");
    let b = match input {
        Input::Asp => b.asp(v),
        Input::Unblocker => b.unblocker(v),
    };
    b.build().expect("build")
}

/// Multipart body with the random boundary folded to a fixed token, so two
/// bodies from two separate calls are comparable as whole byte strings.
fn multipart_normalized(cfg: &CrawlerConfig) -> (String, String) {
    let (body, content_type) = cfg.to_multipart_body().expect("multipart");
    let boundary = content_type
        .rsplit("boundary=")
        .next()
        .expect("boundary in content-type")
        .to_string();
    let body = String::from_utf8(body).expect("utf8 body");
    (
        body.replace(&boundary, "BOUNDARY"),
        content_type.replace(&boundary, "BOUNDARY"),
    )
}

// --- 1. EQUIVALENCE: whole emitted output, both names, both values ---------

#[test]
fn scrape_asp_and_unblocker_emit_an_identical_whole_output() {
    for v in [true, false] {
        let by_asp = loaded_scrape(Input::Asp, v);
        let by_unblocker = loaded_scrape(Input::Unblocker, v);

        assert_not_vacuous(&scrape_pairs_ordered(&by_asp), "loaded scrape query pairs");

        // The whole pair list, in emission order — not a lookup of one key.
        assert_eq!(
            scrape_pairs_ordered(&by_asp),
            scrape_pairs_ordered(&by_unblocker),
            ".asp({v}) and .unblocker({v}) must emit the same query parameters, all of them"
        );
        // The literal query string the request would carry.
        assert_eq!(
            scrape_query_string(&by_asp),
            scrape_query_string(&by_unblocker),
            ".asp({v}) and .unblocker({v}) must produce the same request URL"
        );
        // The whole stored struct: every field, not only the anti-bot slot.
        assert_eq!(
            format!("{:?}", by_asp),
            format!("{:?}", by_unblocker),
            ".asp({v}) and .unblocker({v}) must store the same config"
        );
    }
}

#[test]
fn crawler_asp_and_unblocker_emit_an_identical_whole_body() {
    for v in [true, false] {
        let by_asp = loaded_crawler(Input::Asp, v);
        let by_unblocker = loaded_crawler(Input::Unblocker, v);

        let keys: Vec<String> = serde_json::to_value(&by_asp)
            .expect("serialize")
            .as_object()
            .expect("object")
            .keys()
            .cloned()
            .collect();
        assert_not_vacuous(&keys, "loaded crawl body");

        // Byte-identical POST /crawl body, every key.
        assert_eq!(
            String::from_utf8(by_asp.to_json_body().expect("body")).expect("utf8"),
            String::from_utf8(by_unblocker.to_json_body().expect("body")).expect("utf8"),
            ".asp({v}) and .unblocker({v}) must serialize the same crawl body"
        );
        assert_eq!(
            format!("{:?}", by_asp),
            format!("{:?}", by_unblocker),
            ".asp({v}) and .unblocker({v}) must store the same config"
        );
    }
}

#[test]
fn crawler_url_list_asp_and_unblocker_emit_an_identical_multipart_body() {
    // The url_list crawl posts multipart, a second emitted form of the same
    // config; the config part must not diverge between the two names either.
    for v in [true, false] {
        let by_asp = multipart_normalized(&loaded_crawler_url_list(Input::Asp, v));
        let by_unblocker = multipart_normalized(&loaded_crawler_url_list(Input::Unblocker, v));
        assert_eq!(
            by_asp, by_unblocker,
            ".asp({v}) and .unblocker({v}) must produce the same multipart body and content type"
        );
    }
}

// --- 2. THE FULL TRUTH TABLE ----------------------------------------------

#[test]
fn scrape_unblocker_truth_table_resolves_and_emits_as_decided() {
    for row in PARITY_MATRIX {
        for &order in orders(row) {
            let cfg = apply_scrape(
                ScrapeConfig::builder("https://web-scraping.dev/matrix"),
                row,
                order,
            );
            let cfg = cfg.build().expect("build");
            let ctx = format!("{} [{:?}]", row.case, order);

            // Resolved outcome, read under both names.
            assert_eq!(
                cfg.unblocker_enabled(),
                row.enabled,
                "{ctx}: unblocker_enabled()"
            );
            assert_eq!(cfg.asp, row.enabled, "{ctx}: the `asp` slot");

            // Emitted wire key.
            let pairs = scrape_pairs_ordered(&cfg);
            let emitted = pairs
                .iter()
                .find(|(k, _)| k == "asp")
                .map(|(_, v)| v.as_str());
            assert_eq!(
                emitted,
                row.enabled.then_some("true"),
                "{ctx}: emitted `asp` query parameter"
            );
        }
    }
}

#[test]
fn crawler_unblocker_truth_table_resolves_and_emits_as_decided() {
    for row in PARITY_MATRIX {
        for &order in orders(row) {
            let cfg = apply_crawler(
                CrawlerConfig::builder("https://web-scraping.dev/matrix"),
                row,
                order,
            );
            let cfg = cfg.build().expect("build");
            let ctx = format!("{} [{:?}]", row.case, order);

            assert_eq!(
                cfg.unblocker_enabled(),
                row.enabled,
                "{ctx}: unblocker_enabled()"
            );
            assert_eq!(cfg.asp, row.enabled, "{ctx}: the `asp` slot");

            let body = crawl_body(&cfg);
            let want = row.enabled.then_some(serde_json::Value::Bool(true));
            assert_eq!(
                body.as_object().expect("object body").get("asp"),
                want.as_ref(),
                "{ctx}: emitted `asp` body key"
            );
        }
    }
}

#[test]
fn crawler_unblocker_truth_table_reaches_the_multipart_and_remote_list_paths() {
    // `builder`, `builder_url_list` and `builder_remote_url_list` each
    // initialize the same three suppliedness flags, and `to_multipart_body` is a
    // SECOND serializer of the resolved value. Driving the whole matrix (not
    // just the two equivalence pairs) through both closes the gap where a
    // conflict row could resolve one way in the JSON body and another in the
    // multipart config part.
    for row in PARITY_MATRIX {
        for &order in orders(row) {
            let ctx = format!("{} [{:?}]", row.case, order);

            // In-memory url_list -> multipart.
            let multipart_cfg = apply_crawler(
                CrawlerConfig::builder_url_list([
                    "https://web-scraping.dev/a",
                    "https://web-scraping.dev/b",
                ]),
                row,
                order,
            )
            .build()
            .expect("build");
            assert_eq!(
                multipart_cfg.unblocker_enabled(),
                row.enabled,
                "{ctx}: builder_url_list resolution"
            );
            let (multipart, _) = multipart_normalized(&multipart_cfg);
            assert_eq!(
                multipart.contains("\"asp\":true"),
                row.enabled,
                "{ctx}: multipart config part must carry `asp` exactly when the row is on: {multipart}"
            );
            assert!(
                !multipart.contains("unblocker"),
                "{ctx}: the new name reached the multipart body: {multipart}"
            );

            // remote_url_list -> JSON body, third constructor.
            let remote_cfg = apply_crawler(
                CrawlerConfig::builder_remote_url_list("https://web-scraping.dev/urls.txt"),
                row,
                order,
            )
            .build()
            .expect("build");
            assert_eq!(
                remote_cfg.unblocker_enabled(),
                row.enabled,
                "{ctx}: builder_remote_url_list resolution"
            );
            let want = row.enabled.then_some(serde_json::Value::Bool(true));
            assert_eq!(
                crawl_body(&remote_cfg)
                    .as_object()
                    .expect("object body")
                    .get("asp"),
                want.as_ref(),
                "{ctx}: remote_url_list body key"
            );
        }
    }
}

#[test]
fn unblocker_truth_table_holds_on_the_loaded_configs_too() {
    // The tables above build from a bare `builder(url)`. A defect that only
    // fires when a conflicting name pair coexists with other populated options
    // — a validation branch, a mutually-exclusive-option check, an ordering
    // effect — would be invisible there. The Go matrix seeds every row from its
    // loaded base for exactly this reason; this is the Rust equivalent.
    for row in PARITY_MATRIX {
        for &order in orders(row) {
            let ctx = format!("{} [{:?}]", row.case, order);

            let scrape = apply_scrape(loaded_scrape_builder(), row, order)
                .build()
                .expect("build");
            assert_eq!(
                scrape.unblocker_enabled(),
                row.enabled,
                "{ctx}: loaded scrape"
            );
            let pairs = scrape_pairs_ordered(&scrape);
            assert_not_vacuous(&pairs, "loaded scrape query pairs");
            assert_eq!(
                pairs
                    .iter()
                    .find(|(k, _)| k == "asp")
                    .map(|(_, v)| v.as_str()),
                row.enabled.then_some("true"),
                "{ctx}: loaded scrape emitted `asp`"
            );

            let crawler = apply_crawler(loaded_crawler_builder(), row, order)
                .build()
                .expect("build");
            assert_eq!(
                crawler.unblocker_enabled(),
                row.enabled,
                "{ctx}: loaded crawler"
            );
            let want = row.enabled.then_some(serde_json::Value::Bool(true));
            assert_eq!(
                crawl_body(&crawler)
                    .as_object()
                    .expect("object body")
                    .get("asp"),
                want.as_ref(),
                "{ctx}: loaded crawl body"
            );
        }
    }
}

#[test]
fn unblocker_matrix_rows_with_the_same_outcome_are_indistinguishable() {
    // Stronger than the per-row assertions: every path that resolves to the
    // same outcome must produce the SAME whole output, whichever name (or
    // both, in either order) got the caller there.
    for enabled in [true, false] {
        let mut scrape_outputs: Vec<(String, Vec<(String, String)>)> = Vec::new();
        let mut crawl_outputs: Vec<(String, String)> = Vec::new();
        for row in PARITY_MATRIX.iter().filter(|r| r.enabled == enabled) {
            for &order in orders(row) {
                let ctx = format!("{} [{:?}]", row.case, order);
                let scrape = apply_scrape(
                    ScrapeConfig::builder("https://web-scraping.dev/matrix"),
                    row,
                    order,
                )
                .build()
                .expect("build");
                scrape_outputs.push((ctx.clone(), scrape_pairs_ordered(&scrape)));

                let crawl = apply_crawler(
                    CrawlerConfig::builder("https://web-scraping.dev/matrix"),
                    row,
                    order,
                )
                .build()
                .expect("build");
                crawl_outputs.push((
                    ctx,
                    String::from_utf8(crawl.to_json_body().expect("body")).expect("utf8"),
                ));
            }
        }

        let (first_ctx, first) = scrape_outputs.first().cloned().expect("rows");
        for (ctx, out) in &scrape_outputs {
            assert_eq!(
                out, &first,
                "scrape output for {ctx} differs from {first_ctx} although both resolve to enabled={enabled}"
            );
        }
        let (first_ctx, first) = crawl_outputs.first().cloned().expect("rows");
        for (ctx, out) in &crawl_outputs {
            assert_eq!(
                out, &first,
                "crawl body for {ctx} differs from {first_ctx} although both resolve to enabled={enabled}"
            );
        }
    }
}

// --- 3. WIRE KEY -----------------------------------------------------------

#[test]
fn unblocker_never_reaches_the_wire_under_either_input_name() {
    // Emitting the new name, or both names, against a deployment that has not
    // learned it on this parser silently drops a paid feature: the scrape is
    // billed and returns a blocked page. `asp` is the only key that ships.
    for row in PARITY_MATRIX {
        for &order in orders(row) {
            let ctx = format!("{} [{:?}]", row.case, order);

            let scrape = apply_scrape(
                ScrapeConfig::builder("https://web-scraping.dev/matrix"),
                row,
                order,
            )
            .build()
            .expect("build");
            for (k, _) in scrape_pairs_ordered(&scrape) {
                assert!(
                    !k.contains("unblocker"),
                    "{ctx}: query parameter {k:?} carries the new name"
                );
            }
            assert!(
                !scrape_query_string(&scrape).contains("unblocker"),
                "{ctx}: request URL carries the new name"
            );

            let crawl = apply_crawler(
                CrawlerConfig::builder("https://web-scraping.dev/matrix"),
                row,
                order,
            )
            .build()
            .expect("build");
            let body = String::from_utf8(crawl.to_json_body().expect("body")).expect("utf8");
            assert!(
                !body.contains("unblocker"),
                "{ctx}: crawl body carries the new name: {body}"
            );
        }
    }

    // The loaded configs and the multipart form too, not just the bare ones.
    for v in [true, false] {
        for input in [Input::Asp, Input::Unblocker] {
            assert!(!scrape_query_string(&loaded_scrape(input, v)).contains("unblocker"));
            let body = String::from_utf8(loaded_crawler(input, v).to_json_body().expect("body"))
                .expect("utf8");
            assert!(!body.contains("unblocker"));
            let (multipart, _) = multipart_normalized(&loaded_crawler_url_list(input, v));
            assert!(!multipart.contains("unblocker"), "{multipart}");
        }
    }
}

// --- 4. POST-CONSTRUCTION PARITY ------------------------------------------

#[test]
fn scrape_post_construction_names_agree_in_both_directions() {
    for v in [true, false] {
        // Write under the old name, read under the new one.
        let mut by_field = ScrapeConfig::builder("https://web-scraping.dev/mut")
            .build()
            .expect("build");
        by_field.asp = v;
        assert_eq!(
            by_field.unblocker_enabled(),
            v,
            "unblocker_enabled() must report what the `asp` field holds"
        );

        // Write under the new name, read under the old one.
        let mut by_setter = ScrapeConfig::builder("https://web-scraping.dev/mut")
            .build()
            .expect("build");
        by_setter.set_unblocker(v);
        assert_eq!(
            by_setter.asp, v,
            "set_unblocker() must write the slot the `asp` field reads"
        );

        // And both mutations put the same whole thing on the wire.
        assert_eq!(
            scrape_pairs_ordered(&by_field),
            scrape_pairs_ordered(&by_setter)
        );
        assert_eq!(
            scrape_pairs_ordered(&by_field)
                .iter()
                .find(|(k, _)| k == "asp")
                .map(|(_, val)| val.as_str()),
            v.then_some("true")
        );
    }
}

#[test]
fn scrape_mutating_after_build_changes_the_wire_under_either_name() {
    // A template built once and opted in or out of per request is existing
    // customer code; the write has to reach the serializer under both names.
    for start in [true, false] {
        let flipped = !start;

        let mut by_field = ScrapeConfig::builder("https://web-scraping.dev/mut")
            .unblocker(start)
            .build()
            .expect("build");
        by_field.asp = flipped;

        let mut by_setter = ScrapeConfig::builder("https://web-scraping.dev/mut")
            .asp(start)
            .build()
            .expect("build");
        by_setter.set_unblocker(flipped);

        for cfg in [&by_field, &by_setter] {
            assert_eq!(cfg.unblocker_enabled(), flipped);
            assert_eq!(
                scrape_pairs_ordered(cfg)
                    .iter()
                    .find(|(k, _)| k == "asp")
                    .map(|(_, val)| val.as_str()),
                flipped.then_some("true"),
                "the wire must follow the post-build mutation"
            );
        }
        assert_eq!(
            scrape_pairs_ordered(&by_field),
            scrape_pairs_ordered(&by_setter),
            "mutating by field and by setter must leave identical output"
        );
    }
}

#[test]
fn crawler_post_construction_names_agree_in_both_directions() {
    for v in [true, false] {
        let mut by_field = CrawlerConfig::builder("https://web-scraping.dev/mut")
            .build()
            .expect("build");
        by_field.asp = v;
        assert_eq!(by_field.unblocker_enabled(), v);

        let mut by_setter = CrawlerConfig::builder("https://web-scraping.dev/mut")
            .build()
            .expect("build");
        by_setter.set_unblocker(v);
        assert_eq!(by_setter.asp, v);

        assert_eq!(
            String::from_utf8(by_field.to_json_body().expect("body")).expect("utf8"),
            String::from_utf8(by_setter.to_json_body().expect("body")).expect("utf8")
        );
        let want = v.then_some(serde_json::Value::Bool(true));
        assert_eq!(
            crawl_body(&by_field)
                .as_object()
                .expect("object body")
                .get("asp"),
            want.as_ref()
        );
    }
}

#[test]
fn crawler_mutating_after_build_changes_the_wire_under_either_name() {
    for start in [true, false] {
        let flipped = !start;

        let mut by_field = CrawlerConfig::builder("https://web-scraping.dev/mut")
            .unblocker(start)
            .build()
            .expect("build");
        by_field.asp = flipped;

        let mut by_setter = CrawlerConfig::builder("https://web-scraping.dev/mut")
            .asp(start)
            .build()
            .expect("build");
        by_setter.set_unblocker(flipped);

        let want = flipped.then_some(serde_json::Value::Bool(true));
        for cfg in [&by_field, &by_setter] {
            assert_eq!(cfg.unblocker_enabled(), flipped);
            assert_eq!(
                crawl_body(cfg).as_object().expect("object body").get("asp"),
                want.as_ref(),
                "the wire must follow the post-build mutation"
            );
        }
        assert_eq!(
            String::from_utf8(by_field.to_json_body().expect("body")).expect("utf8"),
            String::from_utf8(by_setter.to_json_body().expect("body")).expect("utf8")
        );
    }
}

// --- The struct-literal path ----------------------------------------------

#[test]
fn scrape_struct_literal_asp_matches_the_unblocker_builder() {
    // Customers who fill the struct directly write `asp`, the one storage
    // slot. That path must land on exactly the output the current name's
    // builder produces. `session_sticky_proxy: true` mirrors the builder's
    // own default (a session keeps one exit IP unless the caller opts out).
    for v in [true, false] {
        let literal = ScrapeConfig {
            url: "https://web-scraping.dev/literal".to_string(),
            session_sticky_proxy: true,
            asp: v,
            ..Default::default()
        };
        let built = ScrapeConfig::builder("https://web-scraping.dev/literal")
            .unblocker(v)
            .build()
            .expect("build");
        assert_eq!(literal.unblocker_enabled(), built.unblocker_enabled());
        assert_eq!(
            scrape_pairs_ordered(&literal),
            scrape_pairs_ordered(&built),
            "the struct-literal path must emit what .unblocker({v}) emits"
        );
        assert_eq!(format!("{:?}", literal), format!("{:?}", built));
    }
}

#[test]
fn crawler_struct_literal_asp_matches_the_unblocker_builder() {
    for v in [true, false] {
        let literal = CrawlerConfig {
            url: "https://web-scraping.dev/literal".to_string(),
            asp: v,
            ..Default::default()
        };
        let built = CrawlerConfig::builder("https://web-scraping.dev/literal")
            .unblocker(v)
            .build()
            .expect("build");
        assert_eq!(literal.unblocker_enabled(), built.unblocker_enabled());
        assert_eq!(
            String::from_utf8(literal.to_json_body().expect("body")).expect("utf8"),
            String::from_utf8(built.to_json_body().expect("body")).expect("utf8"),
            "the struct-literal path must serialize what .unblocker({v}) serializes"
        );
        assert_eq!(format!("{:?}", literal), format!("{:?}", built));
    }
}

#[test]
fn struct_literal_has_one_slot_so_supplied_false_and_unset_coincide() {
    // NOT a divergence, and deliberately not named like one: on the
    // struct-literal path there is a single `asp` slot, so "supplied false" and
    // "never supplied" are the same config and both resolve to off — exactly
    // what Python, TypeScript and Go do for those rows. Rust answers the whole
    // matrix the way the other SDKs do; the ONE cell where any SDK differs is
    // Go's `ASP: false, Unblocker: BoolPtr(true)`, whose test row is named
    // GO_LANGUAGE_FORCED_EXCEPTION_documented_divergence_not_a_bug. Nothing
    // here belongs in that category.
    //
    // The builders do NOT collapse the two — they track suppliedness, which is
    // why `.asp(false)` can veto `.unblocker(true)` — so no builder row is
    // lost; the coincidence is confined to the struct-literal and
    // post-build-field path, where there is one slot and nothing to disagree
    // with.
    let supplied_false = ScrapeConfig {
        url: "https://web-scraping.dev/literal".to_string(),
        session_sticky_proxy: true,
        asp: false,
        ..Default::default()
    };
    let never_supplied = ScrapeConfig {
        url: "https://web-scraping.dev/literal".to_string(),
        session_sticky_proxy: true,
        ..Default::default()
    };
    assert_eq!(
        scrape_pairs_ordered(&supplied_false),
        scrape_pairs_ordered(&never_supplied),
        "on the literal path the two are the same config, and both leave the feature off"
    );
    assert!(!supplied_false.unblocker_enabled());

    // The builder, by contrast, keeps them apart: a supplied false vetoes.
    let vetoed = ScrapeConfig::builder("https://web-scraping.dev/literal")
        .asp(false)
        .unblocker(true)
        .build()
        .expect("build");
    let deferred = ScrapeConfig::builder("https://web-scraping.dev/literal")
        .unblocker(true)
        .build()
        .expect("build");
    assert!(!vetoed.unblocker_enabled(), "supplied asp=false wins");
    assert!(deferred.unblocker_enabled(), "unsupplied asp defers");
}

// --- 8. CLIENT LAYER -------------------------------------------------------
//
// Every assertion above stops at the config serializer. Nothing pinned that the
// key survives the CLIENT: a param whitelist, a rename shim or a
// re-serialization between `to_query_pairs` and `build_url` would leave the
// whole matrix green while the wire lost the flag. These drive a real `Client`
// against a one-shot local server and read the request line it actually sent.

/// Runs one scrape against a local server and returns the raw request text.
async fn captured_scrape_request(cfg: &ScrapeConfig) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let server = tokio::spawn(capture_one_request(
        listener,
        r#"{"result":{"status":"DONE","success":true,"status_code":200,"content":"","format":"text"}}"#,
    ));

    let client = Client::builder()
        .api_key("scp-live-key")
        .host(format!("http://127.0.0.1:{}", port))
        .build()
        .expect("client");

    // The assertion is about the request the client SENT; how the stub envelope
    // decodes is beside the point, so the result is deliberately not unwrapped.
    let _ = client.scrape(cfg).await;

    server.await.expect("server")
}

/// The query string of a captured `GET /scrape?...` request line.
fn captured_query(raw: &str) -> String {
    let line = raw.lines().next().expect("request line");
    let target = line.split_whitespace().nth(1).expect("request target");
    target
        .split_once('?')
        .map(|(_, q)| q.to_string())
        .unwrap_or_default()
}

#[tokio::test]
async fn client_sends_the_asp_wire_key_under_either_input_name() {
    for input in [Input::Asp, Input::Unblocker] {
        let raw = captured_scrape_request(&loaded_scrape(input, true)).await;
        let query = captured_query(&raw);
        assert!(
            query.contains("asp=true"),
            "{input:?}: `asp` missing from the sent request line: {query}"
        );
        assert!(
            !query.contains("unblocker"),
            "{input:?}: the new name reached the wire: {query}"
        );
    }
}

#[tokio::test]
async fn client_omits_the_key_when_the_feature_is_off() {
    for input in [Input::Asp, Input::Unblocker] {
        let query = captured_query(&captured_scrape_request(&loaded_scrape(input, false)).await);
        assert!(
            !query.contains("asp="),
            "{input:?}: `asp` emitted while the feature is off: {query}"
        );
        assert!(!query.contains("unblocker"), "{input:?}: {query}");
    }
}

#[tokio::test]
async fn client_sends_an_identical_query_string_under_both_names() {
    // The WHOLE query the client put on the wire, not just the one key.
    let by_asp = captured_query(&captured_scrape_request(&loaded_scrape(Input::Asp, true)).await);
    let by_unblocker =
        captured_query(&captured_scrape_request(&loaded_scrape(Input::Unblocker, true)).await);

    assert!(
        by_asp.split('&').count() >= MIN_LOADED_PAIRS,
        "the client sent only {} params; the comparison would be near-vacuous: {by_asp}",
        by_asp.split('&').count()
    );
    assert_eq!(
        by_asp, by_unblocker,
        "the client must send an identical query string for the two names"
    );
    assert!(by_asp.contains("asp=true"));
}

// --- 9. ERROR SURFACE ------------------------------------------------------

#[test]
fn unblocker_named_predicate_matches_the_asp_bypass_variant() {
    // A variant cannot be aliased in Rust, so the rename reaches the error
    // surface as a predicate. Go exposes `ErrUnblockerBypassFailed` and the
    // TypeScript / Python SDKs `ScrapflyUnblockerError` for the same failure; a
    // customer who renamed the config parameter needs an unblocker-named way to
    // test for it here too.
    let asp_failure = scrapfly_sdk::error::from_response(
        422,
        br#"{"code":"ERR::ASP::SHIELD_PROTECTION_FAILED","message":"shield failed"}"#,
        0,
        false,
    );
    assert!(matches!(
        asp_failure,
        scrapfly_sdk::error::ScrapflyError::AspBypassFailed(_)
    ));
    assert!(
        asp_failure.is_unblocker_failure(),
        "is_unblocker_failure() must be true for exactly the AspBypassFailed variant"
    );

    // Negative control: a different failure must NOT answer true, so the
    // predicate is evidence and not a constant.
    let proxy_failure = scrapfly_sdk::error::from_response(
        422,
        br#"{"code":"ERR::PROXY::UNAVAILABLE","message":"no proxy"}"#,
        0,
        false,
    );
    assert!(!proxy_failure.is_unblocker_failure());
}

#[test]
fn vault_linked_service_round_trips_as_1password() {
    // The variant name cannot spell the wire value, so the discriminator rides
    // on a per-variant serde rename; as_str() must agree with it or the link
    // and probe bodies would disagree on the provider.
    assert_eq!(VaultLinkedService::OnePassword.as_str(), "1password");
    assert_eq!(
        serde_json::to_value(VaultLinkedService::OnePassword).expect("serializable"),
        serde_json::json!("1password")
    );
    let service: VaultLinkedService = serde_json::from_str("\"1password\"").expect("known service");
    assert_eq!(service, VaultLinkedService::OnePassword);
    serde_json::from_str::<VaultLinkedService>("\"bitwarden\"").expect_err("unregistered service");
}

/// A client of an address nothing listens on, its key in a header, or in the query through an HTTP client of its own.
fn unreachable_client(own_http_client: bool) -> Client {
    let mut builder = Client::builder()
        .api_key("scp-live-0123456789abcdef")
        .host("http://127.0.0.1:1");
    if own_http_client {
        builder = builder.http_client(reqwest::Client::new());
    }
    builder.build().expect("client")
}

#[tokio::test]
async fn a_transport_error_does_not_print_the_key() {
    for own_http_client in [false, true] {
        let client = unreachable_client(own_http_client);
        let config = ScrapeConfig::builder("https://web-scraping.dev/")
            .correlation_id("a")
            .build()
            .expect("config");
        let account = client.account().await.err();
        let batch = client.scrape_batch(&[config]).await.err();

        assert!(matches!(account, Some(ScrapflyError::Transport(_))));
        assert!(matches!(batch, Some(ScrapflyError::Config(_))));
        for err in [account, batch] {
            let err = err.expect("nothing listens on port 1");
            let shown = format!("{err} {err:?}");
            assert!(!shown.contains("0123456789abcdef"), "{shown}");
            assert!(shown.contains("http://127.0.0.1:1/"), "{shown}");
            assert_eq!(shown.contains("key=REDACTED"), own_http_client, "{shown}");
        }
    }
}

#[tokio::test]
async fn a_transport_error_keeps_its_cause() {
    let err = unreachable_client(true)
        .account()
        .await
        .expect_err("nothing listens on port 1");
    let source = std::error::Error::source(&err).expect("the reqwest error is the source");

    assert!(
        source.downcast_ref::<reqwest::Error>().is_some(),
        "{source:?}"
    );
    assert!(!format!("{source} {source:?}").contains("0123456789abcdef"));
}

/// Serves `/scrape` with a large object envelope, then the object itself, one request per connection, and hands back the
/// raw requests.
async fn serve_large_object(
    listener: tokio::net::TcpListener,
    format: &'static str,
    content_type: &'static str,
    body: &'static [u8],
) -> Vec<String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let mut requests = Vec::new();
    let port = listener.local_addr().expect("addr").port();
    let envelope = format!(
        r#"{{"config":{{"url":"https://web-scraping.dev/product/1"}},"context":{{}},"result":{{"status":"DONE","success":true,"status_code":200,"format":"{}","content":"http://127.0.0.1:{}/scrape/large_object/01"}}}}"#,
        format, port
    );
    let replies: [(&str, Vec<u8>); 2] = [
        ("application/json", envelope.into_bytes()),
        (content_type, body.to_vec()),
    ];

    for (reply_type, reply) in replies {
        let (mut socket, _) = listener.accept().await.expect("accept");
        let mut raw = Vec::new();
        let mut buf = [0u8; 4096];
        while !raw.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = socket.read(&mut buf).await.expect("read");
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&buf[..n]);
        }
        requests.push(String::from_utf8_lossy(&raw).into_owned());
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            reply_type,
            reply.len()
        );
        socket.write_all(head.as_bytes()).await.expect("write");
        socket.write_all(&reply).await.expect("write");
        socket.flush().await.expect("flush");
    }
    requests
}

#[tokio::test]
async fn a_large_blob_keeps_every_byte_as_base64() {
    use base64::Engine;

    const PDF: &[u8] = b"%PDF-1.7\n\x00\xff\x8b\xe2\x80";
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let server = tokio::spawn(serve_large_object(listener, "blob", "application/pdf", PDF));

    let client = Client::builder()
        .api_key("scp-live-key")
        .host(format!("http://127.0.0.1:{}", port))
        .build()
        .expect("client");
    let cfg = ScrapeConfig::builder("https://web-scraping.dev/product/1")
        .build()
        .expect("config");
    let result = client.scrape(&cfg).await.expect("scrape");
    for raw in server.await.expect("server") {
        assert_eq!(authorization(&raw), ["Bearer scp-live-key"], "{raw}");
    }

    // An inline binary result is base64 too: one way to read either.
    assert_eq!(result.result.format, "binary");
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&result.result.content)
        .expect("base64 content");
    assert_eq!(bytes, PDF);
}

/// Through an HTTP client of the caller's own, whose requests have the key in the query.
#[tokio::test]
async fn a_large_clob_is_its_text() {
    const PAGE: &[u8] = br#"{"products": [{"id": 1}]}"#;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let server = tokio::spawn(serve_large_object(
        listener,
        "clob",
        "application/json; charset=utf-8",
        PAGE,
    ));

    let client = Client::builder()
        .api_key("scp-live-key")
        .host(format!("http://127.0.0.1:{}", port))
        .http_client(reqwest::Client::new())
        .build()
        .expect("client");
    let cfg = ScrapeConfig::builder("https://web-scraping.dev/product/1")
        .build()
        .expect("config");
    let result = client.scrape(&cfg).await.expect("scrape");
    let requests = server.await.expect("server");
    let query = request_query(cfg.to_query_pairs().expect("pairs"));
    let scrape = format!("GET /scrape?key=scp-live-key&{} ", &query[1..]);
    assert!(requests[0].starts_with(&scrape), "{}", requests[0]);
    assert!(
        requests[1].starts_with("GET /scrape/large_object/01?key=scp-live-key "),
        "{}",
        requests[1]
    );
    for raw in requests {
        assert!(authorization(&raw).is_empty(), "{raw}");
    }

    assert_eq!(result.result.format, "text");
    assert_eq!(result.result.content.as_bytes(), PAGE);
}

async fn scrape_against(
    response_body: &'static str,
) -> Result<scrapfly_sdk::result::scrape::ScrapeResult, Box<scrapfly_sdk::ScrapflyError>> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let server = tokio::spawn(capture_one_request(listener, response_body));
    let client = Client::builder()
        .api_key("scp-test-key")
        .host(format!("http://127.0.0.1:{}", port))
        .build()
        .expect("client");
    let config = ScrapeConfig::builder("https://web-scraping.dev/product/1")
        .webhook("my-webhook")
        .build()
        .expect("config");
    let answer = client.scrape(&config).await.map_err(Box::new);
    server.await.expect("server");
    answer
}

#[tokio::test]
async fn scrape_queued_for_a_webhook_is_returned() {
    let result = scrape_against(
        r#"{"config":{},"context":{},"uuid":"01","result":{"status":"QUEUED","success":null,"status_code":null,"content":"","error":null}}"#,
    )
    .await
    .expect("a queued scrape is no error");
    assert_eq!(result.result.status, "QUEUED");
    assert!(!result.result.success);
}

#[tokio::test]
async fn scrape_that_failed_is_still_an_error() {
    let answer = scrape_against(
        r#"{"config":{},"context":{},"uuid":"01","result":{"status":"DONE","success":false,"status_code":500,"content":"","error":null}}"#,
    )
    .await;
    assert!(answer.is_err());
}

async fn batch_with_a_webhook_against(
    status: u16,
    inner: &str,
) -> scrapfly_sdk::batch::BatchOutcome {
    use futures_util::StreamExt;

    let body = format!(
        r#"{{"correlation_id":"hook","webhook_name":"my-webhook","job_uuid":"01","enqueued":true,"result":{}}}"#,
        inner
    );
    let multipart = format!(
        "--b0und\r\nContent-Type: application/json\r\nX-Scrapfly-Correlation-Id: hook\r\nX-Scrapfly-Scrape-Status: {}\r\nContent-Length: {}\r\n\r\n{}\r\n--b0und--\r\n",
        status,
        body.len(),
        body
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let server = tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let (mut socket, _) = listener.accept().await.expect("accept");
        let mut raw = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let n = socket.read(&mut buf).await.expect("read");
            raw.extend_from_slice(&buf[..n]);
            let text = String::from_utf8_lossy(&raw).to_string();
            if let Some(end) = text.find("\r\n\r\n") {
                let want = text
                    .to_ascii_lowercase()
                    .split("content-length:")
                    .nth(1)
                    .and_then(|v| {
                        v.lines()
                            .next()
                            .map(|l| l.trim().parse::<usize>().unwrap_or(0))
                    })
                    .unwrap_or(0);
                if raw.len() - (end + 4) >= want {
                    break;
                }
            }
        }
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: multipart/mixed; boundary=b0und\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            multipart.len(),
            multipart
        );
        socket.write_all(response.as_bytes()).await.expect("write");
    });
    let client = Client::builder()
        .api_key("scp-test-key")
        .host(format!("http://127.0.0.1:{}", port))
        .build()
        .expect("client");
    let config = ScrapeConfig::builder("https://web-scraping.dev/product/1")
        .webhook("my-webhook")
        .correlation_id("hook")
        .build()
        .expect("config");
    let stream = client.scrape_batch(&[config]).await.expect("batch");
    futures_util::pin_mut!(stream);
    let (_, outcome) = stream.next().await.expect("one part");
    server.await.expect("server");
    outcome
}

#[tokio::test]
async fn batch_reads_the_enqueue_ack_of_a_webhook() {
    let outcome = batch_with_a_webhook_against(
        202,
        r#"{"config":{},"context":{},"uuid":"01","result":{"status":"QUEUED","success":null,"status_code":null,"content":"","error":null}}"#,
    )
    .await;
    match outcome {
        scrapfly_sdk::batch::BatchOutcome::Scrape(result) => {
            assert_eq!(result.result.status, "QUEUED");
            assert_eq!(result.uuid, "01");
        }
        other => panic!("not a scrape: {other:?}"),
    }
}

#[tokio::test]
async fn batch_keeps_the_error_of_a_failed_enqueue() {
    let outcome = batch_with_a_webhook_against(
        429,
        r#"{"config":{},"context":{},"uuid":"01","result":{"status":"DONE","success":false,"status_code":null,"content":"","error":{"code":"ERR::WEBHOOK::QUEUE_FULL","message":"full"}}}"#,
    )
    .await;
    match outcome {
        scrapfly_sdk::batch::BatchOutcome::Scrape(result) => {
            let error = result.result.error.expect("the error is kept");
            assert_eq!(error.code, "ERR::WEBHOOK::QUEUE_FULL");
        }
        other => panic!("not a scrape: {other:?}"),
    }
}

#[test]
fn axtree_format_and_crawler_content_format() {
    let scrape = ScrapeConfig::builder("https://web-scraping.dev/products")
        .format(Format::Axtree)
        .format_option(FormatOption::NoLinks)
        .format_option(FormatOption::OnlyContent)
        .build()
        .expect("build scrape");
    let params = scrape.to_query_pairs().expect("query pairs");
    assert!(params
        .iter()
        .any(|(k, v)| k == "format" && v == "axtree:no_links,only_content"));

    let crawl = CrawlerConfig::builder("https://web-scraping.dev/products")
        .content_format(CrawlerContentFormat::Axtree)
        .build()
        .expect("build crawl");
    let raw = crawl.to_json_body().expect("json body");
    let body: serde_json::Value = serde_json::from_slice(&raw).expect("parse json");
    assert_eq!(body["content_formats"], serde_json::json!(["axtree"]));
}

/// A key with the characters a query must escape.
const ODD_KEY: &str = "__API+KEY/1=__";

/// An API on 127.0.0.1, the client's API host and Cloud Browser host, that takes one request, answers `body` with a
/// 200, and hands back the raw request.
async fn api_once(body: &'static str) -> (Client, tokio::task::JoinHandle<String>) {
    api_once_at("", "", body).await
}

/// `api_once` with the API host ending in `api_path` and the Cloud Browser host in `browser_path`.
async fn api_once_at(
    api_path: &str,
    browser_path: &str,
    body: &'static str,
) -> (Client, tokio::task::JoinHandle<String>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let address = listener.local_addr().expect("addr");
    let server = tokio::spawn(capture_one_request(listener, body));
    let client = Client::builder()
        .api_key(ODD_KEY)
        .host(format!("http://{address}{api_path}"))
        .cloud_browser_host(format!("http://{address}{browser_path}"))
        .build()
        .expect("client");
    (client, server)
}

/// The raw request starts with `METHOD PATH`, then the query, then ` HTTP/1.1`, and carries the key and the SDK's user
/// agent in its headers.
fn assert_request(raw: &str, method: &str, path: &str, query: &str) {
    let line = format!("{method} {path}{query} HTTP/1.1");
    assert!(raw.starts_with(&line), "want {line}, raw: {raw}");
    assert_eq!(
        authorization(raw),
        [format!("Bearer {ODD_KEY}")],
        "raw: {raw}"
    );
    assert!(
        raw.to_ascii_lowercase()
            .contains("\r\nuser-agent: scrapfly-rust-sdk\r\n"),
        "raw: {raw}"
    );
}

/// The values of the `Authorization` headers of a raw request.
fn authorization(raw: &str) -> Vec<&str> {
    raw.lines()
        .filter_map(|line| line.split_once(": "))
        .filter(|(name, _)| name.eq_ignore_ascii_case("authorization"))
        .map(|(_, value)| value)
        .collect()
}

/// Each call sends its method to the path of its id, escaped: the ids hold a space, a slash and a question mark.
#[tokio::test]
async fn a_cloud_browser_call_sends_its_method_to_the_path_of_its_id() {
    let (client, server) = api_once(concat!(
        r#"{"session_id":"checkout flow/1","run_id":"run-1","proxy_pool":"datacenter","#,
        r#""start_time":"2026-12-06T10:00:00Z","runtime_ms":4200,"timeout":900,"attached_by":"playwright","#,
        r#""attached_at":"2026-12-06T10:00:01Z","env":"LIVE","project":"default","annotations":{"team":"growth"},"#,
        r#""stop_url":"/run/run-1/stop","mcp_endpoint":"/mcp/run-1","vnc_enabled":true,"rtc_enabled":true,"#,
        r#""vnc_password":"vnc-secret","rtc_username":"rtc-user","rtc_password":"rtc-secret","#,
        r#""bandwidth_up":10,"bandwidth_down":20}"#,
    ))
    .await;
    let session = client
        .cloud_browser_session("checkout flow/1")
        .await
        .expect("session");
    assert_request(
        &server.await.expect("server"),
        "GET",
        "/session/checkout%20flow%2F1",
        "",
    );
    assert_eq!(
        session,
        scrapfly_sdk::CloudBrowserSession {
            session_id: "checkout flow/1".into(),
            run_id: "run-1".into(),
            proxy_pool: "datacenter".into(),
            start_time: "2026-12-06T10:00:00Z".into(),
            runtime_ms: 4200,
            timeout: 900,
            attached_by: "playwright".into(),
            attached_at: "2026-12-06T10:00:01Z".into(),
            env: "LIVE".into(),
            project: "default".into(),
            annotations: [("team".to_string(), "growth".to_string())].into(),
            stop_url: "/run/run-1/stop".into(),
            mcp_endpoint: "/mcp/run-1".into(),
            vnc_enabled: true,
            rtc_enabled: true,
            vnc_password: "vnc-secret".into(),
            rtc_username: "rtc-user".into(),
            rtc_password: "rtc-secret".into(),
            bandwidth_up: 10,
            bandwidth_down: 20,
        }
    );

    let (client, server) = api_once(concat!(
        r#"{"session_id":"plain","run_id":"run-3","proxy_pool":"datacenter","start_time":"2026-12-06T10:00:00Z","#,
        r#""runtime_ms":1,"timeout":900,"attached_at":"0001-01-01T00:00:00Z","stop_url":"/run/run-3/stop","#,
        r#""bandwidth_up":0,"bandwidth_down":0}"#,
    ))
    .await;
    let plain = client
        .cloud_browser_session("plain")
        .await
        .expect("session with its optional keys left out");
    assert_request(&server.await.expect("server"), "GET", "/session/plain", "");
    assert_eq!(
        plain,
        scrapfly_sdk::CloudBrowserSession {
            session_id: "plain".into(),
            run_id: "run-3".into(),
            proxy_pool: "datacenter".into(),
            start_time: "2026-12-06T10:00:00Z".into(),
            runtime_ms: 1,
            timeout: 900,
            attached_at: "0001-01-01T00:00:00Z".into(),
            stop_url: "/run/run-3/stop".into(),
            ..Default::default()
        }
    );

    let (client, server) = api_once(concat!(
        r#"{"run_id":"run/1?x","state":"finished","start_time":"2026-12-06T10:00:00Z","#,
        r#""end_time":"2026-12-06T10:00:31Z","runtime_ms":31000,"bandwidth_up":1,"bandwidth_down":2,"#,
        r#""proxy_pool":"residential","session_id":"checkout flow/1","success":true,"api_credits":12,"#,
        r#""navigated_urls":["https://web-scraping.dev/products"],"first_url":"https://web-scraping.dev/products"}"#,
    ))
    .await;
    let info = client
        .cloud_browser_run_info("run/1?x")
        .await
        .expect("run info");
    assert_request(
        &server.await.expect("server"),
        "GET",
        "/run/run%2F1%3Fx/info",
        "",
    );
    assert_eq!(
        info,
        scrapfly_sdk::CloudBrowserRunInfo {
            run_id: "run/1?x".into(),
            state: "finished".into(),
            start_time: "2026-12-06T10:00:00Z".into(),
            end_time: "2026-12-06T10:00:31Z".into(),
            runtime_ms: 31000,
            bandwidth_up: 1,
            bandwidth_down: 2,
            proxy_pool: "residential".into(),
            session_id: "checkout flow/1".into(),
            success: true,
            error_code: String::new(),
            api_credits: 12,
            navigated_urls: vec!["https://web-scraping.dev/products".into()],
            first_url: "https://web-scraping.dev/products".into(),
        }
    );

    let (client, server) = api_once(
        r#"{"run_id":"run-2","state":"finished","success":false,"error_code":"ERR::BROWSER::SESSION_TIMEOUT"}"#,
    )
    .await;
    let failed = client
        .cloud_browser_run_info("run-2")
        .await
        .expect("run info of a failed run");
    assert_request(&server.await.expect("server"), "GET", "/run/run-2/info", "");
    assert_eq!(
        failed,
        scrapfly_sdk::CloudBrowserRunInfo {
            run_id: "run-2".into(),
            state: "finished".into(),
            error_code: "ERR::BROWSER::SESSION_TIMEOUT".into(),
            ..Default::default()
        }
    );

    let (client, server) = api_once(
        r#"{"success":true,"run_id":"run/1?x","session_id":"checkout flow/1","message":"Session terminated successfully"}"#,
    )
    .await;
    let stopped = client
        .cloud_browser_run_stop("run/1?x")
        .await
        .expect("run stop");
    assert_request(
        &server.await.expect("server"),
        "POST",
        "/run/run%2F1%3Fx/stop",
        "",
    );
    assert_eq!(
        stopped,
        scrapfly_sdk::CloudBrowserStopResult {
            success: true,
            run_id: "run/1?x".into(),
            session_id: "checkout flow/1".into(),
            message: "Session terminated successfully".into(),
        }
    );
}

/// An id holding a space, a slash and a question mark, and the one path segment it must become.
const ODD_ID: (&str, &str) = ("a b/c?d", "a%20b%2Fc%3Fd");

/// A second odd id, a vault item's item id, so that the two ids of its path cannot trade places unseen.
const ODD_ITEM_ID: (&str, &str) = ("e f#g", "e%20f%23g");

/// A call that sends the key, and its ids when it has some: a Cloud Browser call, a Crawler API call, a schedule
/// call, or a call on a fixed path of the API host.
#[derive(Clone, Copy, Debug)]
enum RestCall {
    Unblock,
    ExtensionList,
    ExtensionGet,
    ExtensionUpload,
    ExtensionDelete,
    VaultCreate,
    VaultList,
    VaultGet,
    VaultUpdate,
    VaultDelete,
    VaultRotate,
    VaultItemList,
    VaultItemCreate,
    VaultItemUpdate,
    VaultItemDelete,
    VaultServiceLink,
    VaultServiceUpdate,
    VaultServiceUnlink,
    VaultServiceSync,
    VaultServiceTest,
    RunPlayback,
    RunVideo,
    SessionStop,
    Sessions,
    CrawlStatus,
    CrawlUrls,
    CrawlContentsJson,
    CrawlContentsPlain,
    CrawlContentsBatch,
    CrawlRefreshNow,
    CrawlRefreshSettings,
    CrawlRefreshHistory,
    CrawlCancel,
    CrawlArtifact,
    ScheduleGet,
    ScheduleUpdate,
    ScheduleCancel,
    SchedulePause,
    ScheduleResume,
    ScheduleExecute,
    ScheduleCreateScrape,
    ScheduleCreateScreenshot,
    ScheduleCreateCrawler,
    ScheduleList,
    ScheduleListScrape,
    ScheduleListScreenshot,
    ScheduleListCrawler,
    VerifyApiKey,
    Account,
    Classify,
    Scrape,
    ScrapeProxified,
    ScrapeBatch,
    Screenshot,
    Extract,
    CrawlStart,
    CrawlSearch,
    CrawlPrompt,
    CrawlPromptAnswer,
    CrawlExtract,
    BrowserMonitoringMetrics,
}

impl RestCall {
    /// The scrape `Scrape` sends.
    fn scrape_config() -> ScrapeConfig {
        ScrapeConfig::builder("https://web-scraping.dev/products")
            .build()
            .expect("scrape config")
    }

    /// The screenshot `Screenshot` sends.
    fn screenshot_config() -> scrapfly_sdk::ScreenshotConfig {
        scrapfly_sdk::ScreenshotConfig::builder("https://web-scraping.dev/products")
            .build()
            .expect("screenshot config")
    }

    /// The extraction `Extract` sends.
    fn extraction_config() -> scrapfly_sdk::ExtractionConfig {
        scrapfly_sdk::ExtractionConfig::builder(b"<h1>Products</h1>".to_vec(), "text/html")
            .build()
            .expect("extraction config")
    }

    /// Sends the call with `id` as its id (a crawl's uuid, a schedule's id), and `item_id` as a vault item's item id;
    /// returns the error it answered, `None` when it went through.
    async fn send(self, client: &Client, id: &str, item_id: &str) -> Option<ScrapflyError> {
        let item = serde_json::json!({"type": "login", "label": "shop", "origin": "https://web-scraping.dev"});
        let page = "https://web-scraping.dev/products";
        match self {
            Self::Unblock => client
                .cloud_browser_unblock(&scrapfly_sdk::UnblockConfig {
                    url: "https://web-scraping.dev".into(),
                    ..Default::default()
                })
                .await
                .err(),
            Self::ExtensionList => client.cloud_browser_extension_list().await.err(),
            Self::ExtensionGet => client.cloud_browser_extension_get(id).await.err(),
            Self::ExtensionUpload => {
                let path = std::env::temp_dir()
                    .join(format!("scrapfly-sdk-extension-{}.zip", std::process::id()));
                std::fs::write(&path, b"PK\x03\x04zip").expect("write the extension");
                let sent = client.cloud_browser_extension_upload(&path).await.err();
                std::fs::remove_file(&path).expect("remove the extension");
                sent
            }
            Self::ExtensionDelete => client.cloud_browser_extension_delete(id).await.err(),
            Self::VaultCreate => client.cloud_browser_vault_create("shop", None).await.err(),
            Self::VaultList => client.cloud_browser_vault_list().await.err(),
            Self::VaultGet => client.cloud_browser_vault_get(id).await.err(),
            Self::VaultUpdate => client
                .cloud_browser_vault_update(id, Some("shop"), None)
                .await
                .err(),
            Self::VaultDelete => client.cloud_browser_vault_delete(id).await.err(),
            Self::VaultRotate => client
                .cloud_browser_vault_rotate(id, "vault-key")
                .await
                .err(),
            Self::VaultItemList => client.cloud_browser_vault_item_list(id).await.err(),
            Self::VaultItemCreate => client
                .cloud_browser_vault_item_create(id, "vault-key", item)
                .await
                .err(),
            Self::VaultItemUpdate => client
                .cloud_browser_vault_item_update(id, item_id, None, item)
                .await
                .err(),
            Self::VaultItemDelete => client
                .cloud_browser_vault_item_delete(id, item_id)
                .await
                .err(),
            Self::VaultServiceLink => client
                .cloud_browser_vault_service_link(
                    id,
                    "vault-key",
                    VaultLinkedService::OnePassword,
                    "token",
                    serde_json::json!({"vault_name": "shop"}),
                )
                .await
                .err(),
            Self::VaultServiceUpdate => client
                .cloud_browser_vault_service_update(
                    id,
                    None,
                    None,
                    Some(serde_json::json!({"vault_name": "shop"})),
                )
                .await
                .err(),
            Self::VaultServiceUnlink => client
                .cloud_browser_vault_service_unlink(id, true)
                .await
                .err(),
            Self::VaultServiceSync => client
                .cloud_browser_vault_service_sync(id, "vault-key")
                .await
                .err(),
            Self::VaultServiceTest => client
                .cloud_browser_vault_service_test(id, "vault-key", None, None)
                .await
                .err(),
            Self::RunPlayback => client.cloud_browser_playback(id).await.err(),
            Self::RunVideo => client.cloud_browser_video(id).await.err(),
            Self::SessionStop => client.cloud_browser_session_stop(id).await.err(),
            Self::Sessions => client.cloud_browser_sessions().await.err(),
            Self::CrawlStatus => client.crawl_status(id).await.err(),
            Self::CrawlUrls => client.crawl_urls(id, None, 1, 10).await.err(),
            Self::CrawlContentsJson => client
                .crawl_contents_json(id, CrawlerContentFormat::Markdown, None, None)
                .await
                .err(),
            Self::CrawlContentsPlain => client
                .crawl_contents_plain(id, page, CrawlerContentFormat::Markdown)
                .await
                .err(),
            Self::CrawlContentsBatch => client
                .crawl_contents_batch(id, &[page.into()], &[CrawlerContentFormat::Markdown])
                .await
                .err(),
            Self::CrawlRefreshNow => client.crawl_refresh_now(id).await.err(),
            Self::CrawlRefreshSettings => client
                .crawl_refresh_settings(
                    id,
                    &CrawlRefreshSettings {
                        enabled: Some(false),
                        ..Default::default()
                    },
                )
                .await
                .err(),
            Self::CrawlRefreshHistory => client.crawl_refresh_history(id, None).await.err(),
            Self::CrawlCancel => client.crawl_cancel(id).await.err(),
            Self::CrawlArtifact => client
                .crawl_artifact(id, scrapfly_sdk::CrawlerArtifactType::Warc)
                .await
                .err(),
            Self::ScheduleGet => client.get_schedule(id).await.err(),
            Self::ScheduleUpdate => client
                .update_schedule(id, &scrapfly_sdk::UpdateScheduleRequest::default())
                .await
                .err(),
            Self::ScheduleCancel => client.cancel_schedule(id).await.err(),
            Self::SchedulePause => client.pause_schedule(id).await.err(),
            Self::ScheduleResume => client.resume_schedule(id).await.err(),
            Self::ScheduleExecute => client.execute_schedule(id).await.err(),
            Self::ScheduleCreateScrape => client
                .create_scrape_schedule(
                    std::collections::HashMap::new(),
                    &scrapfly_sdk::CreateScheduleRequest::default(),
                )
                .await
                .err(),
            Self::ScheduleCreateScreenshot => client
                .create_screenshot_schedule(
                    std::collections::HashMap::new(),
                    &scrapfly_sdk::CreateScheduleRequest::default(),
                )
                .await
                .err(),
            Self::ScheduleCreateCrawler => client
                .create_crawler_schedule(
                    std::collections::HashMap::new(),
                    &scrapfly_sdk::CreateScheduleRequest::default(),
                )
                .await
                .err(),
            Self::ScheduleList => client
                .list_schedules(Some(&scrapfly_sdk::ListSchedulesOptions {
                    status: Some("ACTIVE".into()),
                    kind: Some("api.scrape".into()),
                }))
                .await
                .err(),
            Self::ScheduleListScrape => client.list_scrape_schedules(Some("PAUSED")).await.err(),
            Self::ScheduleListScreenshot => {
                client.list_screenshot_schedules(Some("PAUSED")).await.err()
            }
            Self::ScheduleListCrawler => client.list_crawler_schedules(Some("PAUSED")).await.err(),
            Self::VerifyApiKey => client.verify_api_key().await.err(),
            Self::Account => client.account().await.err(),
            Self::Classify => client
                .classify(&scrapfly_sdk::result::classify::ClassifyRequest {
                    url: page.into(),
                    status_code: 200,
                    headers: None,
                    body: None,
                    method: None,
                })
                .await
                .err(),
            Self::Scrape => client.scrape(&Self::scrape_config()).await.err(),
            Self::ScrapeProxified => client.scrape_proxified(&Self::scrape_config()).await.err(),
            Self::ScrapeBatch => client
                .scrape_batch(&[ScrapeConfig::builder("https://web-scraping.dev/products")
                    .correlation_id("products")
                    .build()
                    .expect("scrape config")])
                .await
                .err(),
            Self::Screenshot => client.screenshot(&Self::screenshot_config()).await.err(),
            Self::Extract => client.extract(&Self::extraction_config()).await.err(),
            Self::CrawlStart => client
                .start_crawl(
                    &scrapfly_sdk::CrawlerConfig::builder("https://web-scraping.dev")
                        .build()
                        .expect("crawler config"),
                )
                .await
                .err(),
            Self::CrawlSearch => client.crawl_search(id, "price", None).await.err(),
            Self::CrawlPrompt => client.crawl_prompt(id, "Which product?", None).await.err(),
            Self::CrawlPromptAnswer => client
                .crawl_prompt_answer(id, "Which product?", None)
                .await
                .err(),
            Self::CrawlExtract => client
                .crawl_extract(
                    id,
                    "Every product",
                    &serde_json::json!({"type": "object"}),
                    None,
                )
                .await
                .err(),
            Self::BrowserMonitoringMetrics => client
                .get_browser_monitoring_metrics(&Default::default())
                .await
                .err(),
        }
    }
}

/// `call`, sent with the odd ids, makes the request `METHOD PATH` then the query to `server`.
async fn assert_sent(
    call: RestCall,
    client: &Client,
    server: tokio::task::JoinHandle<String>,
    method: &str,
    path: &str,
    rest: &str,
) {
    let sent = call.send(client, ODD_ID.0, ODD_ITEM_ID.0).await;

    let raw = tokio::time::timeout(std::time::Duration::from_secs(5), server)
        .await
        .unwrap_or_else(|_| panic!("{method} {path}: no request, the call answered {sent:?}"))
        .expect("server");
    assert_request(&raw, method, path, rest);
}

/// Each call puts each id into its path as one escaped segment, and the key into its header.
#[tokio::test]
async fn call_path_ids() {
    use RestCall::*;
    let odd = ODD_ID.1;
    let item = ODD_ITEM_ID.1;
    // The method, the path, and the query.
    let rows = [
        (Unblock, "POST", "/unblock".to_string(), ""),
        (ExtensionList, "GET", "/extension".to_string(), ""),
        (ExtensionGet, "GET", format!("/extension/{odd}"), ""),
        (ExtensionUpload, "POST", "/extension".to_string(), ""),
        (ExtensionDelete, "DELETE", format!("/extension/{odd}"), ""),
        (VaultCreate, "POST", "/vault".to_string(), ""),
        (VaultList, "GET", "/vault".to_string(), ""),
        (VaultGet, "GET", format!("/vault/{odd}"), ""),
        (VaultUpdate, "PATCH", format!("/vault/{odd}"), ""),
        (VaultDelete, "DELETE", format!("/vault/{odd}"), ""),
        (VaultRotate, "POST", format!("/vault/{odd}/rotate"), ""),
        (VaultItemList, "GET", format!("/vault/{odd}/item"), ""),
        (VaultItemCreate, "POST", format!("/vault/{odd}/item"), ""),
        (
            VaultItemUpdate,
            "PATCH",
            format!("/vault/{odd}/item/{item}"),
            "",
        ),
        (
            VaultItemDelete,
            "DELETE",
            format!("/vault/{odd}/item/{item}"),
            "",
        ),
        (
            VaultServiceLink,
            "POST",
            format!("/vault/{odd}/service"),
            "",
        ),
        (
            VaultServiceUpdate,
            "PATCH",
            format!("/vault/{odd}/service"),
            "",
        ),
        (
            VaultServiceUnlink,
            "DELETE",
            format!("/vault/{odd}/service"),
            "?keep_items=true",
        ),
        (
            VaultServiceSync,
            "POST",
            format!("/vault/{odd}/service/sync"),
            "",
        ),
        (
            VaultServiceTest,
            "POST",
            format!("/vault/{odd}/service/test"),
            "",
        ),
        (RunPlayback, "GET", format!("/run/{odd}/playback"), ""),
        (RunVideo, "GET", format!("/run/{odd}/video"), ""),
        (SessionStop, "POST", format!("/session/{odd}/stop"), ""),
        (Sessions, "GET", "/sessions".to_string(), ""),
        (CrawlStatus, "GET", format!("/crawl/{odd}/status"), ""),
        (
            CrawlUrls,
            "GET",
            format!("/crawl/{odd}/urls"),
            "?page=1&per_page=10",
        ),
        (
            CrawlContentsJson,
            "GET",
            format!("/crawl/{odd}/contents"),
            "?formats=markdown",
        ),
        (
            CrawlContentsPlain,
            "GET",
            format!("/crawl/{odd}/contents"),
            "?formats=markdown&url=https%3A%2F%2Fweb-scraping.dev%2Fproducts&plain=true",
        ),
        (
            CrawlContentsBatch,
            "POST",
            format!("/crawl/{odd}/contents/batch"),
            "?formats=markdown",
        ),
        (CrawlRefreshNow, "POST", format!("/crawl/{odd}/refresh"), ""),
        (
            CrawlRefreshSettings,
            "PATCH",
            format!("/crawl/{odd}/refresh"),
            "",
        ),
        (
            CrawlRefreshHistory,
            "GET",
            format!("/crawl/{odd}/refresh/history"),
            "",
        ),
        (CrawlCancel, "POST", format!("/crawl/{odd}/cancel"), ""),
        (
            CrawlArtifact,
            "GET",
            format!("/crawl/{odd}/artifact"),
            "?type=warc",
        ),
        (ScheduleGet, "GET", format!("/schedules/{odd}"), ""),
        (ScheduleUpdate, "PATCH", format!("/schedules/{odd}"), ""),
        (ScheduleCancel, "DELETE", format!("/schedules/{odd}"), ""),
        (SchedulePause, "POST", format!("/schedules/{odd}/pause"), ""),
        (
            ScheduleResume,
            "POST",
            format!("/schedules/{odd}/resume"),
            "",
        ),
        (
            ScheduleExecute,
            "POST",
            format!("/schedules/{odd}/execute"),
            "",
        ),
        (
            ScheduleCreateScrape,
            "POST",
            "/scrape/schedules".to_string(),
            "",
        ),
        (
            ScheduleCreateScreenshot,
            "POST",
            "/screenshot/schedules".to_string(),
            "",
        ),
        (
            ScheduleCreateCrawler,
            "POST",
            "/crawl/schedules".to_string(),
            "",
        ),
        (
            ScheduleList,
            "GET",
            "/schedules".to_string(),
            "?status=ACTIVE&kind=api.scrape",
        ),
        (
            ScheduleListScrape,
            "GET",
            "/scrape/schedules".to_string(),
            "?status=PAUSED",
        ),
        (
            ScheduleListScreenshot,
            "GET",
            "/screenshot/schedules".to_string(),
            "?status=PAUSED",
        ),
        (
            ScheduleListCrawler,
            "GET",
            "/crawl/schedules".to_string(),
            "?status=PAUSED",
        ),
    ];
    for (call, method, path, rest) in rows {
        let (client, server) = api_once("{}").await;

        assert_sent(call, &client, server, method, &path, rest).await;
    }
}

/// The query pairs as they stand in a request line.
fn request_query(pairs: Vec<(String, String)>) -> String {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs)
        .finish();
    format!("?{query}")
}

/// A call to the API goes under the API host's path and a Cloud Browser call under its own host's, with or without a
/// slash at the end of either.
#[tokio::test]
async fn a_call_keeps_the_path_of_its_host() {
    use RestCall::*;
    let odd = ODD_ID.1;
    let scrape = request_query(RestCall::scrape_config().to_query_pairs().expect("pairs"));
    let proxified = request_query(
        ScrapeConfig::builder("https://web-scraping.dev/products")
            .proxified_response()
            .build()
            .expect("scrape config")
            .to_query_pairs()
            .expect("pairs"),
    );
    let screenshot = request_query(
        RestCall::screenshot_config()
            .to_query_pairs()
            .expect("pairs"),
    );
    let extraction = request_query(
        RestCall::extraction_config()
            .to_query_pairs()
            .expect("pairs"),
    );
    // The API host's path, the Cloud Browser host's, and the prefix each puts before a call's path.
    for (api_path, browser_path, api, browser) in [
        ("/", "/", "", ""),
        ("/api", "/browser", "/api", "/browser"),
        ("/api/", "/browser/", "/api", "/browser"),
    ] {
        // The method, the path, and the query.
        for (call, method, path, rest) in [
            (CrawlStatus, "GET", format!("{api}/crawl/{odd}/status"), ""),
            (ScheduleGet, "GET", format!("{api}/schedules/{odd}"), ""),
            (
                ExtensionGet,
                "GET",
                format!("{browser}/extension/{odd}"),
                "",
            ),
            (VerifyApiKey, "GET", format!("{api}/account"), ""),
            (Account, "GET", format!("{api}/account"), ""),
            (Classify, "POST", format!("{api}/classify"), ""),
            (Scrape, "GET", format!("{api}/scrape"), scrape.as_str()),
            (
                ScrapeProxified,
                "GET",
                format!("{api}/scrape"),
                proxified.as_str(),
            ),
            (ScrapeBatch, "POST", format!("{api}/scrape/batch"), ""),
            (
                Screenshot,
                "GET",
                format!("{api}/screenshot"),
                screenshot.as_str(),
            ),
            (
                Extract,
                "POST",
                format!("{api}/extraction"),
                extraction.as_str(),
            ),
            (CrawlStart, "POST", format!("{api}/crawl"), ""),
            (CrawlSearch, "POST", format!("{api}/crawl/search"), ""),
            (CrawlPrompt, "POST", format!("{api}/crawl/prompt"), ""),
            (CrawlPromptAnswer, "POST", format!("{api}/crawl/prompt"), ""),
            (CrawlExtract, "POST", format!("{api}/crawl/extract"), ""),
            (
                BrowserMonitoringMetrics,
                "GET",
                format!("{api}/browser/monitoring/metrics"),
                "",
            ),
            (
                ScheduleCreateScrape,
                "POST",
                format!("{api}/scrape/schedules"),
                "",
            ),
            (
                ScheduleList,
                "GET",
                format!("{api}/schedules"),
                "?status=ACTIVE&kind=api.scrape",
            ),
        ] {
            let (client, server) = api_once_at(api_path, browser_path, "{}").await;

            assert_sent(call, &client, server, method, &path, rest).await;
        }
    }
}

/// A Crawler API call whose uuid goes in its body refuses an empty uuid with the message of the calls whose uuid goes
/// in their path.
#[tokio::test]
async fn a_crawl_call_refuses_an_empty_uuid_as_required() {
    // The host is unreachable on purpose: a Config error proves nothing was sent.
    let client = Client::builder()
        .api_key("scp-live-key")
        .host("http://127.0.0.1:1")
        .build()
        .expect("client");
    use RestCall::*;

    for call in [
        CrawlStatus,
        CrawlSearch,
        CrawlPrompt,
        CrawlPromptAnswer,
        CrawlExtract,
    ] {
        let err = call.send(&client, "", "item-1").await;

        assert!(
            matches!(&err, Some(ScrapflyError::Config(m)) if m == "uuid is required"),
            "{call:?}: {err:?}"
        );
    }
}

/// Each call refuses an empty id, `.` or `..` before any request.
#[tokio::test]
async fn a_call_refuses_an_id_that_is_no_path_segment() {
    // The hosts are unreachable on purpose: a request would fail with a
    // transport error, so a Config error proves nothing was sent.
    let client = Client::builder()
        .api_key("scp-live-key")
        .host("http://127.0.0.1:1")
        .cloud_browser_host("http://127.0.0.1:1")
        .build()
        .expect("client");

    for id in ["", ".", ".."] {
        let mut rows = vec![
            ("session", client.cloud_browser_session(id).await.err()),
            ("run info", client.cloud_browser_run_info(id).await.err()),
            ("run stop", client.cloud_browser_run_stop(id).await.err()),
        ];
        // Every other call with an id; a vault item's two ids each in turn.
        use RestCall::*;
        for (name, call) in [
            ("extension get", ExtensionGet),
            ("extension delete", ExtensionDelete),
            ("vault get", VaultGet),
            ("vault update", VaultUpdate),
            ("vault delete", VaultDelete),
            ("vault rotate", VaultRotate),
            ("vault item list", VaultItemList),
            ("vault item create", VaultItemCreate),
            ("vault service link", VaultServiceLink),
            ("vault service update", VaultServiceUpdate),
            ("vault service unlink", VaultServiceUnlink),
            ("vault service sync", VaultServiceSync),
            ("vault service test", VaultServiceTest),
            ("run playback", RunPlayback),
            ("run video", RunVideo),
            ("session stop", SessionStop),
            ("crawl status", CrawlStatus),
            ("crawl urls", CrawlUrls),
            ("crawl contents as JSON", CrawlContentsJson),
            ("crawl contents as plain text", CrawlContentsPlain),
            ("crawl contents batch", CrawlContentsBatch),
            ("crawl refresh now", CrawlRefreshNow),
            ("crawl refresh settings", CrawlRefreshSettings),
            ("crawl refresh history", CrawlRefreshHistory),
            ("crawl cancel", CrawlCancel),
            ("crawl artifact", CrawlArtifact),
            ("crawl search", CrawlSearch),
            ("crawl prompt", CrawlPrompt),
            ("crawl prompt answer", CrawlPromptAnswer),
            ("crawl extract", CrawlExtract),
            ("schedule get", ScheduleGet),
            ("schedule update", ScheduleUpdate),
            ("schedule cancel", ScheduleCancel),
            ("schedule pause", SchedulePause),
            ("schedule resume", ScheduleResume),
            ("schedule execute", ScheduleExecute),
        ] {
            rows.push((name, call.send(&client, id, "item-1").await));
        }
        let item = serde_json::json!({"label": "shop"});
        rows.push((
            "vault item update, its vault",
            client
                .cloud_browser_vault_item_update(id, "item-1", None, item.clone())
                .await
                .err(),
        ));
        rows.push((
            "vault item update, its item",
            client
                .cloud_browser_vault_item_update("vault-1", id, None, item)
                .await
                .err(),
        ));
        rows.push((
            "vault item delete, its vault",
            client
                .cloud_browser_vault_item_delete(id, "item-1")
                .await
                .err(),
        ));
        rows.push((
            "vault item delete, its item",
            client
                .cloud_browser_vault_item_delete("vault-1", id)
                .await
                .err(),
        ));
        for (name, err) in rows {
            assert!(
                matches!(err, Some(ScrapflyError::Config(_))),
                "{name} of {id:?}: {err:?}"
            );
        }
    }
}

/// The `Authorization` of a scraped page travels in the query, beside the key's header.
#[tokio::test]
async fn scrape_authorization_header() {
    let config = ScrapeConfig::builder("https://web-scraping.dev/product/1")
        .header("authorization", "Bearer page-token")
        .build()
        .expect("config");
    let (client, server) = api_once("{}").await;

    let _ = client.scrape(&config).await;

    let raw = server.await.expect("server");
    let query = request_query(config.to_query_pairs().expect("pairs"));
    assert!(
        query.contains("headers%5Bauthorization%5D=Bearer+page-token"),
        "{query}"
    );
    assert_request(&raw, "GET", "/scrape", &query);
}

/// The user of the host's URL signs in to it, and the key goes in the query.
#[tokio::test]
async fn host_user_keeps_authorization() {
    for (user, authorized) in [
        ("user:secret", "Basic dXNlcjpzZWNyZXQ="),
        (":secret", "Basic OnNlY3JldA=="),
        ("user", "Basic dXNlcjo="),
    ] {
        let (client, server) = api_once("{}").await;
        let host = client.host().replace("http://", &format!("http://{user}@"));
        let client = Client::builder()
            .api_key(ODD_KEY)
            .host(host)
            .build()
            .expect("client");

        let _ = client.list_schedules(None).await;

        let raw = server.await.expect("server");
        assert!(
            raw.starts_with("GET /schedules?key=__API%2BKEY%2F1%3D__ "),
            "{raw}"
        );
        assert_eq!(authorization(&raw), [authorized]);
    }
}

/// A client given to the builder keeps its own `Authorization`, and the key goes in the query.
#[tokio::test]
async fn http_client_keeps_authorization() {
    let mut gateway = reqwest::header::HeaderMap::new();
    gateway.insert("authorization", "Bearer gateway-token".parse().unwrap());
    let sends_nothing: [&str; 0] = [];

    for (headers, authorized) in [
        (gateway, &["Bearer gateway-token"][..]),
        (Default::default(), &sends_nothing[..]),
    ] {
        let (client, server) = api_once("{}").await;
        let http = reqwest::Client::builder()
            .default_headers(headers)
            .build()
            .expect("http client");
        let client = Client::builder()
            .api_key(ODD_KEY)
            .host(client.host())
            .http_client(http)
            .build()
            .expect("client");

        let _ = client.account().await;

        let raw = server.await.expect("server");
        assert!(
            raw.starts_with("GET /account?key=__API%2BKEY%2F1%3D__ "),
            "{raw}"
        );
        assert_eq!(authorization(&raw), authorized);
    }
}

/// The request callback gets the headers of the SDK, the key marked as not to print.
#[tokio::test]
async fn on_request_headers() {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = seen.clone();
    let client = Client::builder()
        .api_key("key")
        .host("http://127.0.0.1:1")
        .on_request(std::sync::Arc::new(move |_, _, headers| {
            recorded.lock().unwrap().push(headers.clone())
        }))
        .build()
        .expect("client");

    client
        .verify_api_key()
        .await
        .expect_err("nothing listens on port 1");

    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0]["user-agent"], "Scrapfly-Rust-SDK");
    assert_eq!(seen[0]["authorization"], "Bearer key");
    assert!(seen[0]["authorization"].is_sensitive());
}

/// A key no header can carry goes in the query.
#[tokio::test]
async fn unprintable_key() {
    let (client, server) = api_once("{}").await;
    let client = Client::builder()
        .api_key("key\n")
        .host(client.host())
        .build()
        .expect("client");

    client.verify_api_key().await.expect("answered");

    let raw = server.await.expect("server");
    assert!(raw.starts_with("GET /account?key=key%0A "), "{raw}");
    assert!(authorization(&raw).is_empty(), "{raw}");
}

const PRECISE_FIRST: &str = r#""extraction_rules":{"/products/featured":{"type":"model","value":"product"},"/products/*":{"type":"prompt","value":"title"}}"#;
const GENERAL_FIRST: &str = r#""extraction_rules":{"/products/*":{"type":"prompt","value":"title"},"/products/featured":{"type":"model","value":"product"}}"#;

fn precise_rule() -> (&'static str, serde_json::Value) {
    (
        "/products/featured",
        serde_json::json!({"type": "model", "value": "product"}),
    )
}

fn general_rule() -> (&'static str, serde_json::Value) {
    (
        "/products/*",
        serde_json::json!({"type": "prompt", "value": "title"}),
    )
}

/// The body has the rules of the list in its order, those of the object sorted, for a seed URL and
/// for a list of URLs.
#[test]
fn crawler_extraction_rules_body() {
    let (precise, general) = (precise_rule(), general_rule());
    let object = serde_json::json!({general.0: general.1.clone(), precise.0: precise.1.clone()});
    type SetRules = Box<dyn Fn(CrawlerConfigBuilder) -> CrawlerConfigBuilder>;
    let cases: [(SetRules, &str); 3] = [
        (
            Box::new(|b| b.ordered_extraction_rules([precise_rule(), general_rule()])),
            PRECISE_FIRST,
        ),
        (
            Box::new(|b| b.ordered_extraction_rules([general_rule(), precise_rule()])),
            GENERAL_FIRST,
        ),
        (
            Box::new(move |b| b.extraction_rules(object.clone())),
            GENERAL_FIRST,
        ),
    ];
    for (set_rules, want) in cases {
        let seed = set_rules(CrawlerConfig::builder("https://web-scraping.dev/"))
            .build()
            .expect("build")
            .to_json_body()
            .expect("body");
        let (list, _) = set_rules(CrawlerConfig::builder_url_list([
            "https://web-scraping.dev/products",
        ]))
        .build()
        .expect("build")
        .to_multipart_body()
        .expect("body");

        for body in [seed, list] {
            let body = String::from_utf8(body).expect("utf-8");
            assert!(body.contains(want), "{body} does not hold {want}");
        }
    }
}

#[test]
fn crawler_extraction_rules_omitted_when_empty() {
    let body = CrawlerConfig::builder("https://web-scraping.dev/")
        .ordered_extraction_rules(Vec::<(String, serde_json::Value)>::new())
        .build()
        .expect("build")
        .to_json_body()
        .expect("body");

    let body = String::from_utf8(body).expect("utf-8");
    assert!(!body.contains("extraction_rules"), "{body}");
}

#[test]
fn crawler_extraction_rules_exclusive() {
    for rules in [vec![precise_rule()], vec![]] {
        let built = CrawlerConfig::builder("https://web-scraping.dev/")
            .extraction_rules(serde_json::json!({"*": general_rule().1}))
            .ordered_extraction_rules(rules)
            .build();

        match built {
            Err(ScrapflyError::Config(message)) => assert!(
                message.contains("extraction_rules and ordered_extraction_rules"),
                "{message}"
            ),
            other => panic!("{other:?} instead of a Config error"),
        }
    }
}

/// A wrong list is refused by the builder, and by a config serialized without it.
#[test]
fn crawler_extraction_rules_wrong_pairs() {
    for (rules, want) in [
        (
            serde_json::json!([["/a", {}], ["*", {}], ["/a", {}]]),
            "two rules for the pattern \"/a\"",
        ),
        (
            serde_json::json!([["*", {}], ["/a"]]),
            "pairs, got [\"/a\"]",
        ),
        (
            serde_json::json!([["*", {}, {}]]),
            "pairs, got [\"*\",{},{}]",
        ),
        (serde_json::json!([[1, {}]]), "pairs, got [1,{}]"),
        (serde_json::json!(["*"]), "pairs, got \"*\""),
    ] {
        let built = CrawlerConfig::builder("https://web-scraping.dev/")
            .extraction_rules(rules.clone())
            .build();
        let serialized = serde_json::to_vec(&CrawlerConfig {
            extraction_rules: Some(rules),
            ..Default::default()
        });

        match built {
            Err(ScrapflyError::Config(message)) => {
                assert!(message.contains(want), "{message} does not hold {want}")
            }
            other => panic!("{other:?} instead of a Config error with {want}"),
        }
        let error = serialized.expect_err(want).to_string();
        assert!(error.contains(want), "{error} does not hold {want}");
    }
}
