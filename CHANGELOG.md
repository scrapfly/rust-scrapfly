# Changelog

## 3.0.0 (2027-01-01)

### Breaking changes

- `DownloadError::Base64` holds the `DecodeError` of `base64` 0.23, it held the one of 0.22. Code that names
  `base64::DecodeError` is touched, to match the error or to convert it into a `DownloadError`, and so is code that
  reads its printed text: the one of an invalid last symbol changed.
  Migration: depend on `base64` 0.23. A match on `InvalidLastSymbol(offset, symbol)` becomes
  `InvalidLastSymbol { offset, symbol, .. }`.
- Rust 1.85 or newer is required (`rust-version`), for `sha2` 0.11.
  Migration: upgrade Rust to 1.85 or newer. Below Rust 1.88, also set `rust-version` and `resolver = "3"` in your
  `Cargo.toml`, for cargo to choose the releases that your Rust builds.
- With the optional feature `chromiumoxide`, `ChromiumoxideCdp::new` takes the `Page` of `chromiumoxide` 0.8, it took the
  one of 0.7.
  Migration: depend on `chromiumoxide` 0.8, and on `async-tungstenite` 0.32 where you depend on it for the TLS of
  `wss://`: with 0.27 the program builds and the connection fails.
- The lowest `bytes` allowed is 1.9, with or without the feature `chromiumoxide`.
  Migration: if you pin it lower, raise the pin.
- `scrape()`, `scrape_proxified()`, `screenshot()`, `extract()` and `crawls_search()` are sent again only when the
  connection was never made. They were sent up to 3 times after a 5xx answer or a dropped connection too, so one call
  could be charged twice. The first 5xx or dropped connection is now returned to the caller.
  Migration: match the error of a 5xx or of a dropped connection, and send the call again where a second one does no harm.

## 2.4.0 (2026-12-27)

### Added

- `CrawlerConfigBuilder::ordered_extraction_rules()` sends the extraction rules of a crawl in the order given, where the
  object of `extraction_rules()` is sent sorted by pattern, unless the program turns on serde_json's `preserve_order`. The
  two cannot be set together. The field `CrawlerConfig::extraction_rules` takes the same list as an array of
  `[pattern, rule]` pairs.

## 2.3.0 (2026-12-27)

### Changed

- The API key is sent in the header `Authorization: Bearer`, no longer in the URL of a request. It stays in the URL of
  the Cloud Browser's WebSocket (`cloud_browser_url()`), and in every request to a host whose URL has a user name or
  starts with `http://` with no port, through a client given to `http_client()` or with a key no header can carry. A
  redirect to another host or port no longer carries the header: give `host()` and `cloud_browser_host()` the final URL.

### Fixed

- `scrape()` with the method `HEAD`: `result.response_headers`, `result.status`, `result.format`, `result.log_url` and
  `uuid` are set, they were empty. A page that answers a 2xx other than 200 is a result, a header the page repeats has
  all its values, joined with `, `, and a scrape with a webhook has the status `QUEUED`, `success`
  false and the status code 0 until it runs.
- `crawl_contents_batch()` and `Crawl::read_batch()` return every page of a batch when one is not valid UTF-8: its invalid
  bytes are replaced with `U+FFFD`. They returned no page, without an error.

## 2.2.1 (2026-12-27)

### Fixed

- `scrape()` and `scrape_proxified()` follow the redirect of an `http://` host to the same address in `https://` again, a
  301, 302 or 303 only for a `GET` or `HEAD` without a body. Any other redirect is returned: give `host()` the final URL.

## 2.2.0 (2026-12-27)

### Added

- `ExtractionResult::job_uuid()`: the job of an extraction with a webhook.

### Fixed

- `scrape()` and `scrape_proxified()` return the redirect of a scraped page instead of following it: a `HEAD` scrape has
  the page's 3xx in `result.status_code`, a proxified one its 3xx and `Location`. Build a client given to `http_client()`
  with `redirect(Policy::none())` for the same.
- `extract()` of a config with a webhook returns `Ok`, with the job in `job_uuid()` and the API's answer in `data`: the
  extracted data goes to the webhook. The API's 201 was returned as an error although the extraction was queued.

## 2.1.0 (2026-12-09)

### Added

- `ClientBuilder::cloud_browser_basic_auth(true)` sends the Cloud Browser API key in an `Authorization: Basic` header
  instead of the `api_key` query parameter: `Client::cloud_browser_headers()` returns the header, and
  `Client::cloud_browser_url(&config)` a URL without the key. It is a builder option, not a `BrowserConfig` field, so
  that `BrowserConfig` literals naming every field still compile.
- `Client::cloud_browser_session(session_id)`: one running Cloud Browser session of the key's project and environment,
  with its `run_id`, as a `CloudBrowserSession`.
- `Client::cloud_browser_run_info(run_id)`: a Cloud Browser run's state, its time and bandwidth, and the API credits it
  costs, as a `CloudBrowserRunInfo`.
- `Client::cloud_browser_run_stop(run_id)`: stops a Cloud Browser run by its run id. It is sent once.

### Fixed

