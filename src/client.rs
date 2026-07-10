use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use reqwest::cookie::Jar;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};

use crate::config::Config;
use crate::parser::{Body, RequestDef};

/// A fully resolved request: variables substituted, body loaded, options merged.
#[derive(Debug, Clone)]
pub struct PreparedRequest {
    pub label: String,
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub timeout: Duration,
    pub follow_redirects: bool,
    pub verify_tls: bool,
    pub use_cookie_jar: bool,
    pub proxy: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ResponseData {
    pub status: u16,
    pub reason: String,
    pub version: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub elapsed: Duration,
}

impl ResponseData {
    pub fn content_type(&self) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            .map(|(_, v)| v.as_str())
    }

    pub fn status_summary(&self) -> String {
        format!(
            "{} {} · {} · {}",
            self.status,
            self.reason,
            format_duration(self.elapsed),
            format_size(self.body.len()),
        )
    }
}

/// Resolve a parsed request into something sendable. `base_dir` anchors
/// relative `< file` body paths (the .http file's directory).
pub fn prepare(def: &RequestDef, base_dir: &Path, config: &Config) -> Result<PreparedRequest> {
    let body = match &def.body {
        None => None,
        Some(Body::Inline(s)) => Some(s.clone().into_bytes()),
        Some(Body::FromFile(p)) => {
            let path = base_dir.join(p);
            Some(std::fs::read(&path).with_context(|| format!("body file {}", path.display()))?)
        }
    };

    // Config default headers first, unless the request sets the same name.
    let mut headers: Vec<(String, String)> = config
        .default_headers
        .iter()
        .filter(|(k, _)| !def.headers.iter().any(|(dk, _)| dk.eq_ignore_ascii_case(k)))
        .cloned()
        .collect();
    headers.extend(def.headers.iter().cloned());

    let d = &def.directives;
    Ok(PreparedRequest {
        label: def.label(),
        method: def.method.clone(),
        url: def.url.clone(),
        headers,
        body,
        timeout: d.timeout.unwrap_or(config.timeout),
        follow_redirects: !d.no_redirect && config.follow_redirects,
        verify_tls: !d.no_verify_ssl && config.verify_tls,
        use_cookie_jar: !d.no_cookie_jar && config.cookie_jar,
        proxy: config.proxy.clone(),
    })
}

/// `jar` is the session-wide cookie store; it is attached unless the request
/// opted out (`# @no-cookie-jar` or `cookie_jar = false` in config).
pub async fn execute(req: PreparedRequest, jar: Option<Arc<Jar>>) -> Result<ResponseData> {
    let redirect = if req.follow_redirects {
        reqwest::redirect::Policy::limited(10)
    } else {
        reqwest::redirect::Policy::none()
    };
    let mut builder = reqwest::Client::builder()
        .timeout(req.timeout)
        .redirect(redirect)
        .danger_accept_invalid_certs(!req.verify_tls);
    if let (true, Some(jar)) = (req.use_cookie_jar, jar) {
        builder = builder.cookie_provider(jar);
    }
    if let Some(proxy) = &req.proxy {
        builder = builder.proxy(reqwest::Proxy::all(proxy).context("proxy url")?);
    }
    let client = builder.build().context("building http client")?;

    let method: reqwest::Method = req
        .method
        .parse()
        .with_context(|| format!("invalid method {}", req.method))?;
    let url = normalize_url(&req.url)?;

    let mut headers = HeaderMap::new();
    for (k, v) in &req.headers {
        let name: HeaderName = k
            .parse()
            .with_context(|| format!("invalid header name {k}"))?;
        let value: HeaderValue = v
            .parse()
            .with_context(|| format!("invalid value for {k}"))?;
        headers.append(name, value);
    }

    let mut builder = client.request(method, url).headers(headers);
    if let Some(body) = req.body {
        builder = builder.body(body);
    }

    let started = Instant::now();
    let resp = builder.send().await?;
    let status = resp.status();
    let version = format!("{:?}", resp.version());
    let resp_headers: Vec<(String, String)> = resp
        .headers()
        .iter()
        .map(|(k, v)| {
            (
                k.to_string(),
                String::from_utf8_lossy(v.as_bytes()).into_owned(),
            )
        })
        .collect();
    let body = resp.bytes().await?.to_vec();
    let elapsed = started.elapsed();

    Ok(ResponseData {
        status: status.as_u16(),
        reason: status.canonical_reason().unwrap_or("").to_string(),
        version,
        headers: resp_headers,
        body,
        elapsed,
    })
}

/// Bare `localhost:3000/x` or `example.com/x` URLs get an http:// scheme;
/// the everyday local-dev case shouldn't require typing a scheme.
fn normalize_url(url: &str) -> Result<reqwest::Url> {
    if url.is_empty() {
        bail!("empty url");
    }
    let with_scheme = if url.contains("://") {
        url.to_string()
    } else {
        format!("http://{url}")
    };
    with_scheme
        .parse()
        .with_context(|| format!("invalid url {url}"))
}

pub fn format_duration(d: Duration) -> String {
    let ms = d.as_millis();
    if ms < 1_000 {
        format!("{ms}ms")
    } else {
        format!("{:.2}s", d.as_secs_f64())
    }
}

pub fn format_size(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_adds_scheme() {
        assert_eq!(
            normalize_url("localhost:3000/api").unwrap().as_str(),
            "http://localhost:3000/api"
        );
        assert_eq!(
            normalize_url("https://x.example/a").unwrap().as_str(),
            "https://x.example/a"
        );
    }

    #[test]
    fn sizes_and_durations() {
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(2048), "2.0 KB");
        assert_eq!(format_duration(Duration::from_millis(142)), "142ms");
        assert_eq!(format_duration(Duration::from_millis(2500)), "2.50s");
    }
}
