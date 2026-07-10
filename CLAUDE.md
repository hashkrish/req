# CLAUDE.md — req (http-client-tui)

`req` is a minimal, restclient.el-style terminal HTTP client: plain `.http`
files are the source of truth, the TUI is a vim editor + runner around them.
These rules are strict. Follow them; when a task conflicts with them, stop
and ask instead of working around them.

## Non-negotiable design rules

1. **Minimal wins.** No feature ships unless it serves the everyday flow
   (open file → Enter → read response → tweak → Enter). Reject collections
   databases, mouse-driven UI, panels that demand configuration, or anything
   Postman-shaped. When in doubt, leave it out.
2. **Plain text is the source of truth.** All request state must live in
   `.http` files compatible with restclient.el / VS Code REST Client /
   IntelliJ conventions. Never invent a proprietary storage format; never
   write app state into the user's `.http` files.
3. **Keystroke budget.** Every frequent action stays reachable in ≤2
   keystrokes from normal mode. New bindings must not shadow real vim
   motions; app chords (`g?`, `]]`, `[[`, `yc`) go through the pending-key
   buffer in `app.rs` and unmatched chords MUST be replayed into edtui.
4. **Terminal palette only.** UI colors come from the 16 ANSI colors
   (`Color::Blue` etc.), never RGB. Syntax highlighting is our hand-rolled
   lexer in `src/ui/highlight.rs` via edtui `state.highlights` — do not
   reintroduce syntect or themed RGB output.
5. **The editor widget is edtui** (`default-features = false,
   features = ["arboard"]`). Do not swap it, fork it, or add another text
   widget without explicit approval. The wrapper in `src/editor.rs` is the
   only place allowed to touch edtui internals.
6. **The UI never blocks.** Network work runs on the tokio runtime via
   `spawn`; results come back over the mpsc channel drained in the event
   loop. Anything >50ms off the render path. Esc must always cancel.
7. **Errors are messages, not crashes.** The TUI must always start and never
   panic on user input: bad config, malformed env JSON, unparsable buffers
   degrade to a status-line message. `unwrap`/`expect` are allowed only where
   invariants make failure impossible — justify each one.
8. **Compatibility is one-directional.** We may support a *subset* of the
   VS Code REST Client format, never an incompatible superset. New directives
   use the existing `# @name value` comment shape.

## Hard workflow rules

- **Always** run `cargo build` before driving the TUI binary — `cargo test`
  does NOT rebuild `target/debug/req`; testing a stale binary has burned this
  project twice.
- Before declaring any change done: `cargo fmt`, `cargo clippy --all-targets`
  (zero warnings), `cargo test` (all green). No exceptions.
- New parser/substitution/curl/config behavior requires unit tests in the
  same file; new CLI behavior requires an integration test in
  `tests/headless.rs` (axum server, no external network — tests must pass
  offline).
- TUI changes must be verified in a real pty (pyte harness pattern:
  `tuitest.py` + `testserver.py`, recreate in the session scratchpad if
  missing). Pty gotchas: send `<esc>` as its own key batch (ESC+char in one
  write parses as Alt+char) and allow ~1s startup drain before the first key.
- Never commit or push unless explicitly asked.
- Do not add dependencies casually. Each new crate needs a reason a stdlib
  or existing-dep solution can't cover; prefer hand-rolling small things
  (the `.http` parser, `.env` parser, curl tokenizer are deliberate examples).

## Code conventions

- Modules stay single-purpose: `parser` (format), `vars` (substitution),
  `client` (HTTP), `env`/`config` (settings), `history`, `curl`, `headless`
  (CLI), `app` (state + key dispatch), `ui/*` (rendering only). Rendering
  code never mutates app state; key handling never draws.
- Columns in highlights and cursor math are **char indices**, not bytes
  (edtui buffers are `Vec<Vec<char>>`). Any string slicing near buffer or
  body truncation must respect `is_char_boundary`.
- User-facing strings are lowercase, terse, and actionable
  (`no request under cursor`, `:q! to override`). Status messages name the
  request label, not internal identifiers.
- Comments explain constraints and non-obvious "why", never narrate the code.
- One cookie jar per session (`Arc<Jar>` in `App`); reqwest clients are
  built per request on purpose — per-request directives depend on it.

## Scope guardrails

Planned-but-not-built (fine to propose, ask first): `.` repeat and `f`/`t`
motions, multipart bodies, filterable history, GraphQL helpers.
Out of scope permanently unless the owner says otherwise: accounts/sync,
plugins, scripting hooks, request collections UI, mouse support.
