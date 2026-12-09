pub mod disjunction;
pub mod filter;
pub(crate) mod full_path;
pub mod fuzzy;
pub mod path_query;
pub mod path_search;
pub mod ranking;
pub mod regex_search;
pub mod regex_sugar;
pub mod substring;
pub mod top_k;
pub mod wildcard;

pub use disjunction::{
    has_unescaped_pipe, merge_highlight_spans, split_query_pipes, unescape_literal_pipes,
    DisjunctionQuery, OrClause,
};
pub use filter::{
    is_dotfile_query, parse_query_filter, parse_query_structured, CompiledRecordFilter, FileType,
    ModifiedFilter, ParsedQuery, QueryFilter, QueryToken, SizeFilter,
};
pub use regex_sugar::{is_regex_metachar, parse_regex_sugar, RegexSugar};
pub use substring::search_disjunction;

use crate::compact_index::CompactIndex;
use crate::indexer::{FileEntry, IndexStore};
use crate::string_pool::NameSignature;
use serde::{Deserialize, Serialize};

use top_k::{Candidate, TopK};


mod dispatch;
mod matching;
mod multi;
mod plan;
pub(crate) mod pool;

#[cfg(test)]
mod tests;

pub use dispatch::{dispatch, dispatch_with_details, dispatch_with_filter, dispatch_with_filter_and_sort, dispatch_with_options, search_store, SearchOutcome, SearchRequest};
use dispatch::*;
pub(crate) use matching::{
    eval_overlay_relevance, eval_overlay_sorted, exact_upper_with_meta, find_positions,
    map_norm_span_to_orig, map_norm_span_with_graphemes, rank_ordered_slice_relevance,
    rank_ordered_slice_sorted, rank_ranked_names_relevance_columnar, rank_unique_names,
    rank_unique_names_sorted, scan_csr_bucket_relevance,
};
pub use multi::{dispatch_multi, dispatch_multi_with_sort, search_shards};
use multi::*;
pub use plan::{detect_mode, extract_content_terms_for_smart_case, has_effective_uppercase, preview_query_flags, resolve_case_sensitive, AdvancedSearchResult, CaseSensitivity, MultiSearchResult, QueryPreview, SearchMode, SearchShard, SearchSort};
pub(crate) use plan::{
    cmp_advanced_by_sort, cmp_multi_by_sort, detect_mode_from_tokens,
    extract_content_terms_from_tokens, resolve_case_sensitive_tokens, resolve_effective_sort,
    sort_key_for_store,
};
use plan::*;