- `Client::start_crawl` sends `POST /crawl` once. A 5xx answer or a dropped connection is returned to the caller; it was
  sent up to three times, and each replay could start a second crawl of the same seed.
- `Client::cloud_browser_unblock` sends `POST /unblock` once. A 5xx answer or a dropped connection is returned to the
  caller, who decides whether to call again; it was sent up to three times.
- `UnblockConfig`'s `timeout` and `browser_timeout` documentation gives their unit and limits: seconds, `timeout` at
  most 300, `browser_timeout` from 60 to 1800.
- The Cloud Browser calls put each extension, vault, vault item, run and session id into the URL path as one
  percent-encoded segment, and the API key into the query escaped: an id holding `/`, `?` or `#` reached another route,
  or moved the rest of the path into the query or the fragment. An empty id, `.` or `..` is refused before any request.
- `Client::cloud_browser_session_stop` sends `POST /session/{id}/stop` once. A 5xx answer or a dropped connection is
  returned to the caller; it was sent up to three times, and a stop that went through then answered 404.
- The Cloud Browser calls that create, delete, rotate, link, unlink or sync send their request once:
  `cloud_browser_extension_upload`, `cloud_browser_extension_delete`, `cloud_browser_vault_create`,
  `cloud_browser_vault_delete`, `cloud_browser_vault_rotate`, `cloud_browser_vault_item_create`,
  `cloud_browser_vault_item_delete`, `cloud_browser_vault_service_link`, `cloud_browser_vault_service_unlink` and
  `cloud_browser_vault_service_sync`. A 5xx answer or a dropped connection is returned to the caller. Each was sent up
  to three times, and a call that went through then answered as a second call: a create made a second vault or item, a
  delete, link or unlink answered 404 or 409, a rotate refused the old key with 400, a sync answered 409 or ran a second
  sync, and an upload answered as an update.
- The Crawler API calls put the crawl's uuid into the URL path as one percent-encoded segment: `crawl_status`,
  `crawl_urls`, `crawl_contents_json`, `crawl_contents_plain`, `crawl_contents_batch`, `crawl_refresh_now`,
  `crawl_refresh_settings`, `crawl_refresh_history`, `crawl_cancel` and `crawl_artifact`. A uuid holding `/`, `?` or `#`
  reached another route, or moved the rest of the path into the query or the fragment. A uuid of `.` or `..` is refused
  before any request.
- The schedule calls refuse an empty schedule id, `.` or `..` before any request: `get_schedule`, `update_schedule`,
  `cancel_schedule`, `pause_schedule`, `resume_schedule` and `execute_schedule`. Such an id reached another route, with
  the call's method.
- The calls on a fixed path of the API host add that path once under the host's own path, whatever slash the host
  ends in: `account`, `verify_api_key`, `classify`, `scrape`, `scrape_proxified`, `scrape_batch`, `screenshot`,
  `extract`, `start_crawl`, the crawl search, prompt and extract calls, the monitoring reads, and the schedule creates
  and lists. A host ending in `/` sent `//` before the path, and `scrape_batch` dropped the host's path.
- `crawl_search`, `crawl_prompt`, `crawl_prompt_answer` and `crawl_extract` refuse an empty uuid, `.` or `..` before
  any request, as the other Crawler API calls do: an empty uuid with `uuid is required`.

## 2.0.0 (2026-12-04)

### Breaking changes

- `Format` and `CrawlerContentFormat` have a new member, `Axtree`, and are `#[non_exhaustive]` from this release on, so
  that the next format the API adds is not a breaking change.
  Migration: a `match` on either enum adds a `_` arm.

### Added

- The `axtree` format, a compact outline of the page's accessibility tree: `Format::Axtree` for a scrape (its format
  options apply: `axtree:no_links,only_content`) and `CrawlerContentFormat::Axtree` for a crawler's content formats and
  the reads of its contents.

### Fixed

- A crawl's multipart contents are keyed by the format the API names for each part (`X-Scrapfly-Content-Format`), so
  two formats of one MIME type (`text` and `axtree`) no longer overwrite each other. A lone `text/plain` part is
  `axtree` when `axtree` is the only format asked.

## 1.0.0 (2026-11-30)

### Breaking changes

- Rust 1.83 or newer is required (`rust-version`): no resolution of the dependencies builds below 1.83 any more, since
  the compression of `reqwest` pulls `compression-codecs`, which needs 1.83.
  Migration: upgrade Rust to 1.83 or newer.
- The lowest dependency versions allowed are ones the SDK builds with: `tokio` 1.24.2, `reqwest` 0.12.4 (its first
  release with the `zstd` feature), `serde` 1.0.136, `serde_json` 1.0.50, `rmp-serde` 1.1.1, `serde_urlencoded`
  0.7.1, `thiserror` 1.0.23, `url` 2.2, `futures-util` 0.3.31, `sha2` 0.10.1.
  Migration: if you pin one of them lower, raise the pin.
- `BrowserConfig` has two new public fields, `share_cdp: bool` and `network_policy: Option<NetworkPolicy>`.
  Migration: a `BrowserConfig { .. }` literal adds `share_cdp: false, network_policy: None` or ends with
  `..Default::default()`.

