//! Configuration: `~/.config/req/config.toml` overridden by `./req.toml`
//! in the project, overridden per request by `# @directives`.
//!
//! ```toml
//! timeout = "30s"            # request timeout ("500ms", "2m", plain seconds)
//! follow_redirects = true
//! verify_tls = true          # false: accept self-signed certs everywhere
//! cookie_jar = true          # keep cookies across requests in a session
//! proxy = ""                 # explicit proxy url; HTTP(S)_PROXY env respected by default
//!
//! [default_headers]
//! User-Agent = "req"
//! ```

use std::path::Path;
use std::time::Duration;

use serde::Deserialize;

pub const PROJECT_CONFIG: &str = "req.toml";

/// On-disk shape; every field optional so files can be sparse.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    timeout: Option<String>,
    follow_redirects: Option<bool>,
    verify_tls: Option<bool>,
    cookie_jar: Option<bool>,
    proxy: Option<String>,
    #[serde(default)]
    default_headers: Vec2<String>,
}

/// toml tables deserialize naturally into a map; keep insertion order simple.
type Vec2<T> = std::collections::BTreeMap<T, T>;

/// Effective configuration after merging global <- project.
#[derive(Debug, Clone)]
pub struct Config {
    pub timeout: Duration,
    pub follow_redirects: bool,
    pub verify_tls: bool,
    pub cookie_jar: bool,
    pub proxy: Option<String>,
    pub default_headers: Vec<(String, String)>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(30),
            follow_redirects: true,
            verify_tls: true,
            cookie_jar: true,
            proxy: None,
            default_headers: Vec::new(),
        }
    }
}

impl Config {
    /// Load global config then overlay the project one from `project_dir`.
    /// Returns the config plus any parse warnings (bad files are skipped,
    /// not fatal — the tool must always start).
    pub fn load(project_dir: &Path) -> (Self, Vec<String>) {
        let mut config = Config::default();
        let mut warnings = Vec::new();

        let global = dirs::config_dir().map(|d| d.join("req").join("config.toml"));
        let project = project_dir.join(PROJECT_CONFIG);
        for path in global.iter().chain(std::iter::once(&project)) {
            let Ok(text) = std::fs::read_to_string(path) else {
                continue;
            };
            match toml::from_str::<RawConfig>(&text) {
                Ok(raw) => config.apply(&raw, &mut warnings),
                Err(e) => warnings.push(format!("{}: {e}", path.display())),
            }
        }
        (config, warnings)
    }

    #[cfg(test)]
    pub fn from_toml(text: &str) -> Result<Self, toml::de::Error> {
        let raw: RawConfig = toml::from_str(text)?;
        let mut config = Config::default();
        let mut warnings = Vec::new();
        config.apply(&raw, &mut warnings);
        Ok(config)
    }

    fn apply(&mut self, raw: &RawConfig, warnings: &mut Vec<String>) {
        if let Some(t) = &raw.timeout {
            match crate::parser::parse_duration(t) {
                Some(d) => self.timeout = d,
                None => warnings.push(format!("bad timeout '{t}' (use 30s, 2m, 500ms)")),
            }
        }
        if let Some(v) = raw.follow_redirects {
            self.follow_redirects = v;
        }
        if let Some(v) = raw.verify_tls {
            self.verify_tls = v;
        }
        if let Some(v) = raw.cookie_jar {
            self.cookie_jar = v;
        }
        if let Some(p) = &raw.proxy {
            self.proxy = (!p.trim().is_empty()).then(|| p.trim().to_string());
        }
        for (k, v) in &raw.default_headers {
            // project header replaces a global one of the same name
            self.default_headers
                .retain(|(name, _)| !name.eq_ignore_ascii_case(k));
            self.default_headers.push((k.clone(), v.clone()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_when_empty() {
        let c = Config::from_toml("").unwrap();
        assert_eq!(c.timeout, Duration::from_secs(30));
        assert!(c.verify_tls);
        assert!(c.cookie_jar);
        assert!(c.proxy.is_none());
    }

    #[test]
    fn full_config_parses() {
        let c = Config::from_toml(
            r#"
timeout = "5s"
follow_redirects = false
verify_tls = false
cookie_jar = false
proxy = "http://localhost:8888"

[default_headers]
User-Agent = "req/test"
X-Team = "platform"
"#,
        )
        .unwrap();
        assert_eq!(c.timeout, Duration::from_secs(5));
        assert!(!c.follow_redirects);
        assert!(!c.verify_tls);
        assert!(!c.cookie_jar);
        assert_eq!(c.proxy.as_deref(), Some("http://localhost:8888"));
        assert_eq!(c.default_headers.len(), 2);
    }

    #[test]
    fn unknown_keys_rejected() {
        assert!(Config::from_toml("no_such_option = 1").is_err());
    }
}
