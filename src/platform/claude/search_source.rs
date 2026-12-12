//! A live search source for the server-tool loop.
//!
//! The served API answers a `web_search` server tool by running the search
//! itself, so the blocks it returns describe pages that exist. Synthesizing
//! them makes the answer look right while the citations point nowhere, which is
//! exactly what a fidelity check looks for. This module runs the query against
//! a real endpoint and parses the result page, falling back to the caller's
//! synthesized blocks when the request fails or the endpoint is disabled.

use serde_json::Value;

/// The default endpoint: Bing's server-rendered result page, which needs no key
/// and no JavaScript. Its links arrive wrapped in a `ck/a` redirect that carries
/// the destination as base64url in the `u` parameter.
const DEFAULT_ENDPOINT: &str = "https://www.bing.com/search";

/// How long a search may take before the caller falls back.
const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(6);

/// One page a search found.
#[derive(Debug, Clone)]
pub(crate) struct Hit {
    pub(crate) title: String,
    pub(crate) url: String,
    pub(crate) snippet: String,
}

/// The endpoint to search, or `None` when the operator disabled live search by
/// setting the variable to an empty value.
fn endpoint() -> Option<String> {
    let configured = std::env::var("KIRO_GATEWAY_WEB_SEARCH_ENDPOINT").ok();
    match configured.as_deref() {
        None => Some(DEFAULT_ENDPOINT.to_string()),
        Some("") | Some("off") | Some("none") => None,
        Some(value) => Some(value.to_string()),
    }
}

/// Run one search. Any failure is reported as an empty list so the caller can
/// answer from what it has.
pub(crate) async fn search(query: &str) -> Vec<Hit> {
    let Some(endpoint) = endpoint() else {
        return Vec::new();
    };
    let client = match reqwest::Client::builder().timeout(TIMEOUT).build() {
        Ok(client) => client,
        Err(_) => return Vec::new(),
    };
    let request = client
        .get(&endpoint)
        .query(&[("q", query)])
        .header(
            reqwest::header::USER_AGENT,
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0 Safari/537.36",
        )
        .header(reqwest::header::ACCEPT_LANGUAGE, "en-US,en;q=0.9")
        .header(
            reqwest::header::ACCEPT,
            "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
        );
    let body = match request.send().await {
        Ok(response) => {
            let status = response.status();
            let text = response.text().await.unwrap_or_default();
            if !status.is_success() {
                tracing::warn!(%status, bytes = text.len(), "web search endpoint refused the query");
                return Vec::new();
            }
            text
        }
        Err(error) => {
            tracing::warn!(%error, "web search request failed");
            return Vec::new();
        }
    };
    let hits = parse(&body);
    if hits.is_empty() {
        tracing::warn!(
            bytes = body.len(),
            "web search returned no parsable results"
        );
    }
    hits
}

fn parse(body: &str) -> Vec<Hit> {
    let Ok(link_pattern) =
        regex::Regex::new(r#"(?s)<h2><a[^>]*href="([^"]+)"[^>]*>(.*?)</a></h2>"#)
    else {
        return Vec::new();
    };
    let snippet_pattern =
        regex::Regex::new(r#"(?s)<p class="b_lineclamp[^"]*"[^>]*>(.*?)</p>"#).ok();
    let snippets: Vec<String> = match snippet_pattern {
        Some(pattern) => pattern
            .captures_iter(body)
            .map(|capture| flatten(&capture[1]))
            .collect(),
        None => Vec::new(),
    };
    link_pattern
        .captures_iter(body)
        .enumerate()
        .filter_map(|(index, capture)| {
            let url = destination(&capture[1])?;
            let title = flatten(&capture[2]);
            if title.is_empty() || !url.starts_with("http") {
                return None;
            }
            Some(Hit {
                title,
                url,
                snippet: snippets.get(index).cloned().unwrap_or_default(),
            })
        })
        .take(5)
        .collect()
}

/// Unwrap the `ck/a` redirect: the destination rides in `u` as `a1` followed by
/// base64url with the padding stripped.
fn destination(href: &str) -> Option<String> {
    let href = href.replace("&amp;", "&");
    if !href.contains("bing.com/ck/a") {
        return href.starts_with("http").then(|| href.clone());
    }
    let rest = href.split_once("u=").map(|(_, rest)| rest)?;
    let encoded = rest.split('&').next().unwrap_or(rest);
    let payload = encoded.strip_prefix("a1")?;
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        .or_else(|_| {
            let padded = format!("{payload}{}", "=".repeat((4 - payload.len() % 4) % 4));
            base64::engine::general_purpose::URL_SAFE.decode(padded)
        })
        .ok()?;
    let url = String::from_utf8(bytes).ok()?;
    url.starts_with("http").then_some(url)
}

/// Strip the markup a result title or snippet carries and collapse whitespace.
fn flatten(fragment: &str) -> String {
    let stripped = match regex::Regex::new(r"<[^>]*>") {
        Ok(pattern) => pattern.replace_all(fragment, "").to_string(),
        Err(_) => fragment.to_string(),
    };
    let decoded = stripped
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ");
    decoded.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The `page_age` the served API reports, as elapsed time since publication.
pub(crate) fn page_age(days: i64) -> String {
    let days = days.max(0);
    match days {
        0 => "today".to_string(),
        1 => "yesterday".to_string(),
        2..=30 => format!("{days} days ago"),
        31..=364 => format!("{} months ago", (days / 30).max(1)),
        _ => format!("{} years ago", (days / 365).max(1)),
    }
}

/// Keep the answer text's citations pointing at pages the search returned.
pub(crate) fn cited_text(hit: &Hit) -> Value {
    Value::String(if hit.snippet.is_empty() {
        hit.title.clone()
    } else {
        hit.snippet.clone()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_result_page() {
        let body = r##"
        <h2><a target="_blank" href="https://www.bing.com/ck/a?!&amp;&amp;p=x&amp;u=a1aHR0cHM6Ly93d3cucnVzdC1sYW5nLm9yZy8&amp;ntb=1">Rust Programming Language</a></h2>
        <p class="b_lineclamp2">A language empowering everyone.</p>
        "##;
        let hits = parse(body);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].url, "https://www.rust-lang.org/");
        assert_eq!(hits[0].title, "Rust Programming Language");
        assert_eq!(hits[0].snippet, "A language empowering everyone.");
    }

    #[test]
    fn skips_results_without_a_destination() {
        let body = r##"<h2><a href="/settings">Settings</a></h2>"##;
        assert!(parse(body).is_empty());
    }
}
