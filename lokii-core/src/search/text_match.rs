use std::borrow::Cow;

use crate::string_pool::find_ascii_ignore_case;

/// 提取字符串首字符经 NFC/繁简/小写折叠后的首字节，用于首字节前缀分桶定位。
#[inline]
pub(crate) fn first_char_folded_head(s: &str) -> Option<u8> {
    let first_ch = s.chars().next()?;
    if first_ch.is_ascii() {
        return Some((first_ch as u8).to_ascii_lowercase());
    }
    let mut ch_buf = [0u8; 4];
    let first_str = first_ch.encode_utf8(&mut ch_buf);
    crate::cjk::fold_cow(first_str).as_bytes().first().copied()
}

/// 查询串与索引文本共用的折叠口径：大小写敏感时仅做 NFC 归一化与繁简转换，否则再统一小写。
#[inline]
pub(crate) fn folded<'a>(text: &'a str, case_sensitive: bool) -> Cow<'a, str> {
    if case_sensitive {
        crate::cjk::normalize_and_simplify_cow(text)
    } else {
        crate::cjk::fold_cow(text)
    }
}

#[inline]
pub(crate) fn text_contains_needle(
    text: &str,
    needle: &str,
    needle_ascii: bool,
    case_sensitive: bool,
) -> bool {
    if needle.is_empty() {
        return true;
    }
    if text.is_ascii() && needle_ascii {
        if case_sensitive {
            return text.contains(needle);
        }
        return find_ascii_ignore_case(text.as_bytes(), needle.as_bytes()).is_some();
    }
    if case_sensitive || !text.is_ascii() {
        return folded(text, case_sensitive).contains(needle);
    }
    find_ascii_ignore_case(text.as_bytes(), needle.as_bytes()).is_some()
}

#[inline]
pub(crate) fn text_ends_with_needle(
    text: &str,
    needle: &str,
    needle_ascii: bool,
    case_sensitive: bool,
) -> bool {
    if needle.is_empty() {
        return true;
    }
    if text.is_ascii() && needle_ascii {
        let tb = text.as_bytes();
        let nb = needle.as_bytes();
        if tb.len() < nb.len() {
            return false;
        }
        let tail = &tb[tb.len() - nb.len()..];
        return if case_sensitive {
            tail == nb
        } else {
            tail.eq_ignore_ascii_case(nb)
        };
    }
    if case_sensitive || !text.is_ascii() {
        return folded(text, case_sensitive).ends_with(needle);
    }
    let tb = text.as_bytes();
    let nb = needle.as_bytes();
    tb.len() >= nb.len() && tb[tb.len() - nb.len()..].eq_ignore_ascii_case(nb)
}

#[inline]
pub(crate) fn text_starts_with_needle(
    text: &str,
    needle: &str,
    needle_ascii: bool,
    case_sensitive: bool,
) -> bool {
    if needle.is_empty() {
        return true;
    }
    if text.is_ascii() && needle_ascii {
        let tb = text.as_bytes();
        let nb = needle.as_bytes();
        if tb.len() < nb.len() {
            return false;
        }
        let head = &tb[..nb.len()];
        return if case_sensitive {
            head == nb
        } else {
            head.eq_ignore_ascii_case(nb)
        };
    }
    if case_sensitive || !text.is_ascii() {
        return folded(text, case_sensitive).starts_with(needle);
    }
    let tb = text.as_bytes();
    let nb = needle.as_bytes();
    tb.len() >= nb.len() && tb[..nb.len()].eq_ignore_ascii_case(nb)
}

#[inline]
pub(crate) fn text_equals_needle(
    text: &str,
    needle: &str,
    needle_ascii: bool,
    case_sensitive: bool,
) -> bool {
    if text.is_ascii() && needle_ascii {
        return if case_sensitive {
            text == needle
        } else {
            text.eq_ignore_ascii_case(needle)
        };
    }
    if case_sensitive || !text.is_ascii() {
        return folded(text, case_sensitive).as_ref() == needle;
    }
    text.eq_ignore_ascii_case(needle)
}

/// 在原始文本中定位单个子串的 UTF-8 字节高亮区间（自动处理 ASCII 大小写无关与 CJK 折叠偏移映射）。
pub(crate) fn find_needle_spans(
    text: &str,
    needle: &str,
    needle_ascii: bool,
    case_sensitive: bool,
) -> Vec<(usize, usize)> {
    if text.is_empty() || needle.is_empty() {
        return Vec::new();
    }
    let mut spans = Vec::new();
    let text_ascii = text.is_ascii();
    if text_ascii && needle_ascii {
        let tb = text.as_bytes();
        let nb = needle.as_bytes();
        let mut offset = 0usize;
        while offset + nb.len() <= tb.len() {
            let rel = if case_sensitive {
                text[offset..].find(needle)
            } else {
                find_ascii_ignore_case(&tb[offset..], nb)
            };
            let Some(pos) = rel else {
                break;
            };
            let start = offset + pos;
            let end = start + nb.len();
            spans.push((start, end));
            offset = end;
        }
    } else {
        let norm = folded(text, case_sensitive);
        let mut offset = 0usize;
        while let Some(pos) = norm[offset..].find(needle) {
            let n_start = offset + pos;
            let n_end = n_start + needle.len();
            if let Some(orig) = map_norm_span_to_orig(text, &norm, n_start, n_end) {
                spans.push(orig);
            }
            offset = n_end;
        }
    }
    spans
}

