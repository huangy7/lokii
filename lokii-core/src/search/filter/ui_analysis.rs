//! 供桌面端搜索栏与过滤浮层单次调用的查询分析器。
//!
//! 在核心一侧统一完成词法切分、过滤状态还原、UTF-16 语法胶囊区间与诊断路径提取，
//! 消除跨语言侧的重复分词器、单位/时间别名表与转义分叉。

use super::{parse_modified_token, parse_size_bytes, tokenize_query, FileType};
use crate::search::{preview_query_flags, QueryPreview, SearchMode};

/// 过滤浮层对应的修改时间预设档位。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModifiedTimePreset {
    Last7Days,
    Last30Days,
    OlderThan90Days,
    OlderThan180Days,
    OlderThan1Year,
}

impl ModifiedTimePreset {
    pub fn from_payload(payload: &str) -> Option<Self> {
        let lower = payload.trim().to_ascii_lowercase();
        match lower.as_str() {
            "<7d" | "<=7d" | "7d" | "<7day" | "<7days" | "<1w" | "<=1w" | "1w" | "<1wk"
            | "<1week" => Some(Self::Last7Days),
            "<30d" | "<=30d" | "30d" | "<30day" | "<30days" | "<1m" | "<=1m" | "1m" | "<1mo"
            | "<1month" => Some(Self::Last30Days),
            ">90d" | ">=90d" | ">90day" | ">90days" | ">3m" | ">=3m" | ">3mo" | ">3mos"
            | ">3month" | ">3months" => Some(Self::OlderThan90Days),
            ">180d" | ">=180d" | ">180day" | ">180days" | ">6m" | ">=6m" | ">6mo" | ">6mos"
            | ">6month" | ">6months" => Some(Self::OlderThan180Days),
            ">1y" | ">=1y" | ">1yr" | ">1yrs" | ">1year" | ">1years" | ">365d" | ">=365d"
            | ">12m" | ">=12m" | ">12mo" | ">12month" | ">12months" => Some(Self::OlderThan1Year),
            _ => None,
        }
    }
}

/// 过滤语法胶囊的 UTF-16 字符区间（与 AppKit `NSRange` 索引单位一致）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FilterHighlightSpan {
    pub key_start_utf16: u32,
    pub key_len_utf16: u32,
    pub value_start_utf16: u32,
    pub value_len_utf16: u32,
}

/// 单次查询分析结果，供界面一次读取预览标志、过滤状态、高亮区间与诊断路径。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryAnalysis {
    pub preview: QueryPreview,
    pub keyword: String,
    pub selected_types: Vec<FileType>,
    pub min_size_bytes: Option<u64>,
    pub max_size_bytes: Option<u64>,
    pub modified_preset: Option<ModifiedTimePreset>,
    pub custom_modified_tokens: Vec<String>,
    pub highlight_spans: Vec<FilterHighlightSpan>,
    pub diagnostic_path_candidate: Option<String>,
    pub has_inline_scope: bool,
}

struct ScannedToken<'a> {
    raw: &'a str,
    start_utf16: usize,
    is_protected: bool,
}

fn find_closing_double_quote_from(s: &str, start: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = start;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            // 跳过被反斜杠转义的下一个完整 UTF-8 字符
            let mut chars = s[i..].char_indices();
            let _ = chars.next();
            if let Some((next_off, next_ch)) = chars.next() {
                i += next_off + next_ch.len_utf8();
            } else {
                break;
            }
            continue;
        }
        if bytes[i] == b'"' {
            return Some(i);
        }
        let ch = s[i..].chars().next()?;
        i += ch.len_utf8();
    }
    None
}

