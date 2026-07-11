//! `{{variable}}` substitution engine.
//!
//! Resolution order for `{{name}}`:
//! 1. `--var name=value` CLI overrides (headless send only)
//! 2. chained response captures (`login.response.body.$.token`)
//! 3. file-level `@name = value` variables
//! 4. the selected environment (with `$shared` merged underneath)
//! 5. `.env` file entries
//!
//! plus the `{{$...}}` builtins: `$uuid`, `$timestamp`, `$isoTimestamp`,
//! `$randomInt min max`, `$processEnv NAME`, `$dotenv NAME`.

use std::collections::HashMap;

use anyhow::{Result, anyhow};
use serde_json::Value;

use crate::client::ResponseData;

/// Responses of named requests executed this session, for chaining.
#[derive(Default)]
pub struct CaptureStore {
    responses: HashMap<String, ResponseData>,
}

impl CaptureStore {
    pub fn insert(&mut self, name: String, data: ResponseData) {
        self.responses.insert(name, data);
    }

    /// Resolve `name.response.body.$.token`-style references.
    fn resolve(&self, reference: &str) -> Option<Result<String>> {
        let (name, rest) = reference.split_once(".response.")?;
        let data = match self.responses.get(name) {
            Some(d) => d,
            None => {
                return Some(Err(anyhow!(
                    "no response captured for '{name}' (run the request named '{name}' first)"
                )));
            }
        };
        Some(resolve_response_path(data, rest, name))
    }
}

fn resolve_response_path(data: &ResponseData, path: &str, name: &str) -> Result<String> {
    if path == "status" {
        return Ok(data.status.to_string());
    }
    if let Some(header) = path.strip_prefix("headers.") {
        return data
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(header))
            .map(|(_, v)| v.clone())
            .ok_or_else(|| anyhow!("response '{name}' has no header '{header}'"));
    }
    if let Some(rest) = path.strip_prefix("body") {
        let body_text = String::from_utf8_lossy(&data.body);
        let rest = rest.trim_start_matches('.');
        if rest.is_empty() {
            return Ok(body_text.into_owned());
        }
        // JSONPath into the body: body.$.token or body.token
        let json: Value = serde_json::from_slice(&data.body)
            .map_err(|_| anyhow!("response body of '{name}' is not JSON"))?;
        let path = if rest.starts_with('$') {
            rest.to_string()
        } else {
            format!("$.{rest}")
        };
        use jsonpath_rust::JsonPath;
        let found = json
            .query(&path)
            .map_err(|e| anyhow!("bad JSONPath '{path}': {e}"))?;
        let first = found
            .first()
            .ok_or_else(|| anyhow!("JSONPath '{path}' matched nothing in '{name}'"))?;
        return Ok(json_to_string(first));
    }
    Err(anyhow!(
        "unknown response path '{path}' (use status, headers.X or body.$....)"
    ))
}

fn json_to_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

pub struct VarContext<'a> {
    /// Per-invocation `--var name=value` overrides; beat every other source.
    pub cli_vars: &'a HashMap<String, String>,
    pub file_vars: &'a [(String, String)],
    /// Selected environment with `$shared` already merged underneath.
    pub env_vars: &'a serde_json::Map<String, Value>,
    pub captures: &'a CaptureStore,
    pub dotenv: &'a HashMap<String, String>,
}

impl VarContext<'_> {
    /// Substitute every `{{...}}` in `text`. Errors name what's unresolvable.
    pub fn substitute(&self, text: &str) -> Result<String> {
        self.substitute_depth(text, 0)
    }

    fn substitute_depth(&self, text: &str, depth: u8) -> Result<String> {
        if depth > 8 {
            return Err(anyhow!("variable expansion too deep (cycle?)"));
        }
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(start) = rest.find("{{") {
            out.push_str(&rest[..start]);
            let after = &rest[start + 2..];
            let Some(end) = after.find("}}") else {
                out.push_str(&rest[start..]);
                return Ok(out);
            };
            let name = after[..end].trim();
            let value = self.lookup(name)?;
            // Values may themselves contain {{refs}} (file var -> env var).
            out.push_str(&self.substitute_depth(&value, depth + 1)?);
            rest = &after[end + 2..];
        }
        out.push_str(rest);
        Ok(out)
    }

    fn lookup(&self, name: &str) -> Result<String> {
        if let Some(builtin) = name.strip_prefix('$') {
            return builtin_var(builtin, self.dotenv);
        }
        if let Some(v) = self.cli_vars.get(name) {
            return Ok(v.clone());
        }
        if let Some(result) = self.captures.resolve(name) {
            return result;
        }
        if let Some((_, v)) = self.file_vars.iter().rev().find(|(k, _)| k == name) {
            return Ok(v.clone());
        }
        if let Some(v) = self.env_vars.get(name) {
            return Ok(json_to_string(v));
        }
        if let Some(v) = self.dotenv.get(name) {
            return Ok(v.clone());
        }
        Err(anyhow!("undefined variable '{{{{{name}}}}}'"))
    }
}

