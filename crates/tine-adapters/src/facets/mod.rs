//! Built-in facets. Shared behaviour lives in small helpers that facets compose.

mod go;
mod js;
mod py;
mod swift;

use crate::Facet;

pub use go::{GoMod, GoToolchain};
pub use js::{Next, Node, Npm, Pnpm};
pub use py::{Pip, Python, Uv};
pub use swift::{SwiftPm, SwiftToolchain};

/// The static registry. Adding a facet = adding a type and one line here.
pub fn registry() -> &'static [&'static dyn Facet] {
    static R: &[&dyn Facet] = &[
        &Python,
        &Uv,
        &Pip,
        &Node,
        &Npm,
        &Pnpm,
        &Next,
        &GoToolchain,
        &GoMod,
        &SwiftToolchain,
        &SwiftPm,
    ];
    R
}

pub(crate) fn exists(root: &std::path::Path, f: &str) -> bool {
    root.join(f).exists()
}

pub(crate) fn first_existing(root: &std::path::Path, names: &[&str]) -> Option<String> {
    names
        .iter()
        .find(|n| exists(root, n))
        .map(|s| s.to_string())
}