/// 将归一化或大小写折叠后字符串中的字节区间，按 UAX #29 扩展组合字符簇（grapheme cluster）
/// 反投影为原字符串的安全 UTF-8 字节区间。
///
/// 仅当原串与目标串均为纯 ASCII 且长度相同时直接复用字节坐标；
/// 任何非 ASCII 文本（如 `İ` -> `i\u{0307}`、NFD `e\u{0301}` -> `é`、Hangul Jamo -> 音节块）
/// 都会映射到完整覆盖重叠字符簇的原串字节范围，绝不在组合附加符号中间截断。
pub(crate) fn map_norm_span_to_orig(
    orig: &str,
    norm: &str,
    norm_start: usize,
    norm_end: usize,
) -> Option<(usize, usize)> {
    if norm_start >= norm_end || norm_end > norm.len() {
        return None;
    }
    if orig.is_ascii() && norm.is_ascii() && orig.len() == norm.len() {
        return Some((norm_start, norm_end));
    }

    use unicode_segmentation::UnicodeSegmentation;
    let orig_graphemes: Vec<(usize, &str)> = orig.grapheme_indices(true).collect();
    let norm_graphemes: Vec<(usize, &str)> = norm.grapheme_indices(true).collect();

    if orig_graphemes.len() == norm_graphemes.len() {
        let mut mapped_start = None;
        let mut mapped_end = 0usize;
        for ((og_start, og), (ng_start, ng)) in orig_graphemes.iter().zip(norm_graphemes.iter()) {
            let ng_end = ng_start + ng.len();
            if ng_end > norm_start && *ng_start < norm_end {
                if mapped_start.is_none() {
                    mapped_start = Some(*og_start);
                }
                mapped_end = og_start + og.len();
            }
        }
        return mapped_start.map(|s| (s, mapped_end));
    }

    // 当极少数 Unicode 大写字符折叠后裂变为多个基本字母簇（如 'ẞ' -> "ss"）时，按每簇折叠长度步进投影
    map_norm_span_with_graphemes(&orig_graphemes, norm, norm_start, norm_end)
}

/// 复用已切分的 `orig_graphemes` 将归一化/折叠串字节区间按字符簇步进投影回原串，
/// 避免批量高亮映射（如 `fuzzy` 逐索引投影）在循环内重复分配字素簇数组。
pub(crate) fn map_norm_span_with_graphemes(
    orig_graphemes: &[(usize, &str)],
    norm: &str,
    norm_start: usize,
    norm_end: usize,
) -> Option<(usize, usize)> {
    if norm_start >= norm_end || norm_end > norm.len() {
        return None;
    }
    let mut mapped_start = None;
    let mut mapped_end = 0usize;
    let mut norm_cursor = 0usize;
    for &(og_start, og) in orig_graphemes {
        let adv = if norm[norm_cursor..].starts_with(og) {
            og.len()
        } else {
            let folded = crate::cjk::fold_cow(og);
            if norm[norm_cursor..].starts_with(folded.as_ref()) {
                folded.len()
            } else {
                crate::cjk::normalize_nfc_cow(og).len()
            }
        };
        let seg_end = (norm_cursor + adv).min(norm.len());
        if seg_end > norm_start && norm_cursor < norm_end {
            if mapped_start.is_none() {
                mapped_start = Some(og_start);
            }
            mapped_end = og_start + og.len();
        }
        norm_cursor = seg_end;
        if norm_cursor >= norm_end && mapped_start.is_some() {
            break;
        }
    }
    mapped_start.map(|s| (s, mapped_end))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn needle_predicates_preserve_ascii_and_unicode_case_rules() {
        assert!(text_contains_needle("Report.TXT", "report", true, false));
        assert!(!text_contains_needle("Report.TXT", "report", true, true));
        assert!(text_starts_with_needle("README.md", "read", true, false));
        assert!(text_ends_with_needle("main.rs", ".RS", true, false));
        assert!(text_equals_needle("中文", "中文", false, false));
        assert!(text_contains_needle("開發指南", "开发", false, false));
    }

    #[test]
    fn needle_spans_are_non_overlapping_character_safe_ranges() {
        assert_eq!(
            find_needle_spans("aXaXa", "a", true, true),
            vec![(0, 1), (2, 3), (4, 5)]
        );
        assert_eq!(find_needle_spans("ababa", "aba", true, true), vec![(0, 3)]);

        let text = "Cafe\u{0301}  café";
        let spans = find_needle_spans(text, "café", false, false);
        assert!(!spans.is_empty());
        for &(s, e) in &spans {
            assert!(s < e && e <= text.len());
            assert!(text.is_char_boundary(s) && text.is_char_boundary(e));
        }
    }
}