fn scan_ui_tokens(query: &str) -> Vec<ScannedToken<'_>> {
    let mut out = Vec::new();
    let bytes = query.as_bytes();
    let mut i = 0;
    let mut utf16_pos = 0usize;

    let advance_one = |pos: usize, u16_pos: usize| -> (usize, usize) {
        let ch = query[pos..].chars().next().unwrap();
        (pos + ch.len_utf8(), u16_pos + ch.len_utf16())
    };

    while i < bytes.len() {
        while i < bytes.len() {
            let ch = query[i..].chars().next().unwrap();
            if !ch.is_whitespace() {
                break;
            }
            i += ch.len_utf8();
            utf16_pos += ch.len_utf16();
        }
        if i >= bytes.len() {
            break;
        }

        let token_start = i;
        let token_start_utf16 = utf16_pos;
        let mut has_paired_quote = false;
        let mut has_escaped_meta = false;
        let mut starts_with_negation = false;

        if bytes[i] == b'!' {
            starts_with_negation = true;
            i += 1;
            utf16_pos += 1;
        }

        while i < bytes.len() {
            let ch = query[i..].chars().next().unwrap();
            if ch.is_whitespace() {
                break;
            }
            if ch == '"' {
                let after_open = i + 1;
                if let Some(close) = find_closing_double_quote_from(query, after_open) {
                    has_paired_quote = true;
                    utf16_pos += query[i..=close].encode_utf16().count();
                    i = close + 1;
                    continue;
                }
                i = after_open;
                utf16_pos += 1;
                continue;
            }
            if ch == '\\' {
                let next_i = i + 1;
                if next_i < bytes.len() {
                    let next_ch = query[next_i..].chars().next().unwrap();
                    if matches!(next_ch, '"' | '!' | '|') {
                        has_escaped_meta = true;
                        i = next_i + next_ch.len_utf8();
                        utf16_pos += 1 + next_ch.len_utf16();
                        continue;
                    }
                }
                i = next_i;
                utf16_pos += 1;
                continue;
            }
            let (ni, nu) = advance_one(i, utf16_pos);
            i = ni;
            utf16_pos = nu;
        }

        let raw = &query[token_start..i];
        let lower_prefix = raw
            .as_bytes()
            .get(..6)
            .is_some_and(|p| p.eq_ignore_ascii_case(b"regex:"));
        let is_protected = starts_with_negation || has_paired_quote || has_escaped_meta || lower_prefix;
        out.push(ScannedToken {
            raw,
            start_utf16: token_start_utf16,
            is_protected,
        });
    }

    out
}

/// 按用户书写的阈值解析 `size:` 负载，保留比较符语义供 UI 往返序列化而不改写为 `±1` 字节。
fn parse_ui_size_bounds(payload: &str) -> Option<(Option<u64>, Option<u64>)> {
    let payload = payload.trim();
    if payload.is_empty() {
        return None;
    }
    if let Some((left, right)) = payload.split_once("..") {
        let left = left.trim();
        let right = right.trim();
        if left.is_empty() && right.is_empty() {
            return None;
        }
        let min_b = if !left.is_empty() {
            Some(parse_size_bytes(left)?)
        } else {
            None
        };
        let max_b = if !right.is_empty() {
            Some(parse_size_bytes(right)?)
        } else {
            None
        };
        return Some((min_b, max_b));
    }
    if let Some(rest) = payload
        .strip_prefix(">=")
        .or_else(|| payload.strip_prefix('>'))
    {
        return Some((Some(parse_size_bytes(rest)?), None));
    }
    if let Some(rest) = payload
        .strip_prefix("<=")
        .or_else(|| payload.strip_prefix('<'))
    {
        return Some((None, Some(parse_size_bytes(rest)?)));
    }
    if let Some(rest) = payload.strip_prefix('=') {
        let v = parse_size_bytes(rest)?;
        return Some((Some(v), Some(v)));
    }
    let v = parse_size_bytes(payload)?;
    Some((Some(v), Some(v)))
}

fn split_filter_prefix(raw: &str) -> Option<(&str, &str)> {
    let (key, value) = raw.split_once(':')?;
    if key.eq_ignore_ascii_case("type")
        || key.eq_ignore_ascii_case("size")
        || key.eq_ignore_ascii_case("ext")
        || key.eq_ignore_ascii_case("mtime")
        || key.eq_ignore_ascii_case("modified")
    {
        Some((key, value))
    } else {
        None
    }
}

fn extract_diagnostic_path_candidate(query: &str) -> Option<String> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut escaped = false;
    for ch in trimmed.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            current.push(ch);
            continue;
        }
        if ch == '"' {
            in_quotes = !in_quotes;
            continue;
        }
        if ch.is_whitespace() && !in_quotes {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
        } else {
            current.push(ch);
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
        .into_iter()
        .map(|t| t.strip_prefix("in:").map(str::to_owned).unwrap_or(t))
        .find(|t| t.contains('/'))
}

fn detect_inline_scope(query: &str) -> bool {
    crate::search::split_query_pipes(query)
        .into_iter()
        .any(|clause| {
            tokenize_query(&clause).into_iter().any(|tok| {
                !tok.negated
                    && !tok.quoted
                    && tok
                        .text
                        .strip_prefix("in:")
                        .is_some_and(|s| !s.trim().is_empty())
            })
        })
}

