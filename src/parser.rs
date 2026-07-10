//! Parser for the plain-text .http format (restclient.el / VS Code REST
//! Client / IntelliJ HTTP Client conventions).
//!
//! ```http
//! @base = http://localhost:3000
//!
//! ### Login
//! # @name login
//! POST {{base}}/auth/login
//! Content-Type: application/json
//!
//! {"user": "a"}
//! ```

use std::ops::RangeInclusive;
use std::time::Duration;

/// Everything parsed out of one .http buffer.
#[derive(Debug, Default)]
pub struct HttpFile {
    /// `@name = value` file-level variables, in order of appearance.
    pub variables: Vec<(String, String)>,
    pub requests: Vec<RequestDef>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Body {
    Inline(String),
    /// `< ./payload.json` — read at send time, relative to the .http file.
    FromFile(String),
}

/// Per-request `# @directive` overrides.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Directives {
    pub name: Option<String>,
    pub timeout: Option<Duration>,
    pub no_redirect: bool,
    pub no_cookie_jar: bool,
    pub no_verify_ssl: bool,
}

#[derive(Debug, Clone)]
pub struct RequestDef {
    /// Title from the `### ...` separator line, if any.
    pub title: Option<String>,
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Body>,
    pub directives: Directives,
    /// 0-based buffer lines this request spans (separator line included).
    pub lines: RangeInclusive<usize>,
}

impl RequestDef {
    /// Name used for chaining and display: `# @name` first, then title.
    pub fn name(&self) -> Option<&str> {
        self.directives.name.as_deref().or(self.title.as_deref())
    }

    pub fn label(&self) -> String {
        match self.name() {
            Some(n) => n.to_string(),
            None => format!("{} {}", self.method, self.url),
        }
    }
}

pub fn parse(text: &str) -> HttpFile {
    let lines: Vec<&str> = text.lines().collect();
    let mut file = HttpFile::default();

    // Split into blocks on `###` separator lines.
    let mut block_starts = vec![0usize];
    for (i, line) in lines.iter().enumerate() {
        if is_separator(line) && i != 0 {
            block_starts.push(i);
        }
    }
    block_starts.dedup();

    for (bi, &start) in block_starts.iter().enumerate() {
        let end = block_starts
            .get(bi + 1)
            .map(|&next| next - 1)
            .unwrap_or(lines.len().saturating_sub(1));
        parse_block(&lines, start..=end, &mut file);
    }
    file
}

/// The request whose span contains `row`, if any.
pub fn request_at(file: &HttpFile, row: usize) -> Option<&RequestDef> {
    file.requests.iter().find(|r| r.lines.contains(&row))
}

fn is_separator(line: &str) -> bool {
    line.trim_start().starts_with("###")
}

fn is_comment(line: &str) -> bool {
    let t = line.trim_start();
    (t.starts_with('#') && !t.starts_with("###")) || t.starts_with("//")
}

/// `# @name login` / `// @timeout 30s` style directive inside a comment.
fn parse_directive(line: &str, d: &mut Directives) {
    let t = line.trim_start();
    let t = t
        .strip_prefix("//")
        .or_else(|| t.strip_prefix('#'))
        .unwrap_or(t);
    let t = t.trim_start();
    let Some(rest) = t.strip_prefix('@') else {
        return;
    };
    let (key, value) = match rest.split_once(char::is_whitespace) {
        Some((k, v)) => (k, v.trim()),
        None => (rest.trim(), ""),
    };
    match key {
        "name" if !value.is_empty() => d.name = Some(value.to_string()),
        "timeout" => d.timeout = parse_duration(value),
        "no-redirect" => d.no_redirect = true,
        "no-cookie-jar" => d.no_cookie_jar = true,
        "no-verify-ssl" | "insecure" => d.no_verify_ssl = true,
        _ => {}
    }
}

