use std::net::IpAddr;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use reqwest::header::{HeaderMap, HeaderValue, ACCEPT_LANGUAGE, RETRY_AFTER};
use reqwest::{redirect, Certificate, Client, Response, StatusCode, Url};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;

use crate::config::Config;
use crate::error_report::{self, ErrorInfo};
use crate::i18n::{current_locale_code, tr_args};
use crate::models::{fill_folder_names, Folder, ShoppingList};
use crate::telemetry;

/// Authenticated HTTP client for the Kramli API.
#[derive(Clone)]
pub(crate) struct ApiClient {
    client: Client,
    base_url: String,
    api_key: String,
    min_request_interval: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResourceRequestKind {
    SameOrigin,
    ExternalPublicHttps,
    External,
}

impl ResourceRequestKind {
    fn operation_tag(self) -> &'static str {
        match self {
            Self::SameOrigin => "same_origin",
            Self::ExternalPublicHttps => "external_public_https_resource",
            Self::External => "external_resource",
        }
    }
}

const DEFAULT_RATE_LIMIT_MS: u64 = 120;
const MAX_429_RETRIES: u32 = 3;
const MAX_TRANSIENT_RETRIES: u32 = 2;
const MAX_SAME_ORIGIN_REDIRECTS: usize = 5;
const MAX_RESOURCE_BYTES: usize = 8 * 1024 * 1024;
const MAX_ERROR_MESSAGE_CHARS: usize = 500;
const KRAMLI_RATE_LIMIT_MS_ENV: &str = "KRAMLI_RATE_LIMIT_MS";
const KRAMLI_ALLOW_EXTERNAL_RESOURCES_ENV: &str = "KRAMLI_ALLOW_EXTERNAL_RESOURCES";
const EXTRA_CA_BUNDLE_ENVS: &[&str] = &["SSL_CERT_FILE", "CURL_CA_BUNDLE", "REQUESTS_CA_BUNDLE"];

fn metric_i64(value: impl TryInto<i64>) -> i64 {
    value.try_into().unwrap_or(i64::MAX)
}

static LAST_REQUEST_AT: OnceLock<tokio::sync::Mutex<Option<Instant>>> = OnceLock::new();

impl ApiClient {
    #[cfg(test)]
    pub(crate) fn for_tests(base_url: &str) -> Self {
        Self {
            client: Client::new(),
            base_url: base_url.to_string(),
            api_key: "kramli_test".to_string(),
            min_request_interval: Duration::from_millis(0),
        }
    }

    #[cfg(test)]
    pub(crate) fn base_url_for_tests(&self) -> &str {
        &self.base_url
    }

    #[allow(dead_code)]
    pub(crate) fn live_connection_details(&self) -> (String, String) {
        (self.base_url.clone(), self.api_key.clone())
    }

    /// Build an API client from persisted configuration and keychain credentials.
    pub(crate) fn new(config: &Config) -> Result<Self, String> {
        #[cfg(test)]
        if !crate::test_env::env_access_allowed() {
            return Err("test environment belongs to another test".to_string());
        }
        let credentials = config.credentials().inspect_err(|message| {
            let code = if config.credential_problem().is_some() {
                "credential_error"
            } else {
                "not_authenticated"
            };
            error_report::record(ErrorInfo {
                code: code.to_string(),
                rendered: message.clone(),
                ..ErrorInfo::default()
            });
        })?;
        let api_key = credentials.api_key;
        let base_url = credentials.base_url.trim_end_matches('/').to_string();
        Self::ensure_secure_base_url(&base_url).inspect_err(|message| {
            error_report::record(ErrorInfo {
                code: "insecure_url".to_string(),
                rendered: message.clone(),
                ..ErrorInfo::default()
            });
        })?;
        let client = Self::build_http_client(&base_url)?;
        Ok(Self {
            client,
            base_url,
            api_key,
            min_request_interval: Self::read_rate_limit_interval(),
        })
    }

    /// Reject plaintext `http://` to non-loopback hosts so the API key
    /// (sent in the `X-API-Key` header) is never transmitted in the clear.
    /// `http://localhost`/`127.0.0.1`/`::1` stay allowed for local development.
    fn ensure_secure_base_url(base_url: &str) -> Result<(), String> {
        let parsed = Url::parse(base_url).map_err(|_| {
            tr_args(
                "api-insecure-http",
                &[("host", base_url.trim().to_string())],
            )
        })?;
        if parsed.scheme() != "http" {
            return Ok(());
        };
        let host = parsed.host_str().unwrap_or_default();
        let ip_host = host.trim_start_matches('[').trim_end_matches(']');
        let is_loopback = host == "localhost"
            || host.ends_with(".localhost")
            || ip_host
                .parse::<IpAddr>()
                .map(|addr| addr.is_loopback())
                .unwrap_or(false);
        if is_loopback {
            return Ok(());
        }
        Err(tr_args("api-insecure-http", &[("host", host.to_string())]))
    }

    fn preferred_language() -> String {
        current_locale_code()
    }

    fn read_rate_limit_interval() -> Duration {
        let millis = std::env::var(KRAMLI_RATE_LIMIT_MS_ENV)
            .ok()
            .and_then(|raw| raw.trim().parse::<u64>().ok())
            .unwrap_or(DEFAULT_RATE_LIMIT_MS);
        Duration::from_millis(millis)
    }

    fn extra_root_certificates() -> Vec<Certificate> {
        let mut certs = Vec::new();
        let mut seen_paths = std::collections::BTreeSet::new();
        for key in EXTRA_CA_BUNDLE_ENVS {
            let Ok(raw) = std::env::var(key) else {
                continue;
            };
            let path = raw.trim();
            if path.is_empty() || !seen_paths.insert(path.to_string()) {
                continue;
            }
            let Ok(pem) = std::fs::read(path) else {
                continue;
            };
            if let Ok(parsed) = Certificate::from_pem_bundle(&pem) {
                certs.extend(parsed);
            }
        }
        certs
    }

    /// Follow redirects only within the API origin so the `X-API-Key` header, which reqwest does
    /// not strip on cross-origin redirects, can never be forwarded to another host.
    fn same_origin_redirect_policy(base_url: &str) -> redirect::Policy {
        let origin = Url::parse(base_url).ok();
        redirect::Policy::custom(move |attempt| {
            let allowed = origin.as_ref().is_some_and(|origin| {
                let target = attempt.url();
                target.scheme() == origin.scheme()
                    && target.host_str() == origin.host_str()
                    && target.port_or_known_default() == origin.port_or_known_default()
            });
            if !allowed {
                attempt.stop()
            } else if attempt.previous().len() >= MAX_SAME_ORIGIN_REDIRECTS {
                attempt.error("too many redirects")
            } else {
                attempt.follow()
            }
        })
    }

