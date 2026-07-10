//! curl import/export.
//!
//! Export renders a resolved request as a shareable `curl` command.
//! Import parses a pasted `curl` command into a .http request block.

use anyhow::{Result, bail};

use crate::client::PreparedRequest;

/// Render a prepared (variables already substituted) request as curl.
pub fn to_curl(req: &PreparedRequest) -> String {
    let mut parts: Vec<String> = vec!["curl".into()];
    if req.method != "GET" {
        parts.push("-X".into());
        parts.push(req.method.clone());
    }
    if !req.verify_tls {
        parts.push("-k".into());
    }
    if req.follow_redirects {
        parts.push("-L".into());
    }
    for (k, v) in &req.headers {
        parts.push("-H".into());
        parts.push(shell_quote(&format!("{k}: {v}")));
    }
    if let Some(body) = &req.body {
        parts.push("--data-raw".into());
        parts.push(shell_quote(&String::from_utf8_lossy(body)));
    }
    let url = if req.url.contains("://") {
        req.url.clone()
    } else {
        format!("http://{}", req.url)
    };
    parts.push(shell_quote(&url));
    parts.join(" ")
}

fn shell_quote(s: &str) -> String {
    if !s.is_empty()
        && s.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(
                    c,
                    '-' | '_' | '.' | '/' | ':' | '@' | '=' | '?' | '&' | '%' | '~' | '+'
                )
        })
    {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Parse a curl command line into a .http request block.
pub fn from_curl(command: &str) -> Result<String> {
    let tokens = tokenize(command)?;
    let mut it = tokens.into_iter().peekable();

    match it.next().as_deref() {
        Some("curl") => {}
        _ => bail!("not a curl command"),
    }

    let mut method: Option<String> = None;
    let mut url: Option<String> = None;
    let mut headers: Vec<(String, String)> = Vec::new();
    let mut body: Option<String> = None;
    let mut insecure = false;
    let mut has_data = false;

    while let Some(tok) = it.next() {
        let take = |name: &str, it: &mut std::iter::Peekable<std::vec::IntoIter<String>>| {
            it.next()
                .ok_or_else(|| anyhow::anyhow!("{name} needs a value"))
        };
        match tok.as_str() {
            "-X" | "--request" => method = Some(take("-X", &mut it)?.to_ascii_uppercase()),
            "-H" | "--header" => {
                let h = take("-H", &mut it)?;
                if let Some((k, v)) = h.split_once(':') {
                    headers.push((k.trim().to_string(), v.trim().to_string()));
                }
            }
            "-d" | "--data" | "--data-raw" | "--data-binary" | "--data-ascii" => {
                body = Some(take("-d", &mut it)?);
                has_data = true;
            }
            "--json" => {
                body = Some(take("--json", &mut it)?);
                has_data = true;
                if !headers
                    .iter()
                    .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
                {
                    headers.push(("Content-Type".into(), "application/json".into()));
                }
            }
            "-u" | "--user" => {
                use base64::Engine as _;
                let creds = take("-u", &mut it)?;
                let encoded = base64::engine::general_purpose::STANDARD.encode(creds.as_bytes());
                headers.push(("Authorization".into(), format!("Basic {encoded}")));
            }
            "-b" | "--cookie" => {
                let c = take("-b", &mut it)?;
                headers.push(("Cookie".into(), c));
            }
            "-A" | "--user-agent" => {
                let ua = take("-A", &mut it)?;
                headers.push(("User-Agent".into(), ua));
            }
            "-e" | "--referer" => {
                let r = take("-e", &mut it)?;
                headers.push(("Referer".into(), r));
            }
            "--url" => url = Some(take("--url", &mut it)?),
            "-k" | "--insecure" => insecure = true,
            "-F" | "--form" => bail!("multipart (-F) is not supported"),
            // Common no-value flags safe to ignore.
            "-L" | "--location" | "--compressed" | "-s" | "--silent" | "-v" | "--verbose"
            | "-i" | "--include" | "-f" | "--fail" | "-g" | "--globoff" => {}
            // Value flags safe to ignore.
            "-o" | "--output" | "-m" | "--max-time" | "--connect-timeout" | "-x" | "--proxy" => {
                let _ = it.next();
            }
            t if t.starts_with('-') => {
                // Unknown flag: skip a value if one follows and isn't a URL-ish arg.
                if let Some(next) = it.peek()
                    && !next.starts_with('-')
                    && !next.contains("://")
                {
                    let _ = it.next();
                }
            }
            t => url = Some(t.to_string()),
        }
    }

    let Some(url) = url else {
        bail!("no url found in curl command")
    };
    let method = method.unwrap_or_else(|| {
        if has_data {
            "POST".into()
        } else {
            "GET".into()
        }
    });

    let mut out = String::new();
    if insecure {
        out.push_str("# @no-verify-ssl\n");
    }
    out.push_str(&format!("{method} {url}\n"));
    for (k, v) in &headers {
        out.push_str(&format!("{k}: {v}\n"));
    }
    if let Some(body) = body {
        out.push('\n');
        // Pretty-print JSON bodies so the block is editable.
        match serde_json::from_str::<serde_json::Value>(&body) {
            Ok(v) => out.push_str(&serde_json::to_string_pretty(&v).unwrap_or(body)),
            Err(_) => out.push_str(&body),
        }
        out.push('\n');
    }
    Ok(out)
}

/// Shell-style tokenizer: whitespace-separated, single/double quotes,
/// backslash escapes outside single quotes, line continuations.
fn tokenize(s: &str) -> Result<Vec<String>> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut chars = s.chars().peekable();

    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                in_token = true;
                for c in chars.by_ref() {
                    if c == '\'' {
                        break;
                    }
                    current.push(c);
                }
            }
            '"' => {
                in_token = true;
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' => {
                            if let Some(&n) = chars.peek() {
                                if matches!(n, '"' | '\\' | '$' | '`') {
                                    current.push(chars.next().unwrap());
                                } else {
                                    current.push('\\');
                                }
                            }
                        }
                        c => current.push(c),
                    }
                }
            }
            '\\' => match chars.next() {
                Some('\n') | None => {} // line continuation
                Some(c) => {
                    in_token = true;
                    current.push(c);
                }
            },
            c if c.is_whitespace() => {
                if in_token {
                    tokens.push(std::mem::take(&mut current));
                    in_token = false;
                }
            }
            c => {
                in_token = true;
                current.push(c);
            }
        }
    }
    if in_token {
        tokens.push(current);
    }
    Ok(tokens)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn prepared(method: &str, url: &str) -> PreparedRequest {
        PreparedRequest {
            label: "t".into(),
            method: method.into(),
            url: url.into(),
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: Some(br#"{"a": 1}"#.to_vec()),
            timeout: Duration::from_secs(30),
            follow_redirects: false,
            verify_tls: true,
            use_cookie_jar: true,
            proxy: None,
        }
    }

    #[test]
    fn export_post_json() {
        let c = to_curl(&prepared("POST", "localhost:3000/api"));
        assert_eq!(
            c,
            "curl -X POST -H 'Content-Type: application/json' --data-raw '{\"a\": 1}' http://localhost:3000/api"
        );
    }

    #[test]
    fn import_basic() {
        let block = from_curl("curl -X POST -H 'Content-Type: application/json' --data-raw '{\"a\":1}' https://x.example/api").unwrap();
        assert!(block.starts_with("POST https://x.example/api\n"));
        assert!(block.contains("Content-Type: application/json"));
        assert!(block.contains("\"a\": 1"));
    }

    #[test]
    fn import_data_implies_post() {
        let block = from_curl("curl https://x.example -d 'k=v'").unwrap();
        assert!(block.starts_with("POST https://x.example\n"), "{block}");
        assert!(block.ends_with("\nk=v\n"), "{block}");
    }

    #[test]
    fn import_insecure_and_basic_auth() {
        let block = from_curl("curl -k -u admin:pw https://localhost:8443/x").unwrap();
        assert!(block.starts_with("# @no-verify-ssl\n"), "{block}");
        assert!(
            block.contains("Authorization: Basic YWRtaW46cHc="),
            "{block}"
        );
    }

    #[test]
    fn import_double_quotes_and_continuation() {
        let block = from_curl("curl \\\n  -H \"X-Key: abc\" \\\n  \"https://x.example/a?b=c&d=e\"")
            .unwrap();
        assert!(block.contains("GET https://x.example/a?b=c&d=e"), "{block}");
        assert!(block.contains("X-Key: abc"), "{block}");
    }

    #[test]
    fn import_rejects_non_curl() {
        assert!(from_curl("wget https://x.example").is_err());
        assert!(from_curl("curl").is_err());
    }

    #[test]
    fn roundtrip() {
        let block = from_curl(&to_curl(&prepared("PUT", "https://api.example/v1/thing"))).unwrap();
        assert!(
            block.starts_with("PUT https://api.example/v1/thing"),
            "{block}"
        );
    }
}
