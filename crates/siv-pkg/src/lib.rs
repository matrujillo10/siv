pub mod binder;
mod binding_sources;
pub use binding_sources::{BindingSources, BoundSource};
mod docs;
pub use docs::package_doc_path;
pub mod error;
pub mod loader;
mod snapshot;

pub use binder::flatten_binder;
pub use error::{PkgError, Result};
pub use loader::{
    LoadedBackend, LoadedExtractor, LoadedPreset, LoadedProject, LoadedRuleset, PackageOrigin,
    detect_package_kind, load_extractor_package, load_project, load_ruleset_package,
};