fn builtin_var(spec: &str, dotenv: &HashMap<String, String>) -> Result<String> {
    let mut parts = spec.split_whitespace();
    let kind = parts.next().unwrap_or_default();
    match kind {
        "uuid" | "guid" => Ok(uuid::Uuid::new_v4().to_string()),
        "timestamp" => Ok(jiff::Timestamp::now().as_second().to_string()),
        "isoTimestamp" | "datetime" => Ok(jiff::Timestamp::now().to_string()),
        "randomInt" => {
            let min: i64 = parts.next().unwrap_or("0").parse().unwrap_or(0);
            let max: i64 = parts.next().unwrap_or("1000").parse().unwrap_or(1000);
            let (lo, hi) = if min <= max { (min, max) } else { (max, min) };
            Ok(rand::random_range(lo..=hi).to_string())
        }
        "processEnv" => {
            let name = parts
                .next()
                .ok_or_else(|| anyhow!("usage: {{{{$processEnv NAME}}}}"))?;
            std::env::var(name).map_err(|_| anyhow!("process env '{name}' is not set"))
        }
        "dotenv" => {
            let name = parts
                .next()
                .ok_or_else(|| anyhow!("usage: {{{{$dotenv NAME}}}}"))?;
            dotenv
                .get(name)
                .cloned()
                .ok_or_else(|| anyhow!("'{name}' not found in .env"))
        }
        other => Err(anyhow!("unknown builtin '{{{{${other}}}}}'")),
    }
}

/// Minimal .env parser: KEY=VALUE lines, `#` comments, optional quotes.
pub fn parse_dotenv(text: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let k = k.trim();
        let mut v = v.trim();
        if (v.starts_with('"') && v.ends_with('"') && v.len() >= 2)
            || (v.starts_with('\'') && v.ends_with('\'') && v.len() >= 2)
        {
            v = &v[1..v.len() - 1];
        }
        if !k.is_empty() {
            map.insert(k.to_string(), v.to_string());
        }
    }
    map
}

#[cfg(test)]
mod tests {
    #![allow(clippy::field_reassign_with_default)]

    use super::*;
    use std::time::Duration;

    fn response(body: &str) -> ResponseData {
        ResponseData {
            status: 200,
            reason: "OK".into(),
            version: "HTTP/1.1".into(),
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: body.as_bytes().to_vec(),
            elapsed: Duration::from_millis(1),
        }
    }

    struct Fixture {
        cli_vars: HashMap<String, String>,
        file_vars: Vec<(String, String)>,
        env: serde_json::Map<String, Value>,
        captures: CaptureStore,
        dotenv: HashMap<String, String>,
    }

    impl Default for Fixture {
        fn default() -> Self {
            Self {
                cli_vars: HashMap::new(),
                file_vars: Vec::new(),
                env: serde_json::Map::new(),
                captures: CaptureStore::default(),
                dotenv: HashMap::new(),
            }
        }
    }