/// `30s`, `2m`, `500ms`, or a bare number of seconds.
pub fn parse_duration(s: &str) -> Option<Duration> {
    let s = s.trim();
    if let Some(ms) = s.strip_suffix("ms") {
        return ms.trim().parse().ok().map(Duration::from_millis);
    }
    if let Some(m) = s.strip_suffix('m') {
        return m
            .trim()
            .parse()
            .ok()
            .map(|m: u64| Duration::from_secs(m * 60));
    }
    let secs = s.strip_suffix('s').unwrap_or(s);
    secs.trim()
        .parse()
        .ok()
        .map(Duration::from_secs_f64)
        .filter(|d| !d.is_zero())
}

const METHODS: &[&str] = &[
    "GET", "POST", "PUT", "DELETE", "PATCH", "HEAD", "OPTIONS", "TRACE", "CONNECT",
];

fn parse_block(lines: &[&str], span: RangeInclusive<usize>, file: &mut HttpFile) {
    let (start, end) = (*span.start(), *span.end());
    let mut title = None;
    let mut directives = Directives::default();
    let mut i = start;

    if i <= end && is_separator(lines[i]) {
        let t = lines[i].trim_start().trim_start_matches('#').trim();
        if !t.is_empty() {
            title = Some(t.to_string());
        }
        i += 1;
    }

    // Preamble: comments, directives, file variables, blank lines.
    let mut request_line: Option<usize> = None;
    while i <= end {
        let line = lines[i];
        let t = line.trim();
        if t.is_empty() {
            i += 1;
        } else if is_comment(line) {
            parse_directive(line, &mut directives);
            i += 1;
        } else if let Some((name, value)) = parse_file_variable(t) {
            file.variables.push((name, value));
            i += 1;
        } else {
            request_line = Some(i);
            break;
        }
    }

    let Some(req_start) = request_line else {
        return;
    };

    // Request line: [METHOD] URL [HTTP/x.y], URL may continue on ?/& lines.
    let first = lines[req_start].trim();
    let mut parts = first.split_whitespace();
    let (method, mut url) = {
        let head = parts.next().unwrap_or_default();
        let upper = head.to_ascii_uppercase();
        if METHODS.contains(&upper.as_str()) {
            (upper, parts.next().unwrap_or_default().to_string())
        } else {
            ("GET".to_string(), head.to_string())
        }
    };
    if url.is_empty() {
        return;
    }
    let mut i = req_start + 1;
    while i <= end {
        let t = lines[i].trim();
        if t.starts_with('?') || t.starts_with('&') {
            url.push_str(t);
            i += 1;
        } else {
            break;
        }
    }

    // Headers until the first blank line.
    let mut headers = Vec::new();
    while i <= end {
        let line = lines[i];
        let t = line.trim();
        if t.is_empty() {
            break;
        }
        if is_comment(line) {
            parse_directive(line, &mut directives);
        } else if let Some((k, v)) = t.split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
        i += 1;
    }

    // Body: everything after the blank line, trailing blanks trimmed.
    let mut body = None;
    if i < end {
        let text = lines[i + 1..=end].join("\n");
        let trimmed = text.trim();
        if let Some(path) = trimmed.strip_prefix('<') {
            if !path.trim().is_empty() {
                body = Some(Body::FromFile(path.trim().to_string()));
            }
        } else if !trimmed.is_empty() {
            body = Some(Body::Inline(trimmed.to_string()));
        }
    }

    file.requests.push(RequestDef {
        title,
        method,
        url,
        headers,
        body,
        directives,
        lines: span,
    });
}