### Added

- `BrowserConfig::share_cdp`: join an existing named browser on a new tab.
- `NetworkPolicy` and `BrowserConfig::network_policy`: allow or block domains (with their subdomains) and IP addresses
  for the session. An allow rule blocks every host it does not match.

### Changed

- The published crate holds the source, the README, the license and the changelog: no docs, examples or tests.
- `extract` waits at least 165s and `crawl_artifact` at least 300s on a client the builder made; a longer `timeout` is
  kept, and an injected `reqwest::Client` keeps its own.

## 0.7.0 (2026-11-15)

### Breaking changes

- `ScreenshotResult` has a new public field, `job_uuid: Option<String>`.
  Migration: a `ScreenshotResult { .. }` literal adds `job_uuid: None`.
- `BrowserConfig` has a new public field, `downloads_stream: bool`.
  Migration: a `BrowserConfig { .. }` literal adds `downloads_stream: false` or ends with `..Default::default()`.
- A large binary result, fetched from its large-object URL by `scrape()`, holds its bytes in `result.content` as base64,
  as an inline `binary` result does. It held them as lossy UTF-8 text, which lost bytes.
  Migration: base64-decode `content` (standard alphabet) when `result.format` is `binary`.
- `scrape_batch` sends the `method` and `body` of each config. A config with a method other than GET, or a body, ran as
  a GET with no body.
  Migration: none for a GET config; check that each config's method and body are the ones you want sent.
- In `scrape_batch`, a config with a webhook yields `BatchOutcome::Scrape` with its queued result, read from the
  enqueue answer.
  Migration: read `result.result.status` (`QUEUED`); the scrape's result goes to the webhook.
- `scrape()` of a config with a webhook returns `Ok` with the queued result (`result.result.status == "QUEUED"`,
  `success` false) instead of an error.
  Migration: check `result.result.status` instead of matching the error.
- `screenshot()` of a config with a webhook returns `Ok` with `job_uuid` set and an empty `image` and `metadata`,
  instead of an error.
  Migration: read `job_uuid`; the image goes to the webhook.
- `screenshot()` returns an error when the API answers 200 with a JSON body, which was returned as the image.
  Migration: handle the error; such a body was never an image.
- `ScreenshotResult::save` returns an `InvalidData` error for an empty image instead of writing an empty file.
  Migration: check `job_uuid` or `image.is_empty()` before saving.
- `Client::cloud_browser_url` writes a path before the query (`wss://host/?...` instead of `wss://host?...`) and joins a
  host that carries a query of its own with `&`. The server receives the same request.
  Migration: a test comparing the exact URL string updates its expected value.
- An error answer's `error` field is read: an `ERR::` value fills `ApiError.code` and any other text fills
  `ApiError.message`, each only when the answer left it empty. A message under `error` was read as the code, and an
  answer carrying both `code` and `error` gave an empty error.
  Migration: match `code` on `ERR::` codes and read the text from `message`.
- `ScrapflyError::Transport` prints its request URL with `key=REDACTED` in place of the API key, and `url()` of the
  wrapped `reqwest::Error` returns that URL. The `reqwest::Error` stays the error's `source()`.
  Migration: take the API key from your own configuration, never from an error.

### Added

- `Client::crawls_extract`, `Client::crawl_extract` and `Crawl::extract`: an object shaped by a JSON Schema, extracted
  from the content of one or more crawls; `CrawlExtractOptions`, `CrawlerExtractResponse` and its `decode`.
- `Client::crawls_prompt_answer`, `Client::crawl_prompt_answer` and `Crawl::prompt_answer`: the whole answer to a
  prompt in one object; `CrawlerPromptAnswer`, `CrawlerPromptSearch`.
- `CloudBrowserDownloads`, `BrowserDownload`, `parse_downloads`, `CdpSender`, `CdpError` and `DownloadError`: read the
  files a Cloud Browser session downloaded over any CDP client, a large one in chunks from its stream handle;
  `BrowserConfig::downloads_stream` asks for stream handles.
- The `chromiumoxide` feature: `ChromiumoxideCdp`, a `CdpSender` over a chromiumoxide `Page`.

### Changed

- The docs name the proxy pools the API accepts: `ProxyPool::PublicDatacenterPool` (the default),
  `PublicResidentialPool` and `PublicTorPool`. `ProxyPool::Basic`, `Unblocker`, `UnblockerUltra` and `Auto` stay,
  documented as pools the API does not accept yet: a request naming one fails with `ERR::PROXY::POOL_NOT_FOUND`.
- The `unblocker` builder methods are no longer documented as deprecated; `asp` stays their deprecated alias.
- `ScreenshotConfig::proxy_pool` is documented as a value the Screenshot API ignores.
- `ResultData.success` reads a JSON `null` as false instead of failing to decode.
- The schedule docs: kinds such as `api.scrape`, a list scoped to the API key's project and environment, pause and
  resume refused with a 409 on a schedule in the wrong state.
- README, crate docs and the `unblocker` example updated to the above.
