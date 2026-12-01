pub mod cache;
pub mod cjk;
pub(crate) mod cjk_data;
pub mod compact_index;
pub mod config;
pub(crate) mod event_session;
pub mod filter;
pub mod indexer;
pub mod metrics;
pub(crate) mod path_access;
pub mod path_utils;
pub mod permissions;
pub(crate) mod primary_index;
pub mod pinyin;
pub mod pinyin_data;
pub mod query_server;
pub mod scanner;
pub mod scope_diff;
pub mod search;
pub mod startup;
pub mod volume_manager;
pub mod volumes;
pub mod watcher;

mod ffi;
mod fsevents;
mod string_pool;

uniffi::setup_scaffolding!();
