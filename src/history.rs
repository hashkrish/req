//! Request history: append-only JSONL, one file per project, in the
//! platform data dir. Every executed request lands here with enough of the
//! resolved request to re-run or export it later.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::client::{PreparedRequest, ResponseData};

/// Rotate when the file outgrows this; the newest half survives.
const MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;
/// Stored request bodies are capped; history is a log, not a blob store.
const MAX_BODY_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry {
    pub at: String,
    pub label: String,
    pub env: Option<String>,
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    /// UTF-8 request body, truncated to MAX_BODY_BYTES; None if absent/binary.
    pub body: Option<String>,
    pub status: u16,
    pub elapsed_ms: u64,
    pub response_bytes: usize,
}

impl Entry {
    pub fn new(req: &PreparedRequest, resp: &ResponseData, env: Option<&str>) -> Self {
        let body = req.body.as_ref().and_then(|b| {
            let s = std::str::from_utf8(b).ok()?;
            let mut cut = s.len().min(MAX_BODY_BYTES);
            while cut > 0 && !s.is_char_boundary(cut) {
                cut -= 1;
            }
            Some(s[..cut].to_string())
        });
        Self {
            at: jiff::Zoned::now().strftime("%Y-%m-%d %H:%M:%S").to_string(),
            label: req.label.clone(),
            env: env.map(str::to_string),
            method: req.method.clone(),
            url: req.url.clone(),
            headers: req.headers.clone(),
            body,
            status: resp.status,
            elapsed_ms: resp.elapsed.as_millis() as u64,
            response_bytes: resp.body.len(),
        }
    }

    /// One-line summary for the history list.
    pub fn summary(&self) -> String {
        // Show time-of-day only; the date is rarely what you scan for.
        let time = self.at.split_whitespace().nth(1).unwrap_or(&self.at);
        format!(
            "{time}  {:>3}  {:<4} {}  ({}ms)",
            self.status, self.method, self.url, self.elapsed_ms
        )
    }

    /// Rebuild a sendable request; connection options come from the current
    /// config, not from when the entry was recorded.
    pub fn to_prepared(&self, config: &crate::config::Config) -> PreparedRequest {
        PreparedRequest {
            label: self.label.clone(),
            method: self.method.clone(),
            url: self.url.clone(),
            headers: self.headers.clone(),
            body: self.body.as_ref().map(|b| b.clone().into_bytes()),
            timeout: config.timeout,
            follow_redirects: config.follow_redirects,
            verify_tls: config.verify_tls,
            use_cookie_jar: config.cookie_jar,
            proxy: config.proxy.clone(),
        }
    }
}

pub struct History {
    path: PathBuf,
}

impl History {
    /// History file for a project, keyed by a hash of its absolute path.
    pub fn for_project(project_dir: &Path) -> Option<Self> {
        use sha2::{Digest, Sha256};
        let dir = dirs::data_local_dir()?.join("req").join("history");
        let digest = Sha256::digest(project_dir.to_string_lossy().as_bytes());
        let name = format!("{:x}", digest);
        Some(Self {
            path: dir.join(format!("{}.jsonl", &name[..16])),
        })
    }

    #[cfg(test)]
    pub fn at_path(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn append(&self, entry: &Entry) {
        let Ok(line) = serde_json::to_string(entry) else {
            return;
        };
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        {
            let _ = writeln!(f, "{line}");
        }
        self.rotate_if_needed();
    }

    /// Newest first.
    pub fn load(&self) -> Vec<Entry> {
        let Ok(text) = std::fs::read_to_string(&self.path) else {
            return Vec::new();
        };
        let mut entries: Vec<Entry> = text
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect();
        entries.reverse();
        entries
    }

    fn rotate_if_needed(&self) {
        let Ok(meta) = std::fs::metadata(&self.path) else {
            return;
        };
        if meta.len() <= MAX_FILE_BYTES {
            return;
        }
        let Ok(text) = std::fs::read_to_string(&self.path) else {
            return;
        };
        let lines: Vec<&str> = text.lines().collect();
        let keep = &lines[lines.len() / 2..];
        let _ = std::fs::write(&self.path, format!("{}\n", keep.join("\n")));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn prepared() -> PreparedRequest {
        PreparedRequest {
            label: "login".into(),
            method: "POST".into(),
            url: "http://localhost:3000/login".into(),
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: Some(b"{}".to_vec()),
            timeout: Duration::from_secs(30),
            follow_redirects: true,
            verify_tls: true,
            use_cookie_jar: true,
            proxy: None,
        }
    }

    fn resp() -> ResponseData {
        ResponseData {
            status: 201,
            reason: "Created".into(),
            version: "HTTP/1.1".into(),
            headers: vec![],
            body: b"ok".to_vec(),
            elapsed: Duration::from_millis(42),
        }
    }

    #[test]
    fn append_load_roundtrip() {
        let dir = std::env::temp_dir().join(format!("req-hist-test-{}", std::process::id()));
        let h = History::at_path(dir.join("h.jsonl"));
        h.append(&Entry::new(&prepared(), &resp(), Some("local")));
        h.append(&Entry::new(&prepared(), &resp(), None));
        let entries = h.load();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].env, None); // newest first
        assert_eq!(entries[1].env.as_deref(), Some("local"));
        assert_eq!(entries[1].status, 201);
        assert_eq!(entries[1].elapsed_ms, 42);
        let p = entries[1].to_prepared(&crate::config::Config::default());
        assert_eq!(p.method, "POST");
        assert_eq!(p.body.as_deref(), Some(b"{}".as_slice()));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn summary_is_scannable() {
        let e = Entry::new(&prepared(), &resp(), Some("local"));
        let s = e.summary();
        assert!(s.contains("201"), "{s}");
        assert!(s.contains("POST"), "{s}");
        assert!(s.contains("42ms"), "{s}");
    }
}
