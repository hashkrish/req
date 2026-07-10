//! Environment files (VS Code REST Client compatible).
//!
//! `http-client.env.json` next to the .http file (searched upward), with an
//! optional `http-client.env.json.user` overlay for secrets (gitignore it):
//!
//! ```json
//! { "$shared": { "api_version": "v2" },
//!   "local":   { "base_url": "http://localhost:8080" } }
//! ```

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

pub const ENV_FILE: &str = "http-client.env.json";
pub const USER_ENV_FILE: &str = "http-client.env.json.user";
const SHARED: &str = "$shared";

#[derive(Default)]
pub struct Environments {
    /// Raw env name -> variables, as loaded ($shared kept separately).
    envs: BTreeMap<String, Map<String, Value>>,
    shared: Map<String, Value>,
    /// Directory the env file was found in (also anchors .env and state).
    pub dir: Option<PathBuf>,
}

impl Environments {
    /// Search `start_dir` and its ancestors for env files.
    pub fn load(start_dir: &Path) -> Self {
        let mut result = Self::default();
        for dir in start_dir.ancestors() {
            let base = dir.join(ENV_FILE);
            let user = dir.join(USER_ENV_FILE);
            if base.exists() || user.exists() {
                for path in [&base, &user] {
                    if let Ok(text) = std::fs::read_to_string(path) {
                        result.merge_file(&text);
                    }
                }
                result.dir = Some(dir.to_path_buf());
                break;
            }
        }
        result
    }

    #[cfg(test)]
    pub fn from_json(text: &str) -> Self {
        let mut result = Self::default();
        result.merge_file(text);
        result
    }

    fn merge_file(&mut self, text: &str) {
        let Ok(Value::Object(root)) = serde_json::from_str::<Value>(text) else {
            return;
        };
        for (env_name, vars) in root {
            let Value::Object(vars) = vars else { continue };
            let target = if env_name == SHARED {
                &mut self.shared
            } else {
                self.envs.entry(env_name).or_default()
            };
            for (k, v) in vars {
                target.insert(k, v); // later files (user overlay) win
            }
        }
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.envs.is_empty()
    }

    pub fn names(&self) -> Vec<String> {
        self.envs.keys().cloned().collect()
    }

    pub fn contains(&self, name: &str) -> bool {
        self.envs.contains_key(name)
    }

    /// Variables for `name` with `$shared` merged underneath.
    /// `None` env yields just the shared block.
    pub fn resolved(&self, name: Option<&str>) -> Map<String, Value> {
        let mut out = self.shared.clone();
        if let Some(vars) = name.and_then(|n| self.envs.get(n)) {
            for (k, v) in vars {
                out.insert(k.clone(), v.clone());
            }
        }
        out
    }
}

/// Last-used environment per project directory, so tomorrow's session starts
/// where today's ended. Stored in the platform state dir.
pub struct EnvState {
    path: PathBuf,
}

impl EnvState {
    pub fn new() -> Option<Self> {
        let dir = dirs::state_dir().or_else(dirs::data_local_dir)?.join("req");
        Some(Self {
            path: dir.join("state.json"),
        })
    }

    fn read(&self) -> Map<String, Value> {
        std::fs::read_to_string(&self.path)
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default()
    }

    pub fn last_env(&self, project_dir: &Path) -> Option<String> {
        let key = project_dir.to_string_lossy().into_owned();
        self.read()
            .get(&key)?
            .get("env")?
            .as_str()
            .map(str::to_string)
    }

    pub fn save_last_env(&self, project_dir: &Path, env: &str) {
        let mut root = self.read();
        let key = project_dir.to_string_lossy().into_owned();
        root.insert(key, serde_json::json!({ "env": env }));
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(text) = serde_json::to_string_pretty(&Value::Object(root)) {
            let _ = std::fs::write(&self.path, text);
        }
    }
}

/// Load `.env` from `dir` (the env-file directory or the .http file's dir).
pub fn load_dotenv(dir: &Path) -> std::collections::HashMap<String, String> {
    std::fs::read_to_string(dir.join(".env"))
        .map(|t| crate::vars::parse_dotenv(&t))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_merges_under_selected() {
        let envs = Environments::from_json(
            r#"{ "$shared": {"v": "1", "common": "c"},
                 "local": {"v": "2", "host": "localhost"} }"#,
        );
        let vars = envs.resolved(Some("local"));
        assert_eq!(vars.get("v").unwrap(), "2");
        assert_eq!(vars.get("common").unwrap(), "c");
        assert_eq!(vars.get("host").unwrap(), "localhost");
        assert_eq!(envs.names(), vec!["local".to_string()]);
    }

    #[test]
    fn no_env_selected_still_gets_shared() {
        let envs = Environments::from_json(r#"{ "$shared": {"a": "1"}, "x": {} }"#);
        assert_eq!(envs.resolved(None).get("a").unwrap(), "1");
    }

    #[test]
    fn malformed_json_is_ignored() {
        let envs = Environments::from_json("not json");
        assert!(envs.is_empty());
    }
}
