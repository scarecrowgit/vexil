//! Vexil admin UI: Leptos 0.8, client-side rendered, built with Trunk, embedded into the `vexil`
//! binary. Talks only to the Admin API (`/admin/api/v1`), the same API people and agents use.

mod api;
mod app;
mod ds;
mod pages;
mod preview;
mod state;
mod util;

fn main() {
    console_error_panic_hook::set_once();
    leptos::mount::mount_to_body(app::App);
}
