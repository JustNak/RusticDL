pub mod bandwidth;
pub mod body;
pub mod client;
pub mod conn_budget;
pub mod context;
pub mod direct;
pub mod drop_files;
pub mod duplicates;
pub mod engine;
pub mod eta;
pub mod fetch;
pub mod file_type;
pub mod filesystem;
pub mod handoff;
pub mod http;
pub mod job;
pub mod multi;
pub mod preflight;
pub mod progress;
pub mod resume;
pub mod schedule;
pub mod segment;
pub mod segment_io;
pub mod transfer;
pub mod urls;
pub mod verify;

#[cfg(test)]
mod engine_repro_tests;

#[cfg(test)]
mod regression_tests;

pub use drop_files::extract_urls_from_dropped_paths;
pub use duplicates::find_active_duplicate;
pub use engine::{
    open_path, reveal_in_folder, spawn_engine, EngineCommand, EngineEvent, EngineHandle,
    EngineRuntimeConfig, FileJobStore,
};
pub use file_type::FileTypeKind;
pub use filesystem::{
    derive_filename_from_url, find_filename_collision, sanitize_filename, FilenameCollision,
    FilenameConflictPolicy,
};
pub use handoff::{
    EnqueueOutcome, EnqueueStatus, HandoffAuth, HandoffAuthHeader, OriginHandoffAuth,
};
pub use job::{fallback_reason_label, Job, JobState};
pub use urls::extract_http_urls;