fn normalize_scope_path_for_token(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let expanded = crate::search::path_query::expand_tilde(trimmed);
    let mut normalized = expanded.trim_end_matches('/').to_string();
    if normalized.is_empty() && expanded.starts_with('/') {
        normalized.push('/');
    }
    normalized
}

/// 将目标作用域路径编码为安全且无歧义的 `in:` 查询词元。
/// 若包含空白、双引号、`|` 或反斜杠则自动按词法转义规范加引号。
pub fn format_in_scope_token(path: &str) -> String {
    let normalized = normalize_scope_path_for_token(path);
    if normalized.is_empty() {
        return "in:".to_string();
    }
    let needs_quotes = normalized
        .chars()
        .any(|c| c.is_whitespace() || matches!(c, '"' | '|' | '\\'));
    if !needs_quotes {
        return format!("in:{normalized}");
    }
    let escaped = normalized.replace('\\', "\\\\").replace('"', "\\\"");
    format!("in:\"{escaped}\"")
}

/// 将目标目录路径写入查询字符串（覆盖各顶层并集子句中原先的未加引号 `in:` 词元），
/// 直接复用核心 `routes_to_disjunction`、`split_query_pipes` 与 `scan_ui_tokens` 规则，避免双端词法分叉。
pub fn rewrite_query_in_scope(query: &str, path: &str, mode: SearchMode) -> String {
    let normalized = normalize_scope_path_for_token(path);
    if normalized.is_empty() {
        return query.to_string();
    }
    let token = format_in_scope_token(&normalized);
    let tokens = tokenize_query(query);
    let clauses: Vec<String> = if crate::search::routes_to_disjunction(query, &tokens, mode) {
        crate::search::split_query_pipes(query)
    } else {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            Vec::new()
        } else {
            vec![trimmed.to_string()]
        }
    };
    if clauses.is_empty() {
        return token;
    }

    clauses
        .into_iter()
        .map(|clause| {
            let mut kept: Vec<&str> = scan_ui_tokens(&clause)
                .into_iter()
                .map(|tok| tok.raw)
                .filter(|raw| raw.starts_with('!') || raw.starts_with('"') || !raw.starts_with("in:"))
                .collect();
            kept.push(token.as_str());
            kept.join(" ")
        })
        .collect::<Vec<_>>()
        .join(" | ")
}

