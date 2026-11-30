# vexil-ui

The Vexil admin UI: Leptos 0.8, client-side rendered, built with Trunk to WASM, embedded into the `vexil` binary. It talks only to the Admin API (`/admin/api/v1`), the same API people and agents use. Spec: [docs/design/07-admin-ui.md](../../docs/design/07-admin-ui.md). The visual source is the design boards; `style/ds.css` and `style/vx.css` are ported from them unchanged.

```bash
rustup target add wasm32-unknown-unknown
# Every screen with in-browser fixture data, no backend (sign in: any email, password "vexil", code 123456):
trunk serve --features mock --port 8082
# Against a real backend on :8081 (Trunk proxies /admin/api/):
trunk serve --port 8082
# Release bundle into crates/vexil-ui/dist (embedded by crates/vexil):
trunk build --release
```

The mock backend (`src/api/mock.rs`) enforces the signed-in role's permissions, so the Owner / Editor / Toggler / Viewer variants render as they would against the API. Switch roles with the "Mock · sign in as" select at the bottom of the side menu.

| Path | Screen |
|---|---|
| `src/pages/flags.rs` | Flags matrix, protected-change dialog, multi-cell / cross-project change, undo toast |
| `src/pages/create_flag.rs` | Create flag (and the blocked panel for Toggler/Viewer) |
| `src/pages/flag_page.rs` | Flag page: state per env, value editor, segment and identity overrides, history |
| `src/pages/segments.rs` | Segment editor with live match preview (`src/preview.rs`) |
| `src/pages/evaluate.rs` | What does identity X see, with reasons and the wire response |
| `src/pages/audit.rs` · `stale.rs` · `environments.rs` | Audit log, stale flags, environments and keys |
| `src/pages/members.rs` · `tokens.rs` · `import.rs` | Members and roles, API tokens and service accounts, import from Flagsmith |
| `src/pages/login.rs` · `security.rs` | Sign in with optional 2FA, accept invite, account security |