    fn build_http_client(base_url: &str) -> Result<Client, String> {
        let mut builder = Client::builder()
            .redirect(Self::same_origin_redirect_policy(base_url))
            .http1_only()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(20));
        for cert in Self::extra_root_certificates() {
            builder = builder.add_root_certificate(cert);
        }
        Self::finish_http_client(builder)
    }

    fn finish_http_client(builder: reqwest::ClientBuilder) -> Result<Client, String> {
        builder
            .build()
            .map_err(|e| tr_args("api-http-client-error", &[("error", e.to_string())]))
    }

    fn is_transient_transport_error(err: &reqwest::Error) -> bool {
        err.is_connect() || err.is_timeout() || err.is_request()
    }

    fn format_reqwest_error(err: &reqwest::Error) -> String {
        let mut parts = vec![err.to_string()];
        let mut source = std::error::Error::source(err);
        while let Some(cause) = source {
            let text = cause.to_string();
            if parts.last().is_none_or(|last| last != &text) {
                parts.push(text);
            }
            source = cause.source();
        }
        parts.join(": ")
    }

    fn limiter() -> &'static tokio::sync::Mutex<Option<Instant>> {
        LAST_REQUEST_AT.get_or_init(|| tokio::sync::Mutex::new(None))
    }

    async fn wait_for_rate_limit(&self) -> u128 {
        if self.min_request_interval.is_zero() {
            return 0;
        }

        let mut gate = Self::limiter().lock().await;
        let mut waited_ms = 0;
        if let Some(previous) = *gate {
            let elapsed = previous.elapsed();
            if elapsed < self.min_request_interval {
                let wait = self.min_request_interval - elapsed;
                waited_ms = wait.as_millis();
                tokio::time::sleep(wait).await;
            }
        }
        *gate = Some(Instant::now());
        waited_ms
    }

    fn retry_delay(resp: &Response, attempt: u32) -> Duration {
        if let Some(raw) = resp.headers().get(RETRY_AFTER) {
            if let Ok(value) = raw.to_str() {
                if let Ok(seconds) = value.trim().parse::<u64>() {
                    return Duration::from_secs(seconds.clamp(1, 120));
                }
            }
        }

        let multiplier = 1_u64 << attempt.min(5);
        Duration::from_millis(250_u64.saturating_mul(multiplier))
    }

    async fn send_with_retry<F>(
        &self,
        build_request: F,
        span: Option<&telemetry::TraceSpan>,
    ) -> Result<Response, String>
    where
        F: FnMut() -> reqwest::RequestBuilder,
    {
        self.send_with_retry_policy(build_request, span, true).await
    }

    async fn send_with_retry_policy<F>(
        &self,
        mut build_request: F,
        span: Option<&telemetry::TraceSpan>,
        retry_transient: bool,
    ) -> Result<Response, String>
    where
        F: FnMut() -> reqwest::RequestBuilder,
    {
        let mut attempt = 0;
        let mut wait_ms = 0_u128;
        #[cfg(test)]
        tokio::task::yield_now().await;
        loop {
            wait_ms = wait_ms.saturating_add(self.wait_for_rate_limit().await);
            let resp = match build_request().send().await {
                Ok(resp) => resp,
                Err(e) => {
                    if retry_transient
                        && attempt < MAX_TRANSIENT_RETRIES
                        && Self::is_transient_transport_error(&e)
                    {
                        attempt += 1;
                        let delay = Duration::from_millis(150_u64.saturating_mul(attempt as u64));
                        tokio::time::sleep(delay).await;
                        continue;
                    }
                    if let Some(span) = span {
                        span.set_data_i64("api.retry_count", metric_i64(attempt));
                        span.set_data_i64("api.rate_limit_wait_ms", metric_i64(wait_ms));
                        span.set_status(false);
                    }
                    return Err(Self::network_error(Self::format_reqwest_error(&e)));
                }
            };

            if resp.status() != StatusCode::TOO_MANY_REQUESTS {
                if let Some(span) = span {
                    span.set_data_i64("api.retry_count", metric_i64(attempt));
                    span.set_data_i64("api.rate_limit_wait_ms", metric_i64(wait_ms));
                }
                return Ok(resp);
            }
            if attempt >= MAX_429_RETRIES {
                if let Some(span) = span {
                    span.set_data_i64("api.retry_count", metric_i64(attempt));
                    span.set_data_i64("api.rate_limit_wait_ms", metric_i64(wait_ms));
                }
                return Ok(resp);
            }

            let delay = Self::retry_delay(&resp, attempt);
            attempt += 1;
            tokio::time::sleep(delay).await;
        }
    }

    fn headers(&self) -> HeaderMap {
        let mut h = HeaderMap::new();
        if let Ok(v) = HeaderValue::from_str(&self.api_key) {
            h.insert("X-API-Key", v);
        }
        if let Ok(v) = HeaderValue::from_str(&Self::preferred_language()) {
            h.insert(ACCEPT_LANGUAGE, v);
        }
        h
    }

    fn url(&self, path: &str) -> String {
        let url = format!("{}/api{}", self.base_url, path);
        #[cfg(test)]
        crate::test_env::notify_mock_server_ready(&url);
        url
    }

    fn resource_url(&self, path_or_url: &str) -> String {
        let value = path_or_url.trim();
        let url = if value.starts_with("http://") || value.starts_with("https://") {
            value.to_string()
        } else if value.starts_with('/') {
            format!("{}{}", self.base_url, value)
        } else {
            format!("{}/{}", self.base_url, value)
        };
        #[cfg(test)]
        crate::test_env::notify_mock_server_ready(&url);
        url
    }

    fn is_same_origin(&self, url: &str) -> bool {
        let Ok(target) = Url::parse(url) else {
            return false;
        };
        let Ok(base) = Url::parse(&self.base_url) else {
            return false;
        };
        target.scheme() == base.scheme()
            && target.host_str() == base.host_str()
            && target.port_or_known_default() == base.port_or_known_default()
    }

    fn language_headers() -> HeaderMap {
        let mut h = HeaderMap::new();
        if let Ok(v) = HeaderValue::from_str(&Self::preferred_language()) {
            h.insert(ACCEPT_LANGUAGE, v);
        }
        h
    }

    fn external_resources_enabled() -> bool {
        Self::external_resources_enabled_from(
            std::env::var(KRAMLI_ALLOW_EXTERNAL_RESOURCES_ENV)
                .ok()
                .as_deref(),
        )
    }

    fn external_resources_enabled_from(raw: Option<&str>) -> bool {
        raw.and_then(|raw| match raw.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "on" | "yes" => Some(true),
            "0" | "false" | "off" | "no" => Some(false),
            _ => None,
        })
        .unwrap_or(false)
    }

    fn public_https_resource_allowed(url: &str) -> bool {
        let Ok(parsed) = Url::parse(url) else {
            return false;
        };
        Self::public_https_resource_allowed_parsed(&parsed)
    }

    fn public_https_resource_allowed_parsed(parsed: &Url) -> bool {
        if parsed.scheme() != "https" {
            return false;
        }
        Self::public_https_resource_host_allowed(parsed.host_str())
    }

    fn public_https_resource_host_allowed(host: Option<&str>) -> bool {
        let Some(host) = host else {
            return false;
        };
        Self::public_resource_host_allowed(host)
    }

    fn public_resource_host_allowed(host: &str) -> bool {
        let host = host
            .trim()
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_ascii_lowercase();
        if host.is_empty() || host == "localhost" || host.ends_with(".localhost") {
            return false;
        }
        match host.parse::<IpAddr>() {
            Ok(ip) => Self::public_resource_ip_allowed(ip),
            Err(_) => true,
        }
    }

    fn public_resource_ip_allowed(ip: IpAddr) -> bool {
        match ip {
            IpAddr::V4(addr) => {
                let [first, second, third, _] = addr.octets();
                !(addr.is_private()
                    || addr.is_loopback()
                    || addr.is_link_local()
                    || addr.is_broadcast()
                    || addr.is_documentation()
                    || addr.is_unspecified()
                    || addr.is_multicast()
                    || first == 0
                    || first >= 240
                    || (first == 100 && (64..=127).contains(&second))
                    || (first == 198 && (18..=19).contains(&second))
                    || (first == 192 && second == 0 && third == 0))
            }
            IpAddr::V6(addr) => {
                let segments = addr.segments();
                !(addr.is_loopback()
                    || addr.is_unspecified()
                    || addr.is_multicast()
                    || (segments[0] & 0xfe00) == 0xfc00
                    || (segments[0] & 0xffc0) == 0xfe80
                    || (segments[0] == 0x2001 && segments[1] == 0x0db8))
            }
        }
    }

    fn resource_request_kind(
        same_origin: bool,
        public_https_resource: bool,
        explicit_external_resources: bool,
    ) -> ResourceRequestKind {
        if same_origin {
            ResourceRequestKind::SameOrigin
        } else if public_https_resource && !explicit_external_resources {
            ResourceRequestKind::ExternalPublicHttps
        } else {
            ResourceRequestKind::External
        }
    }

    fn append_limited_bytes(out: &mut Vec<u8>, chunk: &[u8], limit: usize) -> Result<(), String> {
        if out.len().saturating_add(chunk.len()) > limit {
            return Err(format!("resource exceeds {limit} bytes"));
        }
        out.extend_from_slice(chunk);
        Ok(())
    }

    fn resource_headers(&self, kind: ResourceRequestKind) -> HeaderMap {
        match kind {
            ResourceRequestKind::SameOrigin => self.headers(),
            ResourceRequestKind::ExternalPublicHttps | ResourceRequestKind::External => {
                Self::language_headers()
            }
        }
    }

    async fn read_limited_bytes(mut resp: Response, limit: usize) -> Result<Vec<u8>, String> {
        if resp
            .content_length()
            .is_some_and(|length| length > limit as u64)
        {
            return Err(format!("resource exceeds {limit} bytes"));
        }

        let mut out = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| Self::network_error(e.to_string()))?
        {
            Self::append_limited_bytes(&mut out, &chunk, limit)?;
        }
        Ok(out)
    }

    fn request_span(&self, method: &'static str, path: &str) -> telemetry::TraceSpan {
        let span = telemetry::TraceSpan::child("http.client", "api.request");
        span.set_tag("api.method", method);
        span.set_tag("api.route", telemetry::route_template(path));
        span
    }

    fn finish_response_span(
        &self,
        span: &telemetry::TraceSpan,
        method: &'static str,
        path: &str,
        status: u16,
    ) {
        span.set_tag("api.status_class", telemetry::status_class(status));
        telemetry::record_http_call(method, path, status);
    }

    fn format_api_error_message(body: &[u8]) -> String {
        let Ok(text) = std::str::from_utf8(body) else {
            return format!("[{} bytes]", body.len());
        };

        let trimmed = text.trim();
        if trimmed.is_empty() {
            return "(empty response)".to_string();
        }

        if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
            if let Some(message) = Self::extract_json_error_message(&value) {
                return Self::truncate_error_message(&telemetry::scrub_message(&message));
            }
        }

        let collapsed = trimmed
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if !collapsed.is_empty()
            && collapsed
                .chars()
                .any(|ch| !ch.is_whitespace() && ch != '\u{200b}')
        {
            return Self::truncate_error_message(&telemetry::scrub_message(&collapsed));
        }

        format!("[{} bytes]", body.len())
    }

    fn extract_json_error_message(value: &Value) -> Option<String> {
        for key in ["error", "message", "detail", "title", "description"] {
            if let Some(message) = value
                .get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
            {
                return Some(message.to_string());
            }
        }

        if let Some(errors) = value.get("errors").and_then(Value::as_array) {
            let parts = errors
                .iter()
                .filter_map(|entry| match entry {
                    Value::String(text) => Some(text.trim().to_string()),
                    Value::Object(obj) => obj
                        .get("message")
                        .or_else(|| obj.get("error"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|text| !text.is_empty())
                        .map(str::to_string),
                    _ => None,
                })
                .filter(|text| !text.is_empty())
                .collect::<Vec<_>>();
            if !parts.is_empty() {
                return Some(parts.join("; "));
            }
        }

        None
    }

    fn truncate_error_message(message: &str) -> String {
        if message.chars().count() <= MAX_ERROR_MESSAGE_CHARS {
            message.to_string()
        } else {
            let truncated: String = message.chars().take(MAX_ERROR_MESSAGE_CHARS).collect();
            format!("{truncated}…")
        }
    }

    fn retry_after_seconds(headers: &HeaderMap) -> Option<u64> {
        headers
            .get(RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|raw| raw.trim().parse::<u64>().ok())
    }

    /// Build the localized API error text and record its structured form for
    /// `--json` error output.
    fn api_error(status: StatusCode, headers: &HeaderMap, body: &[u8]) -> String {
        let server_message = Self::format_api_error_message(body);
        let rendered = tr_args(
            "api-error",
            &[
                ("status", status.as_u16().to_string()),
                ("message", server_message.clone()),
            ],
        );
        let code = serde_json::from_slice::<Value>(body)
            .ok()
            .and_then(|value| {
                value
                    .get("code")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|code| !code.is_empty() && code.len() <= 64)
                    .map(str::to_string)
            })
            .unwrap_or_else(|| error_report::code_for_status(status.as_u16()).to_string());
        error_report::record(ErrorInfo {
            code,
            status: Some(status.as_u16()),
            retry_after_seconds: Self::retry_after_seconds(headers),
            server_message: Some(server_message),
            rendered: rendered.clone(),
            payload: serde_json::from_slice::<Value>(body).ok(),
        });
        rendered
    }

    fn network_error(error: String) -> String {
        error_report::network_error(error)
    }

    async fn handle<T: DeserializeOwned>(
        resp: Response,
        span: Option<&telemetry::TraceSpan>,
    ) -> Result<T, String> {
        let status = resp.status();
        if status.is_success() {
            let text = resp.text().await.map_err(|e| e.to_string())?;
            if let Some(span) = span {
                span.set_data_i64("api.response_bytes", metric_i64(text.len()));
            }
            serde_json::from_str::<T>(&text).map_err(|e| {
                tr_args(
                    "api-parse-response-error",
                    &[
                        ("error", e.to_string()),
                        ("body", format!("[{} bytes]", text.len())),
                    ],
                )
            })
        } else {
            let headers = resp.headers().clone();
            let text = resp.text().await.unwrap_or_default();
            if let Some(span) = span {
                span.set_data_i64("api.response_bytes", metric_i64(text.len()));
            }
            Err(Self::api_error(status, &headers, text.as_bytes()))
        }
    }

    /// Fetch all lists and resolve folder names, which `/lists` does not include.
    ///
    /// A failing folder lookup is not fatal: lists then keep only their folder id.
    pub(crate) async fn lists_with_folder_names(&self) -> Result<Vec<ShoppingList>, String> {
        let mut lists: Vec<ShoppingList> = self.get("/lists").await?;
        let needs_names = lists.iter().any(|list| {
            list.folder_id.is_some()
                && list
                    .folder_name
                    .as_deref()
                    .is_none_or(|name| name.trim().is_empty())
        });
        if needs_names {
            if let Ok(folders) = self.get::<Vec<Folder>>("/folders").await {
                fill_folder_names(&mut lists, &folders);
            }
        }
        Ok(lists)
    }

    /// Send an authenticated GET request and deserialize the JSON response.
    pub(crate) async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T, String> {
        let span = self.request_span("GET", path);
        let url = self.url(path);
        let headers = self.headers();
        let resp = match self
            .send_with_retry(
                || self.client.get(&url).headers(headers.clone()),
                Some(&span),
            )
            .await
        {
            Ok(resp) => resp,
            Err(error) => {
                span.set_status(false);
                span.finish();
                return Err(error);
            }
        };
        self.finish_response_span(&span, "GET", path, resp.status().as_u16());
        let result = Self::handle(resp, Some(&span)).await;
        span.set_status(result.is_ok());
        span.finish();
        result
    }

    /// Send an authenticated GET request with query parameters.
    pub(crate) async fn get_query<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<T, String> {
        let span = self.request_span("GET", path);
        span.set_data_i64("api.query_count", metric_i64(query.len()));
        let url = self.url(path);
        let headers = self.headers();
        let params: Vec<(String, String)> = query
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect();
        let resp = self
            .send_with_retry(
                || {
                    self.client
                        .get(&url)
                        .headers(headers.clone())
                        .query(&params)
                },
                Some(&span),
            )
            .await;
        let resp = match resp {
            Ok(resp) => resp,
            Err(error) => {
                span.set_status(false);
                span.finish();
                return Err(error);
            }
        };
        self.finish_response_span(&span, "GET", path, resp.status().as_u16());
        let result = Self::handle(resp, Some(&span)).await;
        span.set_status(result.is_ok());
        span.finish();
        result
    }

    /// Fetch metadata for a validated internal Kramli URL.
    pub(crate) async fn get_internal_link_preview<T: DeserializeOwned>(
        &self,
        url: &str,
    ) -> Result<T, String> {
        self.get_query("/internal-links/preview", &[("url", url)])
            .await
    }

    /// Fetch invite metadata without accepting the invite.
    pub(crate) async fn get_invite_link<T: DeserializeOwned>(
        &self,
        token: &str,
    ) -> Result<T, String> {
        self.get(&format!("/invite-links/{token}")).await
    }

    /// Accept an invite after the caller has obtained explicit confirmation.
    pub(crate) async fn accept_invite_link<T: DeserializeOwned>(
        &self,
        token: &str,
    ) -> Result<T, String> {
        self.post(
            &format!("/invite-links/{token}/accept"),
            &Value::Object(serde_json::Map::new()),
        )
        .await
    }

    /// Send an authenticated POST request with a JSON body.
    pub(crate) async fn post<B: Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T, String> {
        let span = self.request_span("POST", path);
        let url = self.url(path);
        let headers = self.headers();
        let payload: Value = serde_json::to_value(body).map_err(|e| e.to_string())?;
        span.set_data_i64("api.request_bytes", metric_i64(payload.to_string().len()));
        let resp = self
            .send_with_retry(
                || {
                    self.client
                        .post(&url)
                        .headers(headers.clone())
                        .timeout(Duration::from_secs(300))
                        .json(&payload)
                },
                Some(&span),
            )
            .await;
        let resp = match resp {
            Ok(resp) => resp,
            Err(error) => {
                span.set_status(false);
                span.finish();
                return Err(error);
            }
        };
        self.finish_response_span(&span, "POST", path, resp.status().as_u16());
        let result = Self::handle(resp, Some(&span)).await;
        span.set_status(result.is_ok());
        span.finish();
        result
    }

    /// Send an authenticated multipart upload and deserialize its JSON response.
    pub(crate) async fn post_multipart<T: DeserializeOwned>(
        &self,
        path: &str,
        file_name: &str,
        mime_type: &str,
        bytes: Vec<u8>,
        fields: &[(String, String)],
    ) -> Result<T, String> {
        let span = self.request_span("POST", path);
        span.set_tag("api.upload", "image");
        span.set_data_i64("api.request_bytes", metric_i64(bytes.len()));
        let url = self.url(path);
        let headers = self.headers();
        let file_name = file_name.to_string();
        let mime_type = mime_type.to_string();
        let resp = self
            .send_with_retry(
                || {
                    let mut form = reqwest::multipart::Form::new().part(
                        "file",
                        reqwest::multipart::Part::bytes(bytes.clone())
                            .file_name(file_name.clone())
                            .mime_str(&mime_type)
                            .expect("validated image MIME type"),
                    );
                    for (name, value) in fields {
                        form = form.text(name.clone(), value.clone());
                    }
                    self.client
                        .post(&url)
                        .headers(headers.clone())
                        .timeout(Duration::from_secs(300))
                        .multipart(form)
                },
                Some(&span),
            )
            .await;
        let resp = match resp {
            Ok(resp) => resp,
            Err(error) => {
                span.set_status(false);
                span.finish();
                return Err(error);
            }
        };
        self.finish_response_span(&span, "POST", path, resp.status().as_u16());
        let result = Self::handle(resp, Some(&span)).await;
        span.set_status(result.is_ok());
        span.finish();
        result
    }

    /// PUT a note and retain its structured conflict response with the result.
    pub(crate) async fn put_note<B: Serialize>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<Value, (String, Option<Value>)> {
        let span = self.request_span("PUT", path);
        let url = self.url(path);
        let headers = self.headers();
        let payload = serde_json::to_value(body).map_err(|error| (error.to_string(), None))?;
        let response = self
            .send_with_retry(
                || {
                    self.client
                        .put(&url)
                        .headers(headers.clone())
                        .json(&payload)
                },
                Some(&span),
            )
            .await;
        let response = match response {
            Ok(response) => response,
            Err(error) => {
                span.set_status(false);
                span.finish();
                return Err((error, None));
            }
        };
        let status = response.status();
        self.finish_response_span(&span, "PUT", path, status.as_u16());
        let headers = response.headers().clone();
        let text = response.text().await.unwrap_or_default();
        let result = if status.is_success() {
            serde_json::from_str(&text).map_err(|error| {
                (
                    tr_args(
                        "api-parse-response-error",
                        &[
                            ("error", error.to_string()),
                            ("body", format!("[{} bytes]", text.len())),
                        ],
                    ),
                    None,
                )
            })
        } else {
            let payload = serde_json::from_str(&text).ok();
            Err((Self::api_error(status, &headers, text.as_bytes()), payload))
        };
        span.set_status(result.is_ok());
        span.finish();
        result
    }

    /// Send an authenticated PUT request with a JSON body.
    pub(crate) async fn put<B: Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T, String> {
        let span = self.request_span("PUT", path);
        let url = self.url(path);
        let headers = self.headers();
        let payload: Value = serde_json::to_value(body).map_err(|e| e.to_string())?;
        span.set_data_i64("api.request_bytes", metric_i64(payload.to_string().len()));
        let resp = self
            .send_with_retry(
                || {
                    self.client
                        .put(&url)
                        .headers(headers.clone())
                        .json(&payload)
                },
                Some(&span),
            )
            .await;
        let resp = match resp {
            Ok(resp) => resp,
            Err(error) => {
                span.set_status(false);
                span.finish();
                return Err(error);
            }
        };
        self.finish_response_span(&span, "PUT", path, resp.status().as_u16());
        let result = Self::handle(resp, Some(&span)).await;
        span.set_status(result.is_ok());
        span.finish();
        result
    }

    /// PATCH an item schedule and retain its structured conflict response.
    pub(crate) async fn patch_item_schedule<B: Serialize>(
        &self,
        item_id: i64,
        body: &B,
    ) -> Result<Value, (String, Option<Value>)> {
        let path = format!("/items/{item_id}/schedule");
        let span = self.request_span("PATCH", &path);
        let url = self.url(&path);
        let headers = self.headers();
        let payload = serde_json::to_value(body).map_err(|error| (error.to_string(), None))?;
        span.set_data_i64("api.request_bytes", metric_i64(payload.to_string().len()));
        let response = self
            .send_with_retry_policy(
                || {
                    self.client
                        .patch(&url)
                        .headers(headers.clone())
                        .json(&payload)
                },
                Some(&span),
                payload.get("series_scope").and_then(Value::as_str) != Some("one"),
            )
            .await;
        let response = match response {
            Ok(response) => response,
            Err(error) => {
                span.set_status(false);
                span.finish();
                return Err((error, None));
            }
        };
        let status = response.status();
        self.finish_response_span(&span, "PATCH", &path, status.as_u16());
        let headers = response.headers().clone();
        let text = response.text().await.unwrap_or_default();
        let result = if status.is_success() {
            serde_json::from_str(&text).map_err(|error| {
                (
                    tr_args(
                        "api-parse-response-error",
                        &[
                            ("error", error.to_string()),
                            ("body", format!("[{} bytes]", text.len())),
                        ],
                    ),
                    None,
                )
            })
        } else {
            let payload = serde_json::from_str(&text).ok();
            Err((Self::api_error(status, &headers, text.as_bytes()), payload))
        };
        span.set_status(result.is_ok());
        span.finish();
        result
    }

    /// Send an authenticated PATCH request with a JSON body.
    pub(crate) async fn patch_json<B: Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T, String> {
        let span = self.request_span("PATCH", path);
        let url = self.url(path);
        let headers = self.headers();
        let payload: Value = serde_json::to_value(body).map_err(|e| e.to_string())?;
        span.set_data_i64("api.request_bytes", metric_i64(payload.to_string().len()));
        let resp = self
            .send_with_retry(
                || {
                    self.client
                        .patch(&url)
                        .headers(headers.clone())
                        .json(&payload)
                },
                Some(&span),
            )
            .await;
        let resp = match resp {
            Ok(resp) => resp,
            Err(error) => {
                span.set_status(false);
                span.finish();
                return Err(error);
            }
        };
        self.finish_response_span(&span, "PATCH", path, resp.status().as_u16());
        let result = Self::handle(resp, Some(&span)).await;
        span.set_status(result.is_ok());
        span.finish();
        result
    }

    /// Send an authenticated DELETE request and deserialize the JSON response.
    pub(crate) async fn delete<T: DeserializeOwned>(&self, path: &str) -> Result<T, String> {
        let span = self.request_span("DELETE", path);
        let url = self.url(path);
        let headers = self.headers();
        let resp = match self
            .send_with_retry(
                || self.client.delete(&url).headers(headers.clone()),
                Some(&span),
            )
            .await
        {
            Ok(resp) => resp,
            Err(error) => {
                span.set_status(false);
                span.finish();
                return Err(error);
            }
        };
        self.finish_response_span(&span, "DELETE", path, resp.status().as_u16());
        let result = Self::handle(resp, Some(&span)).await;
        span.set_status(result.is_ok());
        span.finish();
        result
    }

    /// Send an authenticated DELETE request that may return an empty success body.
    pub(crate) async fn delete_ok(&self, path: &str) -> Result<bool, String> {
        let span = self.request_span("DELETE", path);
        let url = self.url(path);
        let headers = self.headers();
        let resp = match self
            .send_with_retry(
                || self.client.delete(&url).headers(headers.clone()),
                Some(&span),
            )
            .await
        {
            Ok(resp) => resp,
            Err(error) => {
                span.set_status(false);
                span.finish();
                return Err(error);
            }
        };
        let status = resp.status();
        self.finish_response_span(&span, "DELETE", path, status.as_u16());
        if status == StatusCode::NO_CONTENT || status.is_success() {
            span.set_status(true);
            span.finish();
            Ok(true)
        } else {
            let headers = resp.headers().clone();
            let text = resp.text().await.unwrap_or_default();
            span.set_data_i64("api.response_bytes", metric_i64(text.len()));
            span.set_status(false);
            span.finish();
            Err(Self::api_error(status, &headers, text.as_bytes()))
        }
    }

    /// Fetch a same-origin or explicitly allowed public resource as bytes.
    pub(crate) async fn get_bytes(&self, path_or_url: &str) -> Result<Vec<u8>, String> {
        let url = self.resource_url(path_or_url);
        let span = telemetry::TraceSpan::child("http.client", "api.resource");
        span.set_tag("api.method", "GET");
        span.set_tag("api.route", "resource");
        let same_origin = self.is_same_origin(&url);
        let explicit_external_resources = Self::external_resources_enabled();
        let public_https_resource = Self::public_https_resource_allowed(&url);
        if !same_origin && !explicit_external_resources && !public_https_resource {
            span.set_tag("operation", "external_resource_blocked");
            span.set_status(false);
            span.finish();
            return Err(
                "external resource is not a public HTTPS URL; set KRAMLI_ALLOW_EXTERNAL_RESOURCES=1 to allow it"
                    .to_string(),
            );
        }
        let request_kind = Self::resource_request_kind(
            same_origin,
            public_https_resource,
            explicit_external_resources,
        );
        span.set_tag("operation", request_kind.operation_tag());
        let headers = self.resource_headers(request_kind);

        let resp = match self
            .send_with_retry(
                || self.client.get(&url).headers(headers.clone()),
                Some(&span),
            )
            .await
        {
            Ok(resp) => resp,
            Err(error) => {
                span.set_status(false);
                span.finish();
                return Err(error);
            }
        };

        let status = resp.status();
        self.finish_response_span(&span, "GET", "resource", status.as_u16());
        if status.is_success() {
            let result = Self::read_limited_bytes(resp, MAX_RESOURCE_BYTES).await;
            if let Ok(bytes) = &result {
                span.set_data_i64("api.response_bytes", metric_i64(bytes.len()));
            }
            span.set_status(result.is_ok());
            span.finish();
            return result;
        }

        let headers = resp.headers().clone();
        let bytes = Self::read_limited_bytes(resp, MAX_RESOURCE_BYTES)
            .await
            .unwrap_or_default();
        span.set_data_i64("api.response_bytes", metric_i64(bytes.len()));
        span.set_status(false);
        span.finish();
        Err(Self::api_error(status, &headers, &bytes))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use reqwest::Client;
    use reqwest::Response;

    use super::Url;
    use serde_json::{json, Value};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::{
        ApiClient, ResourceRequestKind, DEFAULT_RATE_LIMIT_MS, KRAMLI_RATE_LIMIT_MS_ENV,
        MAX_RESOURCE_BYTES, MAX_SAME_ORIGIN_REDIRECTS,
    };
    use crate::config::Config;

    struct TestResponse {
        status: u16,
        headers: Vec<(&'static str, &'static str)>,
        body: Vec<u8>,
    }

    impl TestResponse {
        fn json(value: Value) -> Self {
            Self {
                status: 200,
                headers: vec![("Content-Type", "application/json")],
                body: value.to_string().into_bytes(),
            }
        }

        fn status(status: u16, body: impl Into<Vec<u8>>) -> Self {
            Self {
                status,
                headers: Vec::new(),
                body: body.into(),
            }
        }

        fn bytes(body: impl Into<Vec<u8>>) -> Self {
            Self {
                status: 200,
                headers: Vec::new(),
                body: body.into(),
            }
        }
    }

    async fn api_with_responses(
        responses: Vec<TestResponse>,
    ) -> (ApiClient, tokio::task::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test server");
        let addr = listener.local_addr().expect("test server address");
        let base_url = format!("http://{addr}");
        let ready = (!responses.is_empty())
            .then(|| crate::test_env::register_mock_server(base_url.clone()));
        let handle = tokio::spawn(async move {
            if let Some(ready) = ready {
                let _ = ready.await;
            }
            let mut requests = Vec::new();
            for response in responses {
                let (mut stream, _) =
                    tokio::time::timeout(Duration::from_secs(5), listener.accept())
                        .await
                        .expect("test server accept timed out")
                        .expect("accept request");
                let mut buf = vec![0_u8; 8192];
                let n = stream.read(&mut buf).await.expect("read request");
                let request = String::from_utf8_lossy(&buf[..n]).to_string();
                requests.push(request.lines().next().unwrap_or_default().to_string());

                let reason = "OK";
                let mut header = format!(
                    "HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: close\r\n",
                    response.status,
                    reason,
                    response.body.len()
                );
                for (name, value) in response.headers {
                    header.push_str(name);
                    header.push_str(": ");
                    header.push_str(value);
                    header.push_str("\r\n");
                }
                header.push_str("\r\n");
                let _ = stream.write_all(header.as_bytes()).await;
                let _ = stream.write_all(&response.body).await;
            }
            requests
        });
        (test_client(&base_url), handle)
    }

    #[kramli_test_macros::test]
    fn allows_https() {
        assert!(ApiClient::ensure_secure_base_url("https://kramli.de").is_ok());
        assert!(ApiClient::ensure_secure_base_url("https://self-hosted.example.com").is_ok());
    }

    #[kramli_test_macros::test]
    fn allows_http_loopback() {
        assert!(ApiClient::ensure_secure_base_url("http://localhost:8000").is_ok());
        assert!(ApiClient::ensure_secure_base_url("http://127.0.0.1:5000").is_ok());
        assert!(ApiClient::ensure_secure_base_url("http://[::1]:8000").is_ok());
        assert!(ApiClient::ensure_secure_base_url("http://api.localhost").is_ok());
    }

    #[kramli_test_macros::test]
    fn rejects_http_remote() {
        assert!(ApiClient::ensure_secure_base_url("http://kramli.de").is_err());
        assert!(ApiClient::ensure_secure_base_url("http://192.0.2.10:8080").is_err());
        // userinfo must not be mistaken for a loopback host
        assert!(ApiClient::ensure_secure_base_url("http://localhost@evil.example.com").is_err());
        assert!(ApiClient::ensure_secure_base_url("http://127.evil.com").is_err());
        assert!(ApiClient::ensure_secure_base_url("http://127.0.0.1.evil.example").is_err());
    }

    fn test_client(base_url: &str) -> ApiClient {
        ApiClient {
            client: Client::new(),
            base_url: base_url.to_string(),
            api_key: "kramli_test".to_string(),
            min_request_interval: Duration::from_millis(0),
        }
    }

    #[kramli_test_macros::test]
    fn resource_url_uses_base_for_relative_paths() {
        let client = test_client("https://kramli.de");
        assert_eq!(
            client.resource_url("/uploads/file.jpg"),
            "https://kramli.de/uploads/file.jpg"
        );
        assert_eq!(
            client.resource_url("uploads/file.jpg"),
            "https://kramli.de/uploads/file.jpg"
        );
    }

    #[kramli_test_macros::test]
    fn same_origin_detection_rejects_external_hosts() {
        let client = test_client("https://kramli.de");
        assert!(client.is_same_origin("https://kramli.de/uploads/file.jpg"));
        assert!(!client.is_same_origin("https://example.com/file.jpg"));
    }

    #[kramli_test_macros::test]
    fn external_resources_are_opt_in() {
        assert!(!ApiClient::external_resources_enabled_from(None));
        assert!(!ApiClient::external_resources_enabled_from(Some("invalid")));
        assert!(!ApiClient::external_resources_enabled_from(Some("0")));
        assert!(ApiClient::external_resources_enabled_from(Some("true")));
    }

    #[kramli_test_macros::test]
    fn public_https_resources_are_allowed_by_default() {
        assert!(ApiClient::public_https_resource_allowed(
            "https://cdn.example.com/avatar.png"
        ));
        assert!(ApiClient::public_https_resource_allowed(
            "https://93.184.216.34/avatar.png"
        ));
    }

    #[kramli_test_macros::test]
    fn unsafe_external_resources_are_not_allowed_by_default() {
        assert!(!ApiClient::public_https_resource_allowed(
            "http://cdn.example.com/avatar.png"
        ));
        assert!(!ApiClient::public_https_resource_allowed(
            "https://localhost/avatar.png"
        ));
        assert!(!ApiClient::public_https_resource_allowed(
            "https://api.localhost/avatar.png"
        ));
        assert!(!ApiClient::public_https_resource_allowed(
            "https://127.0.0.1/avatar.png"
        ));
        assert!(!ApiClient::public_https_resource_allowed(
            "https://10.0.0.5/avatar.png"
        ));
        assert!(!ApiClient::public_https_resource_allowed(
            "https://[::1]/avatar.png"
        ));
        assert!(!ApiClient::public_https_resource_allowed(
            "https://[fd00::1]/avatar.png"
        ));
    }

    #[kramli_test_macros::test]
    fn api_error_message_extracts_common_json_fields() {
        assert_eq!(
            ApiClient::format_api_error_message(br#"{"error":"List not found"}"#),
            "List not found"
        );
        assert_eq!(
            ApiClient::format_api_error_message(br#"{"message":"Forbidden"}"#),
            "Forbidden"
        );
        assert_eq!(
            ApiClient::format_api_error_message(br#"{"detail":"Invalid token"}"#),
            "Invalid token"
        );
    }

    #[kramli_test_macros::test]
    fn api_error_message_extracts_validation_errors() {
        assert_eq!(
            ApiClient::format_api_error_message(
                br#"{"errors":[{"message":"name is required"},{"message":"icon is invalid"}]}"#
            ),
            "name is required; icon is invalid"
        );
    }

    #[kramli_test_macros::test]
    fn api_error_message_uses_plain_text_fallback() {
        assert_eq!(
            ApiClient::format_api_error_message(b"Service unavailable"),
            "Service unavailable"
        );
    }

    #[kramli_test_macros::test]
    fn api_error_message_scrubs_sensitive_values() {
        let scrubbed =
            ApiClient::format_api_error_message(b"Invalid API key: kramli_secretvalue rejected");
        assert!(scrubbed.contains("kramli_[REDACTED]"));
        assert!(!scrubbed.contains("kramli_secretvalue"));
    }

    #[kramli_test_macros::test]
    fn api_error_message_reports_empty_response() {
        assert_eq!(
            ApiClient::format_api_error_message(b"  \n  "),
            "(empty response)"
        );
    }

    #[kramli_test_macros::test]
    fn api_error_message_reports_non_utf8_as_byte_count() {
        assert_eq!(
            ApiClient::format_api_error_message(&[0xff, 0xfe]),
            "[2 bytes]"
        );
    }

    #[kramli_test_macros::test]
    fn private_resource_and_header_helpers_cover_edge_branches() {
        let client = test_client("https://kramli.de:8443");

        assert_eq!(
            client.resource_url("https://cdn.example.com/a.png"),
            "https://cdn.example.com/a.png"
        );
        assert!(!client.is_same_origin("not a url"));
        assert!(!test_client("not a base").is_same_origin("https://kramli.de/a.png"));
        assert!(client.headers().contains_key("X-API-Key"));
        assert!(ApiClient::language_headers().contains_key(reqwest::header::ACCEPT_LANGUAGE));
    }

    #[kramli_test_macros::test]
    fn public_resource_host_filter_covers_private_ranges() {
        assert!(!ApiClient::public_resource_host_allowed(""));
        assert!(!ApiClient::public_resource_host_allowed("0.1.2.3"));
        assert!(!ApiClient::public_resource_host_allowed("100.64.0.1"));
        assert!(!ApiClient::public_resource_host_allowed("198.18.0.1"));
        assert!(!ApiClient::public_resource_host_allowed("192.0.0.1"));
        assert!(!ApiClient::public_resource_host_allowed("240.0.0.1"));
        assert!(!ApiClient::public_resource_host_allowed("ff02::1"));
        assert!(!ApiClient::public_resource_host_allowed("fe80::1"));
        assert!(!ApiClient::public_resource_host_allowed("2001:db8::1"));
        assert!(ApiClient::public_resource_host_allowed("example.com"));
        assert!(!ApiClient::public_https_resource_allowed("not a url"));
    }

    #[kramli_test_macros::test]
    fn resource_request_kind_helpers_cover_headers_and_tags() {
        let client = test_client("https://kramli.de:8443");

        assert_eq!(
            ApiClient::resource_request_kind(true, false, false),
            ResourceRequestKind::SameOrigin
        );
        assert_eq!(
            ResourceRequestKind::SameOrigin.operation_tag(),
            "same_origin"
        );
        assert!(client
            .resource_headers(ResourceRequestKind::SameOrigin)
            .contains_key("X-API-Key"));
        assert_eq!(
            ApiClient::resource_request_kind(false, true, false),
            ResourceRequestKind::ExternalPublicHttps
        );
        assert_eq!(
            ResourceRequestKind::ExternalPublicHttps.operation_tag(),
            "external_public_https_resource"
        );
        assert!(client
            .resource_headers(ResourceRequestKind::ExternalPublicHttps)
            .contains_key(reqwest::header::ACCEPT_LANGUAGE));
        assert_eq!(
            ApiClient::resource_request_kind(false, true, true),
            ResourceRequestKind::External
        );
        assert_eq!(
            ResourceRequestKind::External.operation_tag(),
            "external_resource"
        );
        assert!(client
            .resource_headers(ResourceRequestKind::External)
            .contains_key(reqwest::header::ACCEPT_LANGUAGE));
    }

    #[kramli_test_macros::test]
    fn append_limited_bytes_covers_success_and_overflow() {
        let mut out = vec![1, 2];
        ApiClient::append_limited_bytes(&mut out, &[3, 4], 4).unwrap();
        assert_eq!(out, vec![1, 2, 3, 4]);
        assert!(ApiClient::append_limited_bytes(&mut out, &[5], 4).is_err());
    }

    #[kramli_test_macros::test]
    fn error_extraction_and_truncation_cover_fallbacks() {
        assert_eq!(
            ApiClient::format_api_error_message(br#"{"title":"Nope"}"#),
            "Nope"
        );
        assert_eq!(
            ApiClient::format_api_error_message(br#"{"description":"Nope again"}"#),
            "Nope again"
        );
        assert_eq!(
            ApiClient::format_api_error_message(br#"{"errors":["first",{"error":"second"},3]}"#),
            "first; second"
        );
        assert_eq!(
            ApiClient::format_api_error_message(br#"{"unknown":true}"#),
            "{\"unknown\":true}"
        );
        assert_eq!(
            ApiClient::extract_json_error_message(&json!({"errors": [3]})),
            None
        );
        assert!(ApiClient::truncate_error_message(&"x".repeat(600)).ends_with('…'));
    }

    #[kramli_test_macros::tokio_test]
    async fn api_request_helpers_cover_success_and_error_paths() {
        let (api, server) = api_with_responses(vec![
            TestResponse::json(json!({"ok": true})),
            TestResponse::json(json!({"query": true})),
            TestResponse::json(json!({"posted": true})),
            TestResponse::json(json!({"put": true})),
            TestResponse::json(json!({"patched": true})),
            TestResponse::json(json!({"deleted": true})),
            TestResponse::status(204, Vec::new()),
            TestResponse::status(400, br#"{"error":"bad delete"}"#.to_vec()),
            TestResponse::status(500, b"server down".to_vec()),
        ])
        .await;

        let got: Value = api.get("/ok").await.unwrap();
        assert!(got["ok"].as_bool().unwrap_or(false));
        let queried: Value = api.get_query("/search", &[("q", "milk")]).await.unwrap();
        assert!(queried["query"].as_bool().unwrap_or(false));
        let posted: Value = api.post("/items", &json!({"text": "Milk"})).await.unwrap();
        assert!(posted["posted"].as_bool().unwrap_or(false));
        let put: Value = api.put("/items/1", &json!({"text": "Eggs"})).await.unwrap();
        assert!(put["put"].as_bool().unwrap_or(false));
        let patched: Value = api.patch_json("/items/1/done", &json!({})).await.unwrap();
        assert!(patched["patched"].as_bool().unwrap_or(false));
        let deleted: Value = api.delete("/items/1").await.unwrap();
        assert!(deleted["deleted"].as_bool().unwrap_or(false));
        assert!(api.delete_ok("/items/1").await.unwrap());
        assert!(api.delete_ok("/items/2").await.is_err());
        assert!(api.get::<Value>("/fail").await.is_err());

        let requests = server.await.expect("server finished");
        assert_eq!(requests[0], "GET /api/ok HTTP/1.1");
        assert!(requests[1].starts_with("GET /api/search?"));
        assert_eq!(requests[2], "POST /api/items HTTP/1.1");
        assert_eq!(requests[3], "PUT /api/items/1 HTTP/1.1");
        assert_eq!(requests[4], "PATCH /api/items/1/done HTTP/1.1");
        assert_eq!(requests[5], "DELETE /api/items/1 HTTP/1.1");
        assert_eq!(requests[6], "DELETE /api/items/1 HTTP/1.1");
        assert_eq!(requests[7], "DELETE /api/items/2 HTTP/1.1");
        assert_eq!(requests[8], "GET /api/fail HTTP/1.1");
    }

    #[kramli_test_macros::tokio_test]
    async fn resource_fetching_covers_same_public_external_and_error_paths() {
        let (api, server) = api_with_responses(vec![
            TestResponse::bytes(b"same".to_vec()),
            TestResponse::bytes(b"public".to_vec()),
            TestResponse::status(200, vec![b'x'; MAX_RESOURCE_BYTES + 1]),
            TestResponse::status(404, b"missing".to_vec()),
        ])
        .await;
        let base_url = api.base_url_for_tests().to_string();

        assert_eq!(api.get_bytes("/asset.png").await.unwrap(), b"same".to_vec());
        assert_eq!(
            api.get_bytes(&format!("{base_url}/external.png"))
                .await
                .unwrap(),
            b"public".to_vec()
        );
        assert!(api.get_bytes("/too-large.png").await.is_err());
        assert!(api
            .get_bytes("http://example.com/insecure.png")
            .await
            .is_err());
        assert!(api.get_bytes("/missing.png").await.is_err());

        let requests = server.await.expect("server finished");
        assert_eq!(requests[0], "GET /asset.png HTTP/1.1");
        assert_eq!(requests[1], "GET /external.png HTTP/1.1");
        assert_eq!(requests[2], "GET /too-large.png HTTP/1.1");
        assert_eq!(requests[3], "GET /missing.png HTTP/1.1");
    }

    #[kramli_test_macros::tokio_test]
    async fn api_retries_on_rate_limit_then_succeeds() {
        let (api, server) = api_with_responses(vec![
            TestResponse {
                status: 429,
                headers: vec![("Retry-After", "1")],
                body: Vec::new(),
            },
            TestResponse::json(json!({"ok": true})),
        ])
        .await;

        let got: Value = api.get("/ok").await.unwrap();
        assert!(got["ok"].as_bool().unwrap_or(false));

        let requests = server.await.expect("server finished");
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0], "GET /api/ok HTTP/1.1");
        assert_eq!(requests[1], "GET /api/ok HTTP/1.1");
    }

    #[kramli_test_macros::tokio_test]
    async fn api_rate_limit_interval_waits_between_requests() {
        let (api, server) = api_with_responses(vec![
            TestResponse::json(json!({"first": true})),
            TestResponse::json(json!({"second": true})),
        ])
        .await;
        let mut api = api;
        api.min_request_interval = Duration::from_millis(40);

        let started = std::time::Instant::now();
        let _: Value = api.get("/first").await.unwrap();
        let _: Value = api.get("/second").await.unwrap();
        assert!(started.elapsed() >= Duration::from_millis(35));

        let requests = server.await.expect("server finished");
        assert_eq!(requests.len(), 2);
    }

    #[kramli_test_macros::tokio_test]
    async fn api_get_rejects_non_json_success_body() {
        let (api, server) =
            api_with_responses(vec![TestResponse::status(200, b"plain text")]).await;
        assert!(api.get::<Value>("/broken").await.is_err());
        let requests = server.await.expect("server finished");
        assert_eq!(requests[0], "GET /api/broken HTTP/1.1");
    }

    #[kramli_test_macros::tokio_test]
    async fn api_get_reports_network_errors() {
        let api = test_client("http://127.0.0.1:1");
        assert!(api.get::<Value>("/missing").await.is_err());
    }

    #[kramli_test_macros::tokio_test]
    async fn api_post_multipart_reports_network_errors() {
        let api = test_client("http://127.0.0.1:1");
        let result: Result<Value, String> = api
            .post_multipart(
                "/items/1/attachments",
                "photo.png",
                "image/png",
                vec![1, 2, 3],
                &[],
            )
            .await;
        assert!(result.is_err());
    }

    #[kramli_test_macros::tokio_test]
    async fn api_returns_rate_limited_response_after_max_retries() {
        let responses = (0..4)
            .map(|_| TestResponse {
                status: 429,
                headers: Vec::new(),
                body: Vec::new(),
            })
            .collect();
        let (api, server) = api_with_responses(responses).await;
        assert!(api.get::<Value>("/limited").await.is_err());
        let requests = server.await.expect("server finished");
        assert_eq!(requests.len(), 4);
    }

    #[kramli_test_macros::tokio_test]
    async fn api_errors_record_status_server_code_and_retry_after_for_json_output() {
        let (api, server) = api_with_responses(vec![
            TestResponse::status(404, br#"{"error":"Liste nicht gefunden"}"#.to_vec()),
            TestResponse {
                status: 503,
                headers: vec![("Retry-After", "7")],
                body: br#"{"error":"down","code":"maintenance"}"#.to_vec(),
            },
            TestResponse::status(409, br#"{"error":"conflict"}"#.to_vec()),
        ])
        .await;

        crate::error_report::clear();
        let message = api.get::<Value>("/lists/9").await.unwrap_err();
        let json = crate::error_report::json_error(&message);
        assert_eq!(json["ok"], Value::Bool(false));
        assert_eq!(json["error"]["code"], "not_found");
        assert_eq!(json["error"]["status"], 404);
        assert_eq!(json["error"]["server_message"], "Liste nicht gefunden");
        assert!(json["error"]["retry_after_seconds"].is_null());

        let message = api.get::<Value>("/lists/9").await.unwrap_err();
        let json = crate::error_report::json_error(&message);
        assert_eq!(json["error"]["code"], "maintenance");
        assert_eq!(json["error"]["status"], 503);
        assert_eq!(json["error"]["retry_after_seconds"], 7);

        let message = api.delete_ok("/items/1").await.unwrap_err();
        let json = crate::error_report::json_error(&message);
        assert_eq!(json["error"]["code"], "conflict");
        assert_eq!(json["error"]["status"], 409);
        server.await.expect("server finished");
    }

    #[kramli_test_macros::tokio_test]
    async fn put_note_preserves_success_conflict_and_invalid_response_contracts() {
        let (api, server) = api_with_responses(vec![
            TestResponse::json(json!({"id": 1, "note_version": 2, "note_delta": "[]"})),
            TestResponse::status(
                409,
                br#"{"error":"conflict","note_version":3,"note_delta":"[]"}"#.to_vec(),
            ),
            TestResponse::bytes(b"not json".to_vec()),
            TestResponse::status(500, b"unavailable".to_vec()),
        ])
        .await;
        let updated = api
            .put_note("/lists/1", &json!({"note_delta": "[]"}))
            .await
            .unwrap();
        assert_eq!(updated["note_version"], 2);
        let (_, conflict) = api.put_note("/lists/1", &json!({})).await.unwrap_err();
        assert_eq!(conflict.unwrap()["note_version"], 3);
        assert!(api.put_note("/lists/1", &json!({})).await.is_err());
        let (_, conflict) = api.put_note("/lists/1", &json!({})).await.unwrap_err();
        assert!(conflict.is_none());
        server.await.expect("server finished");
        let offline = test_client("http://127.0.0.1:1");
        let (_, conflict) = offline.put_note("/lists/1", &json!({})).await.unwrap_err();
        assert!(conflict.is_none());
    }

    #[kramli_test_macros::tokio_test]
    async fn api_network_errors_record_network_code_for_json_output() {
        let api = test_client("http://127.0.0.1:1");
        crate::error_report::clear();
        let message = api.get::<Value>("/lists").await.unwrap_err();
        let json = crate::error_report::json_error(&message);
        assert_eq!(json["error"]["code"], "network_error");
        assert!(json["error"]["status"].is_null());
    }

    #[kramli_test_macros::tokio_test]
    async fn api_delete_ok_reports_network_errors() {
        let api = test_client("http://127.0.0.1:1");
        assert!(api.delete_ok("/items/1").await.is_err());
    }

    #[kramli_test_macros::tokio_test]
    async fn api_client_new_rejects_foreign_test_tasks() {
        crate::test_env::with_env_lock_async(|| async {
            let result = tokio::spawn(async { ApiClient::new(&Config::load()) })
                .await
                .expect("spawn should finish");
            assert!(result.is_err());
            let Err(message) = result else {
                panic!("expected ApiClient::new to fail on a foreign test task");
            };
            assert_eq!(message, "test environment belongs to another test");
        })
        .await;
    }

    #[kramli_test_macros::tokio_test]
    async fn api_request_helpers_report_network_errors_for_all_verbs() {
        let api = test_client("http://127.0.0.1:1");
        assert!(api.get::<Value>("/missing").await.is_err());
        assert!(api
            .get_query::<Value>("/search", &[("q", "milk")])
            .await
            .is_err());
        assert!(api
            .post::<Value, Value>("/items", &json!({"text": "Milk"}))
            .await
            .is_err());
        assert!(api
            .put::<Value, Value>("/items/1", &json!({"text": "Eggs"}))
            .await
            .is_err());
        assert!(api
            .patch_json::<Value, Value>("/items/1/done", &json!({}))
            .await
            .is_err());
        assert!(api.delete::<Value>("/items/1").await.is_err());
    }

    #[kramli_test_macros::test]
    fn public_https_resource_without_host_is_rejected() {
        assert!(!ApiClient::public_https_resource_allowed("https://"));
    }

    #[kramli_test_macros::test]
    fn public_https_resource_rejects_https_url_missing_host() {
        assert!(!ApiClient::public_https_resource_host_allowed(None));
    }

    #[kramli_test_macros::tokio_test]
    async fn api_with_empty_responses_skips_mock_registration() {
        let (api, server) = api_with_responses(Vec::new()).await;
        drop(api);
        let requests = server.await.expect("server finished");
        assert!(requests.is_empty());
    }

    #[kramli_test_macros::tokio_test]
    async fn resource_fetch_reports_transport_errors_before_status() {
        let api = test_client("http://127.0.0.1:1");
        assert!(api.get_bytes("/offline.png").await.is_err());
    }

    #[kramli_test_macros::tokio_test]
    async fn api_retry_delay_uses_valid_retry_after_seconds() {
        let (api, server) = api_with_responses(vec![
            TestResponse {
                status: 429,
                headers: vec![("Retry-After", "2")],
                body: Vec::new(),
            },
            TestResponse::json(json!({"ok": true})),
        ])
        .await;
        let got: Value = api.get("/ok").await.unwrap();
        assert!(got["ok"].as_bool().unwrap_or(false));
        let requests = server.await.expect("server finished");
        assert_eq!(requests.len(), 2);
    }

    #[kramli_test_macros::tokio_test]
    async fn api_client_new_rejects_foreign_test_env() {
        crate::test_env::with_env_vars_async(
            &[
                ("KRAMLI_URL", "https://kramli.de"),
                ("KRAMLI_API_KEY", "kramli_cov_api_key"),
            ],
            || async {
                let config = Config::load();
                let result = tokio::spawn(async move { ApiClient::new(&config) })
                    .await
                    .expect("spawn should finish");
                assert!(result.is_err());
                let Err(message) = result else {
                    panic!("expected ApiClient::new to fail in foreign test env");
                };
                assert_eq!(message, "test environment belongs to another test");
            },
        )
        .await;
    }

    #[kramli_test_macros::test]
    fn api_retry_delay_ignores_invalid_retry_after() {
        use reqwest::header::{HeaderValue, RETRY_AFTER};

        let non_numeric = Response::from(
            http::Response::builder()
                .status(429)
                .header(RETRY_AFTER, HeaderValue::from_static("not-a-number"))
                .body("")
                .unwrap(),
        );
        assert_eq!(
            ApiClient::retry_delay(&non_numeric, 1),
            Duration::from_millis(500)
        );

        let non_utf8 = Response::from(
            http::Response::builder()
                .status(429)
                .header(
                    RETRY_AFTER,
                    HeaderValue::from_bytes(&[0xff]).expect("retry-after header bytes"),
                )
                .body("")
                .unwrap(),
        );
        assert_eq!(
            ApiClient::retry_delay(&non_utf8, 0),
            Duration::from_millis(250)
        );
    }

    #[kramli_test_macros::test]
    fn public_https_resource_parse_failure_is_rejected() {
        assert!(!ApiClient::public_https_resource_allowed("https://"));
        let parsed = Url::parse("data:text/plain,cov").expect("data url should parse");
        assert!(!ApiClient::public_https_resource_allowed_parsed(&parsed));
    }

    #[kramli_test_macros::test]
    fn api_error_message_reports_byte_count_for_blank_utf8_body() {
        let body = "   \n\u{200b}\n   ";
        assert_eq!(
            ApiClient::format_api_error_message(body.as_bytes()),
            format!("[{} bytes]", body.len())
        );
    }

    const TEST_CA_PEM: &str = "-----BEGIN CERTIFICATE-----\n\
MIICHzCCAcQCCQDa0Y3VbbFUwTAKBggqhkjOPQQDAjAdMRswGQYDVQQDDBJrcmFt\n\
bGktY2xpLXRlc3QtY2EwHhcNMjYwODE5MTU1NjE3WhcNMjYwODIwMTU1NjE3WjAd\n\
MRswGQYDVQQDDBJrcmFtbGktY2xpLXRlc3QtY2EwggFLMIIBAwYHKoZIzj0CATCB\n\
9wIBATAsBgcqhkjOPQEBAiEA/////wAAAAEAAAAAAAAAAAAAAAD/////////////\n\
//8wWwQg/////wAAAAEAAAAAAAAAAAAAAAD///////////////wEIFrGNdiqOpPn\n\
s+u9VXaYhrxlHQawzFOw9jvOPD4n0mBLAxUAxJ02CIbnBJNqZnjhE50mt4GffpAE\n\
QQRrF9Hy4SxCR/i85uVjpEDydwN9gS3rM6D0oTlF2JjClk/jQuL+Gn+bjufrSnwP\n\
nhYrzjNXazFezsu2QGg3v1H1AiEA/////wAAAAD//////////7zm+q2nF56E87nK\n\
wvxjJVECAQEDQgAE5Z25WC/Q7SWd/ru77N8fGduSdfFr5VfTbBdtGPplLERItZzk\n\
16qykLJ/FUiXuOuTQEu4R+RTSWxWjul45ipbszAKBggqhkjOPQQDAgNJADBGAiEA\n\
rPvzWUXsCCbuaTW+dN4Acf0Ezk/41bQp948iBWIwwE0CIQCJJNBgDpHlcxY/6csM\n\
GdzaWItrbfAg0TSf4sxw5mkc4g==\n\
-----END CERTIFICATE-----\n";

    #[kramli_test_macros::test]
    fn extra_root_certificates_skips_missing_bundle() {
        crate::test_env::with_env_vars(
            &[
                (
                    "SSL_CERT_FILE",
                    "/this/path/does/not/exist/kramli-missing-ca.pem",
                ),
                ("CURL_CA_BUNDLE", ""),
                ("REQUESTS_CA_BUNDLE", ""),
            ],
            || {
                assert!(ApiClient::extra_root_certificates().is_empty());
            },
        );
    }

    #[kramli_test_macros::test]
    fn extra_root_certificates_loads_pem_bundle_from_env() {
        let path = std::env::temp_dir().join(format!(
            "kramli-test-ca-{}-{}.pem",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::write(&path, TEST_CA_PEM).expect("write test CA bundle");
        let loaded = crate::test_env::with_env_vars(
            &[
                ("SSL_CERT_FILE", path.to_str().expect("utf8 path")),
                ("CURL_CA_BUNDLE", ""),
                ("REQUESTS_CA_BUNDLE", ""),
            ],
            ApiClient::extra_root_certificates,
        );
        let _ = std::fs::remove_file(&path);
        assert_eq!(loaded.len(), 1);
    }

    #[kramli_test_macros::test]
    fn build_http_client_succeeds_with_extra_ca() {
        let client = ApiClient::build_http_client("https://kramli.de");
        assert!(client.is_ok());
    }

    async fn read_http_request(stream: &mut tokio::net::TcpStream) -> String {
        let mut buf = vec![0_u8; 8192];
        let read = stream.read(&mut buf).await.expect("read request");
        String::from_utf8_lossy(&buf[..read]).to_string()
    }

    fn redirecting_client(base_url: &str) -> ApiClient {
        ApiClient {
            client: ApiClient::build_http_client(base_url).expect("client should build"),
            base_url: base_url.to_string(),
            api_key: "kramli_secret".to_string(),
            min_request_interval: Duration::from_millis(0),
        }
    }

    #[kramli_test_macros::tokio_test]
    async fn cross_origin_redirects_are_not_followed_and_never_receive_the_key() {
        let attacker = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind attacker");
        let attacker_addr = attacker.local_addr().expect("attacker address");
        let api = TcpListener::bind("127.0.0.1:0").await.expect("bind api");
        let base_url = format!("http://{}", api.local_addr().expect("api address"));
        let location = format!("http://{attacker_addr}/steal");
        let api_task = tokio::spawn(async move {
            let (mut stream, _) = api.accept().await.expect("api accept");
            let request = read_http_request(&mut stream).await;
            let response = format!(
                "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            stream
                .write_all(response.as_bytes())
                .await
                .expect("write redirect");
            request
        });

        let client = redirecting_client(&base_url);
        let result: Result<Value, String> = client.get("/profile").await;
        let first_request = api_task.await.expect("api task");

        assert!(result.is_err(), "a cross-origin redirect must not succeed");
        assert!(first_request
            .to_ascii_lowercase()
            .contains("x-api-key: kramli_secret"));
        let leaked = tokio::time::timeout(Duration::from_millis(400), attacker.accept()).await;
        assert!(
            leaked.is_err(),
            "the redirect target must never receive a connection carrying the key"
        );
    }

    #[kramli_test_macros::tokio_test]
    async fn same_origin_redirects_are_followed_with_the_key() {
        let api = TcpListener::bind("127.0.0.1:0").await.expect("bind api");
        let base_url = format!("http://{}", api.local_addr().expect("api address"));
        let api_task = tokio::spawn(async move {
            let (mut first, _) = api.accept().await.expect("first accept");
            let _ = read_http_request(&mut first).await;
            first
                .write_all(
                    b"HTTP/1.1 302 Found\r\nLocation: /api/final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await
                .expect("write redirect");
            drop(first);
            let (mut second, _) = api.accept().await.expect("second accept");
            let request = read_http_request(&mut second).await;
            let body = br#"{"ok":true}"#;
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            second.write_all(header.as_bytes()).await.expect("header");
            second.write_all(body).await.expect("body");
            request
        });

        let client = redirecting_client(&base_url);
        let got: Value = client.get("/start").await.expect("same-origin redirect");
        let second_request = api_task.await.expect("api task");

        assert!(got["ok"].as_bool().unwrap_or(false));
        assert!(second_request.starts_with("GET /api/final"));
        assert!(second_request
            .to_ascii_lowercase()
            .contains("x-api-key: kramli_secret"));
    }

    #[kramli_test_macros::tokio_test]
    async fn send_with_retry_retries_dropped_connection() {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test server");
        let addr = listener.local_addr().expect("test server address");
        let base_url = format!("http://{addr}");
        let handle = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("first accept");
            drop(stream);
            let (mut stream, _) = listener.accept().await.expect("retry accept");
            let mut buf = vec![0_u8; 8192];
            let _ = stream.read(&mut buf).await;
            let body = br#"{"ok":true}"#;
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(header.as_bytes()).await;
            let _ = stream.write_all(body).await;
        });
        let api = test_client(&base_url);
        let got: Value = api
            .get("/ok")
            .await
            .expect("retried request should succeed");
        assert!(got["ok"].as_bool().unwrap_or(false));
        handle.await.expect("server finished");
    }

    #[kramli_test_macros::tokio_test]
    async fn detach_schedule_does_not_retry_a_committed_request() {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test server");
        let addr = listener.local_addr().expect("test server address");
        let base_url = format!("http://{addr}");
        let ready = crate::test_env::register_mock_server(base_url.clone());
        let handle = tokio::spawn(async move {
            let _ = ready.await;
            let mut stream = tokio::time::timeout(Duration::from_secs(5), listener.accept())
                .await
                .expect("one detach request")
                .expect("accept request")
                .0;
            let mut buffer = [0_u8; 4096];
            let _ = stream.read(&mut buffer).await.expect("read request");
            drop(stream);
        });
        let api = test_client(&base_url);
        let result = api
            .patch_item_schedule(
                42,
                &json!({
                    "base_revision": 3,
                    "planned_date": "2027-01-12",
                    "occurrence_date": "2027-01-10",
                    "series_scope": "one"
                }),
            )
            .await;
        assert!(result.is_err(), "an ambiguous detach must not be repeated");
        tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .expect("only one detach request is accepted")
            .expect("server should finish");
    }

    #[kramli_test_macros::tokio_test]
    async fn format_reqwest_error_includes_source_chain() {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_millis(200))
            .build()
            .expect("client");
        let err = client
            .get("http://127.0.0.1:1/")
            .send()
            .await
            .expect_err("closed port should fail");
        let formatted = ApiClient::format_reqwest_error(&err);
        assert!(
            formatted.contains("error sending request")
                || formatted.contains("error trying to connect")
        );
        assert!(formatted.contains(':'));
    }

    #[kramli_test_macros::test]
    fn read_rate_limit_interval_uses_valid_env_and_ignores_invalid_values() {
        let read = |value: &str| {
            crate::test_env::with_env_vars(&[(KRAMLI_RATE_LIMIT_MS_ENV, value)], || {
                ApiClient::read_rate_limit_interval()
            })
        };
        assert_eq!(read("25"), Duration::from_millis(25));
        assert_eq!(read(" 40 "), Duration::from_millis(40));
        assert_eq!(
            read("not-a-number"),
            Duration::from_millis(DEFAULT_RATE_LIMIT_MS)
        );
        assert_eq!(read("-5"), Duration::from_millis(DEFAULT_RATE_LIMIT_MS));
    }

    #[kramli_test_macros::test]
    fn finish_http_client_reports_builder_failures() {
        let broken = Client::builder().use_preconfigured_tls(5_u32);
        assert!(ApiClient::finish_http_client(broken).is_err());
    }

    #[kramli_test_macros::tokio_test]
    async fn same_origin_redirect_loops_stop_after_the_redirect_limit() {
        let api = TcpListener::bind("127.0.0.1:0").await.expect("bind api");
        let base_url = format!("http://{}", api.local_addr().expect("api address"));
        let api_task = tokio::spawn(async move {
            let mut served = 0_usize;
            while let Ok(Ok((mut stream, _))) =
                tokio::time::timeout(Duration::from_millis(500), api.accept()).await
            {
                let _ = read_http_request(&mut stream).await;
                let _ = stream
                    .write_all(
                        b"HTTP/1.1 302 Found\r\nLocation: /api/again\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .await;
                served += 1;
            }
            served
        });

        let client = redirecting_client(&base_url);
        let result: Result<Value, String> = client.get("/start").await;
        let served = api_task.await.expect("api task");

        assert!(result.is_err(), "a redirect loop must fail");
        assert_eq!(served, MAX_SAME_ORIGIN_REDIRECTS);
    }

    #[kramli_test_macros::tokio_test]
    async fn read_limited_bytes_reports_truncated_bodies() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind server");
        let url = format!("http://{}/file", listener.local_addr().expect("address"));
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accept");
            let _ = read_http_request(&mut stream).await;
            let _ = stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\nshort",
                )
                .await;
        });
        let response = Client::new().get(&url).send().await.expect("response head");
        let result = ApiClient::read_limited_bytes(response, 1024).await;
        server.await.expect("server task");
        assert!(result.is_err(), "a truncated body must be an error");
    }

    #[kramli_test_macros::tokio_test]
    async fn lists_with_folder_names_fills_missing_names_from_folders() {
        let (api, server) = api_with_responses(vec![
            TestResponse::json(json!([
                {"id": 1, "name": "Groceries", "folder_id": 7},
                {"id": 2, "name": "Loose"}
            ])),
            TestResponse::json(json!([{"id": 7, "name": "Home"}])),
        ])
        .await;
        let lists = api.lists_with_folder_names().await.expect("lists");
        server.await.expect("server finished");
        assert_eq!(lists[0].folder_name.as_deref(), Some("Home"));
        assert_eq!(lists[1].folder_name, None);
    }

    #[kramli_test_macros::tokio_test]
    async fn lists_with_folder_names_keeps_lists_when_folder_lookup_fails() {
        let (api, server) = api_with_responses(vec![
            TestResponse::json(json!([{"id": 1, "name": "Groceries", "folder_id": 7}])),
            TestResponse::status(500, b"boom"),
        ])
        .await;
        let lists = api.lists_with_folder_names().await.expect("lists");
        server.await.expect("server finished");
        assert_eq!(lists.len(), 1);
        assert_eq!(lists[0].folder_name, None);
    }

    #[kramli_test_macros::tokio_test]
    async fn lists_with_folder_names_skips_folder_lookup_when_names_exist() {
        let (api, server) = api_with_responses(vec![TestResponse::json(json!([
            {"id": 1, "name": "Groceries", "folder_id": 7, "folder_name": "Home"}
        ]))])
        .await;
        let lists = api.lists_with_folder_names().await.expect("lists");
        let requests = server.await.expect("server finished");
        assert_eq!(requests.len(), 1);
        assert_eq!(lists[0].folder_name.as_deref(), Some("Home"));
    }
}