/// `@name = value` (spaces around `=` optional).
fn parse_file_variable(line: &str) -> Option<(String, String)> {
    let rest = line.strip_prefix('@')?;
    let (name, value) = rest.split_once('=')?;
    let name = name.trim();
    if name.is_empty() || name.contains(char::is_whitespace) {
        return None;
    }
    Some((name.to_string(), value.trim().to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_request_minimal() {
        let f = parse("GET https://example.com/api\n");
        assert_eq!(f.requests.len(), 1);
        let r = &f.requests[0];
        assert_eq!(r.method, "GET");
        assert_eq!(r.url, "https://example.com/api");
        assert!(r.body.is_none());
        assert!(r.headers.is_empty());
    }

    #[test]
    fn url_only_defaults_to_get() {
        let f = parse("https://example.com\n");
        assert_eq!(f.requests[0].method, "GET");
        assert_eq!(f.requests[0].url, "https://example.com");
    }

    #[test]
    fn multiple_requests_with_titles_and_spans() {
        let text = "\
GET https://a.example

### Create user
POST https://b.example/users
Content-Type: application/json

{\"name\": \"x\"}

### Third
DELETE https://c.example/1
";
        let f = parse(text);
        assert_eq!(f.requests.len(), 3);
        assert_eq!(f.requests[0].title, None);
        assert_eq!(f.requests[1].title.as_deref(), Some("Create user"));
        assert_eq!(f.requests[1].method, "POST");
        assert_eq!(
            f.requests[1].headers,
            vec![("Content-Type".into(), "application/json".into())]
        );
        assert_eq!(
            f.requests[1].body,
            Some(Body::Inline("{\"name\": \"x\"}".into()))
        );
        assert_eq!(f.requests[2].method, "DELETE");

        // spans: request 1 covers rows 0..=1, request 2 rows 2..=7
        assert!(f.requests[0].lines.contains(&0));
        assert!(f.requests[1].lines.contains(&6));
        assert_eq!(
            request_at(&f, 6).unwrap().title.as_deref(),
            Some("Create user")
        );
    }

    #[test]
    fn file_variables() {
        let text = "@base = http://localhost:3000\n@token=abc\n\nGET {{base}}/x\n";
        let f = parse(text);
        assert_eq!(
            f.variables,
            vec![
                ("base".to_string(), "http://localhost:3000".to_string()),
                ("token".to_string(), "abc".to_string())
            ]
        );
        assert_eq!(f.requests.len(), 1);
        assert_eq!(f.requests[0].url, "{{base}}/x");
    }

    #[test]
    fn directives_and_name() {
        let text = "\
### Login
# @name login
# @timeout 30s
# @no-verify-ssl
POST https://localhost:8443/login
# @no-redirect
X-Custom: 1

body
";
        let f = parse(text);
        let r = &f.requests[0];
        assert_eq!(r.name(), Some("login"));
        assert_eq!(r.directives.timeout, Some(Duration::from_secs(30)));
        assert!(r.directives.no_verify_ssl);
        assert!(r.directives.no_redirect);
        assert_eq!(r.headers, vec![("X-Custom".into(), "1".into())]);
        assert_eq!(r.body, Some(Body::Inline("body".into())));
    }

    #[test]
    fn body_from_file() {
        let f =
            parse("POST https://x.example\nContent-Type: application/json\n\n< ./payload.json\n");
        assert_eq!(
            f.requests[0].body,
            Some(Body::FromFile("./payload.json".into()))
        );
    }

    #[test]
    fn multiline_query() {
        let text =
            "GET https://x.example/search\n    ?q=rust\n    &page=2\nAccept: application/json\n";
        let f = parse(text);
        assert_eq!(f.requests[0].url, "https://x.example/search?q=rust&page=2");
        assert_eq!(f.requests[0].headers.len(), 1);
    }

    #[test]
    fn comments_ignored_and_empty_blocks_skipped() {
        let text = "# a comment\n// another\n\n###\n\n### Real\nGET https://x.example\n";
        let f = parse(text);
        assert_eq!(f.requests.len(), 1);
        assert_eq!(f.requests[0].title.as_deref(), Some("Real"));
    }

    #[test]
    fn duration_formats() {
        assert_eq!(parse_duration("30s"), Some(Duration::from_secs(30)));
        assert_eq!(parse_duration("2m"), Some(Duration::from_secs(120)));
        assert_eq!(parse_duration("500ms"), Some(Duration::from_millis(500)));
        assert_eq!(parse_duration("5"), Some(Duration::from_secs(5)));
        assert_eq!(parse_duration("junk"), None);
    }

    #[test]
    fn request_at_gap_returns_none_between_requests() {
        let f = parse("GET https://a.example\n");
        assert!(request_at(&f, 99).is_none());
    }
}
