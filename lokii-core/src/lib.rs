pub mod compact_index;
pub mod config;
pub(crate) mod dir_tree;
pub mod filter;
pub mod large_files;
pub mod metrics;
pub mod platform;
pub mod primary;
pub mod query_server;
pub mod scanner;
pub mod search;
pub mod text;
pub mod volume_manager;
pub mod volumes;
pub mod watcher;

mod ffi;
mod string_pool;
pub(crate) mod v7_format;

pub use platform::{path_utils, permissions};
pub(crate) use platform::{event_session, fsevents, localized_names, memory, path_access};
pub use primary::{cache, indexer, scope_diff, startup};
pub(crate) use primary::{primary_index, primary_scope, store_persist};
pub use text::{cjk, pinyin, pinyin_data};
pub(crate) use text::cjk_data;

#[cfg(target_os = "macos")]
#[global_allocator]
static GLOBAL_ALLOC: platform::memory::BigMmapAlloc = platform::memory::BigMmapAlloc;

uniffi::setup_scaffolding!();