    impl Fixture {
        fn ctx(&self) -> VarContext<'_> {
            VarContext {
                cli_vars: &self.cli_vars,
                file_vars: &self.file_vars,
                env_vars: &self.env,
                captures: &self.captures,
                dotenv: &self.dotenv,
            }
        }
    }

    #[test]
    fn file_vars_and_env_vars() {
        let mut fx = Fixture::default();
        fx.file_vars = vec![("base".to_string(), "http://localhost:{{port}}".to_string())];
        fx.env.insert("port".into(), Value::Number(8080.into()));
        assert_eq!(
            fx.ctx().substitute("{{base}}/x").unwrap(),
            "http://localhost:8080/x"
        );
    }

    #[test]
    fn file_var_shadows_env() {
        let mut fx = Fixture::default();
        fx.file_vars = vec![("host".to_string(), "from-file".to_string())];
        fx.env
            .insert("host".into(), Value::String("from-env".into()));
        assert_eq!(fx.ctx().substitute("{{host}}").unwrap(), "from-file");
    }

    #[test]
    fn cli_var_shadows_file_and_env() {
        let mut fx = Fixture::default();
        fx.cli_vars.insert("host".into(), "from-cli".into());
        fx.file_vars = vec![("host".to_string(), "from-file".to_string())];
        fx.env
            .insert("host".into(), Value::String("from-env".into()));
        assert_eq!(fx.ctx().substitute("{{host}}").unwrap(), "from-cli");
    }

    #[test]
    fn cli_var_value_is_expanded() {
        let mut fx = Fixture::default();
        fx.cli_vars.insert("url".into(), "http://{{host}}".into());
        fx.env
            .insert("host".into(), Value::String("localhost".into()));
        assert_eq!(
            fx.ctx().substitute("{{url}}/x").unwrap(),
            "http://localhost/x"
        );
    }

    #[test]
    fn undefined_var_errors_with_name() {
        let fx = Fixture::default();
        let err = fx.ctx().substitute("{{nope}}").unwrap_err().to_string();
        assert!(err.contains("nope"), "{err}");
    }

    #[test]
    fn chained_body_jsonpath() {
        let mut fx = Fixture::default();
        fx.captures.insert(
            "login".into(),
            response(r#"{"token": "abc123", "user": {"id": 7}}"#),
        );
        let ctx = fx.ctx();
        assert_eq!(
            ctx.substitute("Bearer {{login.response.body.$.token}}")
                .unwrap(),
            "Bearer abc123"
        );
        assert_eq!(
            ctx.substitute("{{login.response.body.user.id}}").unwrap(),
            "7"
        );
        assert_eq!(ctx.substitute("{{login.response.status}}").unwrap(), "200");
        assert_eq!(
            ctx.substitute("{{login.response.headers.content-type}}")
                .unwrap(),
            "application/json"
        );
    }

    #[test]
    fn chained_missing_request_names_it() {
        let fx = Fixture::default();
        let err = fx
            .ctx()
            .substitute("{{login.response.body.$.token}}")
            .unwrap_err()
            .to_string();
        assert!(err.contains("login"), "{err}");
    }

    #[test]
    fn builtins() {
        let fx = Fixture::default();
        let ctx = fx.ctx();
        let uuid = ctx.substitute("{{$uuid}}").unwrap();
        assert_eq!(uuid.len(), 36);
        let ts: i64 = ctx.substitute("{{$timestamp}}").unwrap().parse().unwrap();
        assert!(ts > 1_600_000_000);
        let n: i64 = ctx
            .substitute("{{$randomInt 5 10}}")
            .unwrap()
            .parse()
            .unwrap();
        assert!((5..=10).contains(&n));
    }

    #[test]
    fn dotenv_parsing_and_lookup() {
        let mut fx = Fixture::default();
        fx.dotenv = parse_dotenv("# comment\nexport API_KEY=\"sk-123\"\nHOST=localhost\nBAD\n");
        assert_eq!(fx.dotenv.get("API_KEY").unwrap(), "sk-123");
        assert_eq!(fx.dotenv.get("HOST").unwrap(), "localhost");
        let ctx = fx.ctx();
        assert_eq!(ctx.substitute("{{$dotenv API_KEY}}").unwrap(), "sk-123");
        // bare {{HOST}} also falls through to dotenv
        assert_eq!(ctx.substitute("{{HOST}}").unwrap(), "localhost");
    }

    #[test]
    fn expansion_cycle_detected() {
        let mut fx = Fixture::default();
        fx.file_vars = vec![
            ("a".to_string(), "{{b}}".to_string()),
            ("b".to_string(), "{{a}}".to_string()),
        ];
        assert!(fx.ctx().substitute("{{a}}").is_err());
    }
}
