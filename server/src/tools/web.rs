//! Web tools of the chat harness. Each one exists only when the deployment
//! sets its service URL.

use std::time::Duration;

use anyhow::Context;
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use serde_json::{json, Value};
use url::Url;

use super::bookmark::text_window;
use super::params::{WebFetchParams, WebSearchParams};
use super::{ToolError, ToolResult};
use crate::Config;

const SEARCH_TIMEOUT: Duration = Duration::from_secs(20);
/// Crawl4AI renders the page in a browser before it answers.
const FETCH_TIMEOUT: Duration = Duration::from_secs(90);
const SEARCH_DEFAULT_LIMIT: usize = 8;
const SEARCH_MAX_LIMIT: usize = 20;

pub const WEB_SEARCH_DESCRIPTION: &str = "Search the public web. Returns the title, URL and a \
    short snippet of the first results. Use it when the bookmarks do not have the answer, or \
    for current information.";
pub const WEB_FETCH_DESCRIPTION: &str = "Read a public web page as Markdown. Returns at most \
    `max_chars` characters from `offset`; `next_offset` is set while more text is left.";

pub struct WebTools {
    /// Present when a web tool is enabled. A server without web tools then
    /// needs no TLS root certificates for them.
    http: Option<reqwest::Client>,
    searxng_url: Option<Url>,
    crawl4ai_url: Option<Url>,
    crawl4ai_api_token: Option<SecretString>,
}

#[derive(Deserialize)]
struct SearxngResponse {
    #[serde(default)]
    results: Vec<SearxngResult>,
}

#[derive(Deserialize)]
struct SearxngResult {
    url: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    content: Option<String>,
}

/// The reply of `POST /md`, checked against Crawl4AI 0.9.6.
#[derive(Deserialize)]
struct Crawl4aiMarkdown {
    markdown: String,
}

fn endpoint(base: &Url, path: &str) -> String {
    format!("{}/{path}", base.as_str().trim_end_matches('/'))
}

impl WebTools {
    pub fn new(
        searxng_url: Option<Url>,
        crawl4ai_url: Option<Url>,
        crawl4ai_api_token: Option<SecretString>,
    ) -> anyhow::Result<Self> {
        let http = if searxng_url.is_some() || crawl4ai_url.is_some() {
            let client = reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(10))
                .build()
                .context("failed to build the HTTP client of the web tools")?;
            Some(client)
        } else {
            None
        };
        Ok(Self {
            http,
            searxng_url,
            crawl4ai_url,
            crawl4ai_api_token,
        })
    }

    pub fn from_config(config: &Config) -> anyhow::Result<Self> {
        Self::new(
            config.searxng_url.clone(),
            config.crawl4ai_url.clone(),
            config.crawl4ai_api_token.clone(),
        )
    }

    fn client(&self) -> Result<&reqwest::Client, ToolError> {
        self.http.as_ref().ok_or_else(not_enabled)
    }

    pub fn search_enabled(&self) -> bool {
        self.searxng_url.is_some()
    }

    pub fn fetch_enabled(&self) -> bool {
        self.crawl4ai_url.is_some()
    }

    pub async fn search(&self, p: WebSearchParams) -> ToolResult {
        let base = self.searxng_url.as_ref().ok_or_else(not_enabled)?;
        if p.query.trim().is_empty() {
            return Err(ToolError::InvalidParams("query is empty".to_string()));
        }
        let limit = p
            .limit
            .unwrap_or(SEARCH_DEFAULT_LIMIT)
            .clamp(1, SEARCH_MAX_LIMIT);

        let url = Url::parse_with_params(
            &endpoint(base, "search"),
            [("q", p.query.as_str()), ("format", "json")],
        )
        .context("the SearXNG URL is not valid")?;
        let response = self
            .client()?
            .get(url)
            .timeout(SEARCH_TIMEOUT)
            .send()
            .await
            .map_err(|error| upstream("web search", &error))?;
        let response: SearxngResponse = read_json("web search", response).await?;

        let results: Vec<Value> = response
            .results
            .into_iter()
            .take(limit)
            .map(|result| {
                json!({
                    "title": result.title,
                    "url": result.url,
                    "snippet": result.content.unwrap_or_default(),
                })
            })
            .collect();
        Ok(json!({ "results": results }))
    }

    /// The page goes through Crawl4AI. This server never requests the URL
    /// itself.
    pub async fn fetch(&self, p: WebFetchParams) -> ToolResult {
        let base = self.crawl4ai_url.as_ref().ok_or_else(not_enabled)?;
        let url = Url::parse(p.url.trim())
            .map_err(|error| ToolError::InvalidParams(format!("invalid url: {error}")))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(ToolError::InvalidParams(
                "the url must start with http:// or https://".to_string(),
            ));
        }

        let mut request = self
            .client()?
            .post(endpoint(base, "md"))
            .json(&json!({ "url": url.as_str() }))
            .timeout(FETCH_TIMEOUT);
        if let Some(token) = &self.crawl4ai_api_token {
            request = request.bearer_auth(token.expose_secret());
        }
        let response = request
            .send()
            .await
            .map_err(|error| upstream("web fetch", &error))?;
        let page: Crawl4aiMarkdown = read_json("web fetch", response).await?;

        let mut window = text_window(&page.markdown, p.offset, p.max_chars);
        window["url"] = Value::String(url.into());
        Ok(window)
    }
}

