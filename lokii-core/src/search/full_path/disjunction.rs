use std::collections::HashMap;


use super::super::disjunction::{merge_highlight_spans, DisjunctionQuery};
use super::super::path_query::{
    apply_scope_highlights, DriftRewrite,
};
use super::super::ranking::RecordRankContext;
use super::channel::parent_display;
use super::substring::search_substring_full_path;
use super::wildcard::search_wildcard_full_path;
use super::super::{
    cmp_advanced_by_sort, AdvancedSearchResult, CompiledRecordFilter, SearchSort,
};
use crate::compact_index::{split_path, CompactIndex};

/// 完整路径 OR 析取检索：各子句直接复用已完成隐式扩展名裁决的词元并在 `match_path = true` 下求值。
#[allow(clippy::too_many_arguments)]
pub(in super::super) fn search_disjunction_full_path(
    read: &CompactIndex,
    disjunction: &DisjunctionQuery,
    clause_filters: &[CompiledRecordFilter],
    max_results: usize,
    explicit_lock: bool,
    sort: SearchSort,
    shard_drift: Option<&DriftRewrite>,
) -> Vec<AdvancedSearchResult> {
    if disjunction.is_empty() || max_results == 0 {
        return Vec::new();
    }

    let rank_ctx = RecordRankContext::full_path();
    let mut merged: HashMap<String, AdvancedSearchResult> = HashMap::new();
    for (clause, cfilter) in disjunction.clauses.iter().zip(clause_filters) {
        let mut clause_results = if clause.extension.is_some() {
            let single = DisjunctionQuery {
                clauses: vec![clause.clone()],
            };
            super::super::substring::search_disjunction_with_filters_sort_and_ctx(
                read,
                &single,
                cfilter,
                Some(std::slice::from_ref(cfilter)),
                max_results,
                explicit_lock,
                sort,
                rank_ctx,
            )
        } else if clause.is_wildcard {
            search_wildcard_full_path(
                read,
                &clause.positive_tokens,
                cfilter,
                max_results,
                clause.is_case_sensitive,
                explicit_lock,
                sort,
                shard_drift,
            )
        } else {
            search_substring_full_path(
                read,
                &clause.positive_tokens,
                cfilter,
                max_results,
                clause.is_case_sensitive,
                explicit_lock,
                None,
                sort,
                shard_drift,
            )
        };

        if !clause.scope_candidates.is_empty() && clause.extension.is_none() {
            if let Some(drift) = shard_drift {
                let scopes = drift.rewrite_candidates(&clause.scope_candidates);
                apply_scope_highlights(&mut clause_results, &scopes);
            } else {
                apply_scope_highlights(&mut clause_results, &clause.scope_candidates);
            }
        }

        for mut res in clause_results {
            let name_len = res.entry.name.len();
            let p_disp_len = parent_display(split_path(&res.entry.path).0).len();
            if let Some(existing) = merged.get_mut(&res.entry.path) {
                let mut m = std::mem::take(&mut existing.match_positions);
                m.extend(res.match_positions);
                existing.match_positions = merge_highlight_spans(m, name_len);
                let mut pm = std::mem::take(&mut existing.parent_match_positions);
                pm.extend(res.parent_match_positions);
                existing.parent_match_positions = merge_highlight_spans(pm, p_disp_len);
                if res.score > existing.score {
                    existing.score = res.score;
                }
            } else {
                res.match_positions = merge_highlight_spans(res.match_positions, name_len);
                res.parent_match_positions =
                    merge_highlight_spans(res.parent_match_positions, p_disp_len);
                merged.insert(res.entry.path.clone(), res);
            }
        }
    }

    let mut out: Vec<AdvancedSearchResult> = merged.into_values().collect();
    out.sort_by(|a, b| cmp_advanced_by_sort(a, b, sort));
    out.truncate(max_results);
    out
}