/// 分析查询文本并返回预览标志、结构化过滤状态、UTF-16 胶囊高亮区间及诊断路径候选。
pub fn analyze_query_for_ui(query: &str, mode: SearchMode, now_secs: u64) -> QueryAnalysis {
    let preview = preview_query_flags(query, mode);
    let diagnostic_path_candidate = extract_diagnostic_path_candidate(query);
    let has_inline_scope = detect_inline_scope(query);
    let tokens = scan_ui_tokens(query);

    let mut remaining_terms = Vec::new();
    let mut selected_types = Vec::new();
    let mut min_size_bytes: Option<u64> = None;
    let mut max_size_bytes: Option<u64> = None;
    let mut valid_modified: Vec<(&str, &str)> = Vec::new();
    let mut highlight_spans = Vec::new();

    for token in tokens {
        if token.is_protected {
            remaining_terms.push(token.raw);
            continue;
        }
        let Some((key, value)) = split_filter_prefix(token.raw) else {
            remaining_terms.push(token.raw);
            continue;
        };

        let key_len_utf16 = key.encode_utf16().count();
        let colon_len_utf16 = 1usize;
        let value_len_utf16 = value.encode_utf16().count();
        let span = FilterHighlightSpan {
            key_start_utf16: token.start_utf16 as u32,
            key_len_utf16: key_len_utf16 as u32,
            value_start_utf16: (token.start_utf16 + key_len_utf16 + colon_len_utf16) as u32,
            value_len_utf16: value_len_utf16 as u32,
        };

        if key.eq_ignore_ascii_case("ext") {
            highlight_spans.push(span);
            remaining_terms.push(token.raw);
            continue;
        }

        if key.eq_ignore_ascii_case("type") {
            if value.is_empty() {
                highlight_spans.push(span);
                remaining_terms.push(token.raw);
                continue;
            }
            let parts: Vec<&str> = value
                .split(',')
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .collect();
            let parsed: Vec<Option<FileType>> =
                parts.iter().map(|p| FileType::from_category(p)).collect();
            if !parts.is_empty() && parsed.iter().all(Option::is_some) {
                highlight_spans.push(span);
                for ft in parsed.into_iter().flatten() {
                    if ft == FileType::All {
                        selected_types.clear();
                    } else if !selected_types.contains(&ft) {
                        selected_types.push(ft);
                    }
                }
                continue;
            }
            remaining_terms.push(token.raw);
            continue;
        }

        if key.eq_ignore_ascii_case("size") {
            if value.is_empty() {
                highlight_spans.push(span);
                remaining_terms.push(token.raw);
                continue;
            }
            if let Some((min_b, max_b)) = parse_ui_size_bounds(value) {
                highlight_spans.push(span);
                if let Some(min_b) = min_b {
                    min_size_bytes = Some(min_size_bytes.map_or(min_b, |cur| cur.max(min_b)));
                }
                if let Some(max_b) = max_b {
                    max_size_bytes = Some(max_size_bytes.map_or(max_b, |cur| cur.min(max_b)));
                }
                continue;
            }
            remaining_terms.push(token.raw);
            continue;
        }

        // mtime: / modified:
        if value.is_empty() {
            highlight_spans.push(span);
            remaining_terms.push(token.raw);
            continue;
        }
        if parse_modified_token(value, now_secs).is_some() {
            highlight_spans.push(span);
            valid_modified.push((token.raw, value));
            continue;
        }
        remaining_terms.push(token.raw);
    }

    let (modified_preset, custom_modified_tokens) = if valid_modified.len() == 1 {
        if let Some(preset) = ModifiedTimePreset::from_payload(valid_modified[0].1) {
            (Some(preset), Vec::new())
        } else {
            (None, vec![valid_modified[0].0.to_string()])
        }
    } else if !valid_modified.is_empty() {
        (None, valid_modified.into_iter().map(|(raw, _)| raw.to_string()).collect())
    } else {
        (None, Vec::new())
    };

    QueryAnalysis {
        preview,
        keyword: remaining_terms.join(" "),
        selected_types,
        min_size_bytes,
        max_size_bytes,
        modified_preset,
        custom_modified_tokens,
        highlight_spans,
        diagnostic_path_candidate,
        has_inline_scope,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_760_000_000;

    #[test]
    fn analyze_query_extracts_filters_highlights_and_utf16_offsets() {
        let query = "中文😀 type:code,doc size:>10m ext:swift mtime:<7d";
        let analysis = analyze_query_for_ui(query, SearchMode::Auto, NOW);
        assert_eq!(analysis.keyword, "中文😀 ext:swift");
        assert_eq!(
            analysis.selected_types,
            vec![FileType::Code, FileType::Document]
        );
        assert_eq!(analysis.min_size_bytes, Some(10_000_000));
        assert_eq!(analysis.max_size_bytes, None);
        assert_eq!(analysis.modified_preset, Some(ModifiedTimePreset::Last7Days));
        assert!(analysis.custom_modified_tokens.is_empty());
        assert_eq!(analysis.highlight_spans.len(), 4);

        let utf16: Vec<u16> = query.encode_utf16().collect();
        let first = analysis.highlight_spans[0];
        let key_str = String::from_utf16(
            &utf16[first.key_start_utf16 as usize
                ..(first.key_start_utf16 + first.key_len_utf16) as usize],
        )
        .unwrap();
        let val_str = String::from_utf16(
            &utf16[first.value_start_utf16 as usize
                ..(first.value_start_utf16 + first.value_len_utf16) as usize],
        )
        .unwrap();
        assert_eq!(key_str, "type");
        assert_eq!(val_str, "code,doc");
    }

    #[test]
    fn analyze_query_respects_quotes_invalid_tokens_and_partial_keys() {
        let quoted = r#""type:doc" !"size:>1m" type:pdf size:notanumber type:"#;
        let analysis = analyze_query_for_ui(quoted, SearchMode::Auto, NOW);
        assert_eq!(analysis.keyword, quoted);
        assert!(analysis.selected_types.is_empty());
        assert_eq!(analysis.min_size_bytes, None);
        assert_eq!(analysis.highlight_spans.len(), 1);
        assert_eq!(analysis.highlight_spans[0].value_len_utf16, 0);

        let path_q = analyze_query_for_ui("in:~/Projects/lokii report", SearchMode::Auto, NOW);
        assert_eq!(
            path_q.diagnostic_path_candidate.as_deref(),
            Some("~/Projects/lokii")
        );
    }

    #[test]
    fn analyze_query_handles_utf8_boundary_around_byte_6() {
        for q in ["a中文", "2026财务", "1.工作", "😀😀", "regex:foo", "REGEX:bar"] {
            let analysis = analyze_query_for_ui(q, SearchMode::Auto, NOW);
            assert_eq!(analysis.keyword, q);
        }
    }

    #[test]
    fn test_analyze_query_has_inline_scope() {
        assert!(!analyze_query_for_ui("*.pdf", SearchMode::Auto, NOW).has_inline_scope);
        assert!(analyze_query_for_ui("in:Desktop *.pdf", SearchMode::Auto, NOW).has_inline_scope);
        assert!(
            analyze_query_for_ui("in:\"/Volumes/My Disk\" report", SearchMode::Auto, NOW)
                .has_inline_scope
        );
        assert!(
            analyze_query_for_ui("foo | in:/Volumes/Home2 bar", SearchMode::Auto, NOW)
                .has_inline_scope
        );
        assert!(
            !analyze_query_for_ui("\"in:Desktop\" !in:Trash report", SearchMode::Auto, NOW)
                .has_inline_scope
        );
        assert!(!analyze_query_for_ui("in: report", SearchMode::Auto, NOW).has_inline_scope);
    }

    #[test]
    fn test_format_and_rewrite_query_in_scope() {
        assert_eq!(format_in_scope_token("/Volumes/Home2/"), "in:/Volumes/Home2");
        assert_eq!(format_in_scope_token("/"), "in:/");
        assert_eq!(
            format_in_scope_token("/Volumes/My Disk"),
            "in:\"/Volumes/My Disk\""
        );
        assert_eq!(
            format_in_scope_token(r#"/Volumes/A"B"#),
            r#"in:"/Volumes/A\"B""#
        );
        assert_eq!(
            format_in_scope_token(r"/Volumes/A\B"),
            r#"in:"/Volumes/A\\B""#
        );
        assert_eq!(
            format_in_scope_token("/Volumes/A|B"),
            "in:\"/Volumes/A|B\""
        );
        assert_eq!(format_in_scope_token("   "), "in:");

        assert_eq!(
            rewrite_query_in_scope("", "/Volumes/My Disk", SearchMode::Auto),
            "in:\"/Volumes/My Disk\""
        );
        assert_eq!(
            rewrite_query_in_scope("report", "   ", SearchMode::Auto),
            "report"
        );
        assert_eq!(
            rewrite_query_in_scope("in:/old report", "/Volumes/Home2", SearchMode::Auto),
            "report in:/Volumes/Home2"
        );
        assert_eq!(
            rewrite_query_in_scope("in:\"/Old Disk\" report", "/Volumes/Home2", SearchMode::Auto),
            "report in:/Volumes/Home2"
        );
        assert_eq!(
            rewrite_query_in_scope("foo | in:/old bar", "/Volumes/Home2", SearchMode::Auto),
            "foo in:/Volumes/Home2 | bar in:/Volumes/Home2"
        );
        assert_eq!(
            rewrite_query_in_scope("\"foo|bar\"", "/Volumes/Home2", SearchMode::Auto),
            "\"foo|bar\" in:/Volumes/Home2"
        );
        assert_eq!(
            rewrite_query_in_scope("\"in:/keep\" foo", "/Volumes/Home2", SearchMode::Auto),
            "\"in:/keep\" foo in:/Volumes/Home2"
        );
        assert_eq!(
            rewrite_query_in_scope("regex:a\\|b", "/Volumes/Home2", SearchMode::Auto),
            "regex:a\\|b in:/Volumes/Home2"
        );
        assert_eq!(
            rewrite_query_in_scope("regex:a|b", "/Volumes/Home2", SearchMode::Auto),
            "regex:a|b in:/Volumes/Home2"
        );
        assert_eq!(
            rewrite_query_in_scope(
                "regex:\"foo in:/bar\" baz",
                "/Volumes/Home2",
                SearchMode::Auto
            ),
            "regex:\"foo in:/bar\" baz in:/Volumes/Home2"
        );
        assert_eq!(
            rewrite_query_in_scope("/a|b/i", "/Volumes/Home2", SearchMode::Auto),
            "/a|b/i in:/Volumes/Home2"
        );
        assert_eq!(
            rewrite_query_in_scope("foo|bar", "/Volumes/Home2", SearchMode::Regex),
            "foo|bar in:/Volumes/Home2"
        );
        assert_eq!(
            rewrite_query_in_scope("!in:/Trash report", "/Volumes/Home2", SearchMode::Auto),
            "!in:/Trash report in:/Volumes/Home2"
        );
    }
}