fn not_enabled() -> ToolError {
    ToolError::InvalidParams("this tool is not enabled".to_string())
}

/// The error text for the model. It has no URL, because the service URL is
/// internal.
fn upstream(what: &str, error: &reqwest::Error) -> ToolError {
    let reason = if error.is_timeout() {
        "the service did not answer in time"
    } else if error.is_connect() {
        "the service is not reachable"
    } else {
        "the request failed"
    };
    tracing::warn!(%error, "{what} failed");
    ToolError::Upstream(format!("{what} failed: {reason}"))
}

async fn read_json<T: serde::de::DeserializeOwned>(
    what: &str,
    response: reqwest::Response,
) -> Result<T, ToolError> {
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        let detail: String = body.chars().take(300).collect();
        tracing::warn!(%status, detail, "{what} got an error status");
        return Err(ToolError::Upstream(format!(
            "{what} failed: the service returned status {}: {detail}",
            status.as_u16()
        )));
    }
    response.json().await.map_err(|error| {
        tracing::warn!(%error, "{what} got a reply with an unknown shape");
        ToolError::Upstream(format!("{what} failed: the reply was not readable"))
    })
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use axum::extract::Query;
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::{get, post};
    use axum::{Json, Router};

    use super::*;

    /// Serves `router` on a free local port and returns its base URL.
    async fn serve(router: Router) -> Url {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Url::parse(&format!("http://{address}")).unwrap()
    }

    fn search_params(query: &str, limit: Option<usize>) -> WebSearchParams {
        WebSearchParams {
            query: query.to_string(),
            limit,
        }
    }

    fn fetch_params(url: &str, offset: Option<usize>, max_chars: Option<usize>) -> WebFetchParams {
        WebFetchParams {
            url: url.to_string(),
            offset,
            max_chars,
        }
    }

    #[tokio::test]
    async fn search_asks_searxng_for_json_and_maps_the_results() {
        let router = Router::new().route(
            "/search",
            get(|Query(query): Query<HashMap<String, String>>| async move {
                assert_eq!(query["q"], "rust & tokio");
                assert_eq!(query["format"], "json");
                Json(json!({
                    "query": "rust & tokio",
                    "results": [
                        {"url": "https://a.example/", "title": "A", "content": "about a", "engine": "x"},
                        {"url": "https://b.example/", "title": "B"},
                        {"url": "https://c.example/", "title": "C", "content": "about c"},
                    ],
                    "suggestions": [],
                }))
            }),
        );
        // The base URL has a path and a slash at the end.
        let base = serve(Router::new().nest("/sx", router)).await;
        let web = WebTools::new(Some(base.join("/sx/").unwrap()), None, None).unwrap();

        let result = web
            .search(search_params("rust & tokio", Some(2)))
            .await
            .unwrap();
        assert_eq!(
            result,
            json!({"results": [
                {"title": "A", "url": "https://a.example/", "snippet": "about a"},
                {"title": "B", "url": "https://b.example/", "snippet": ""},
            ]})
        );

        let empty = web.search(search_params("  ", None)).await;
        assert!(matches!(empty, Err(ToolError::InvalidParams(_))));
    }

    #[tokio::test]
    async fn search_reports_a_service_error_without_the_service_url() {
        let router = Router::new().route(
            "/search",
            get(|| async { (StatusCode::BAD_GATEWAY, "engines are down") }),
        );
        let base = serve(router).await;
        let web = WebTools::new(Some(base.clone()), None, None).unwrap();

        let error = web.search(search_params("rust", None)).await.unwrap_err();
        let text = error.to_string();
        assert!(matches!(error, ToolError::Upstream(_)));
        assert!(
            text.contains("status 502") && text.contains("engines are down"),
            "{text}"
        );
        assert!(!text.contains(base.host_str().unwrap()), "{text}");
    }

    #[tokio::test]
    async fn fetch_sends_the_url_and_the_token_to_crawl4ai() {
        let router = Router::new().route(
            "/md",
            post(|headers: HeaderMap, Json(body): Json<Value>| async move {
                if headers.get("authorization").and_then(|v| v.to_str().ok())
                    != Some("Bearer secret-token")
                {
                    return (
                        StatusCode::UNAUTHORIZED,
                        Json(json!({"detail": "no token"})),
                    );
                }
                assert_eq!(body, json!({"url": "https://example.com/page"}));
                let reply = json!({
                    "url": "https://example.com/page",
                    "filter": "fit",
                    "query": null,
                    "cache": "0",
                    "markdown": "# Title\n\nabcdefghij",
                    "success": true,
                });
                (StatusCode::OK, Json(reply))
            }),
        );
        let base = serve(router).await;
        let token = SecretString::from("secret-token".to_string());
        let web = WebTools::new(None, Some(base.clone()), Some(token)).unwrap();

        let page = web
            .fetch(fetch_params(" https://example.com/page ", None, Some(9)))
            .await
            .unwrap();
        assert_eq!(page["url"], "https://example.com/page");
        assert_eq!(page["text"], "# Title\n\n");
        assert_eq!(page["total_chars"], 19);
        assert_eq!(page["next_offset"], 9);

        let rest = web
            .fetch(fetch_params("https://example.com/page", Some(9), None))
            .await
            .unwrap();
        assert_eq!(rest["text"], "abcdefghij");
        assert_eq!(rest["next_offset"], Value::Null);

        let without_token = WebTools::new(None, Some(base), None).unwrap();
        let error = without_token
            .fetch(fetch_params("https://example.com/page", None, None))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("status 401"), "{error}");
    }

    #[tokio::test]
    async fn fetch_refuses_a_url_that_is_not_http_before_any_request() {
        let requests = Arc::new(AtomicUsize::new(0));
        let counter = requests.clone();
        let router = Router::new().route(
            "/md",
            post(move || {
                counter.fetch_add(1, Ordering::SeqCst);
                async { Json(json!({"markdown": "x"})) }
            }),
        );
        let web = WebTools::new(None, Some(serve(router).await), None).unwrap();

        for url in [
            "file:///etc/passwd",
            "raw:<html></html>",
            "ftp://example.com/x",
            "example.com",
        ] {
            let error = web.fetch(fetch_params(url, None, None)).await.unwrap_err();
            assert!(
                matches!(error, ToolError::InvalidParams(_)),
                "{url}: {error}"
            );
        }
        assert_eq!(requests.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn fetch_passes_the_refusal_of_crawl4ai_to_the_model() {
        let router = Router::new().route(
            "/md",
            post(|| async {
                let detail = json!({"detail": "URL blocked (SSRF protection): URL blocked"});
                (StatusCode::BAD_REQUEST, Json(detail))
            }),
        );
        let web = WebTools::new(None, Some(serve(router).await), None).unwrap();

        let error = web
            .fetch(fetch_params("http://10.0.0.1/admin", None, None))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("URL blocked"), "{error}");
    }

    #[tokio::test]
    async fn a_tool_without_its_service_is_not_enabled() {
        let web = WebTools::new(None, None, None).unwrap();
        assert!(!web.search_enabled() && !web.fetch_enabled());
        assert!(web.search(search_params("rust", None)).await.is_err());
        assert!(web
            .fetch(fetch_params("https://example.com", None, None))
            .await
            .is_err());
    }
}
