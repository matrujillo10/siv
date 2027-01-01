pub mod comparison;
pub mod error;
pub mod extractor;
pub mod fingerprint;
mod git;
pub mod ingest;
mod schema;
pub mod store;
mod temporal;
pub use temporal::{SnapshotCandidate, TemporalSnapshot};
pub mod walk;

pub use error::{Result, StoreError};
pub use extractor::{
    ExtractorPreflight, ExtractorRunStats, ExtractorSchema, HOST_CACHE_SEMANTICS_GENERATION,
    PreparedExtractor, execute_prepared_extractor, hash_file_streaming, prepare_cli_extractor,
    prepare_cli_extractor_for_verifier, resolve_extractor_program, run_cli_extractor,
    validate_extractor_targets,
};
pub use fingerprint::{dependency_fingerprint, fingerprint_package_dir, sha256_hex};
pub use ingest::{IngestStats, ingest_jsonl, parse_jsonl};
pub use store::{
    CACHE_SCHEMA_VERSION, FactStore, FactStoreStats, RawEntity, RawRelation, compute_dir_hash,
    compute_dir_hash_filtered, compute_file_hash, hash_scope_files, scope_files_filtered,
    scope_files_filtered_in_project,
};
pub use walk::{
    FilePatterns, matches_file_patterns, walk_scope_files, walk_scope_files_in_project,
    walk_target_files,
};
