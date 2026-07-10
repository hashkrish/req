//! `req send` — run one request without the TUI. Body goes to stdout
//! (pipe it to jq), the status summary goes to stderr.

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};

use crate::client;
use crate::config::Config;
use crate::env::{Environments, load_dotenv};
use crate::parser;
use crate::vars::{CaptureStore, VarContext};

pub struct SendArgs {
    pub file: PathBuf,
    pub name: Option<String>,
    pub env: Option<String>,
    pub include: bool,
    pub fail: bool,
}

/// Returns the process exit code.
pub fn send(args: SendArgs) -> Result<i32> {
    let text = std::fs::read_to_string(&args.file)
        .with_context(|| format!("cannot read {}", args.file.display()))?;
    let http = parser::parse(&text);
    if http.requests.is_empty() {
        bail!("no requests in {}", args.file.display());
    }

    let def = match &args.name {
        Some(name) => http
            .requests
            .iter()
            .find(|r| r.name() == Some(name.as_str()))
            .ok_or_else(|| {
                let available: Vec<&str> = http.requests.iter().filter_map(|r| r.name()).collect();
                anyhow!(
                    "no request named '{name}' (available: {})",
                    if available.is_empty() {
                        "none — add # @name or ### titles".to_string()
                    } else {
                        available.join(", ")
                    }
                )
            })?,
        None => &http.requests[0],
    };

    let project_dir = args
        .file
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()
        .unwrap_or_else(|_| PathBuf::from("."));
    let envs = Environments::load(&project_dir);
    let env_name = match &args.env {
        Some(e) => {
            if !envs.contains(e) {
                bail!("no environment '{e}' (have: {})", envs.names().join(", "));
            }
            Some(e.clone())
        }
        None => {
            let names = envs.names();
            (names.len() == 1).then(|| names[0].clone())
        }
    };
    let env_vars = envs.resolved(env_name.as_deref());
    let dotenv = load_dotenv(envs.dir.as_deref().unwrap_or(&project_dir));
    let captures = CaptureStore::default();
    let ctx = VarContext {
        file_vars: &http.variables,
        env_vars: &env_vars,
        captures: &captures,
        dotenv: &dotenv,
    };

    let mut def = def.clone();
    def.url = ctx.substitute(&def.url)?;
    for (k, v) in def.headers.iter_mut() {
        *k = ctx.substitute(k)?;
        *v = ctx.substitute(v)?;
    }
    if let Some(parser::Body::Inline(b)) = &mut def.body {
        *b = ctx.substitute(b)?;
    }

    let (config, _) = Config::load(&project_dir);
    let base_dir = args.file.parent().unwrap_or(Path::new("."));
    let prepared = client::prepare(&def, base_dir, &config)?;

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let resp = runtime.block_on(client::execute(prepared, None))?;

    eprintln!("{}", resp.status_summary());

    let mut out = std::io::stdout().lock();
    if args.include {
        writeln!(out, "{} {} {}", resp.version, resp.status, resp.reason)?;
        for (k, v) in &resp.headers {
            writeln!(out, "{k}: {v}")?;
        }
        writeln!(out)?;
    }
    out.write_all(&resp.body)?;
    if !resp.body.ends_with(b"\n") {
        writeln!(out)?;
    }

    Ok(if args.fail && resp.status >= 400 {
        22
    } else {
        0
    })
}
