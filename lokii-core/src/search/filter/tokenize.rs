use super::*;

/// 查找从 `after_open`（跳过开引号之后）开始的下一个未转义闭合 `"` 字节偏移。
pub(crate) fn find_closing_quote(input: &str, after_open: usize) -> Option<usize> {
    let mut backslashes = 0usize;
    for (offset, ch) in input[after_open..].char_indices() {
        if ch == '\\' {
            backslashes += 1;
        } else if ch == '"' && backslashes.is_multiple_of(2) {
            return Some(after_open + offset);
        } else {
            backslashes = 0;
        }
    }
    None
}

pub(super) fn is_file_uri(s: &str) -> bool {
    s.as_bytes()
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"file://"))
}

#[inline]
fn is_posix_abs_path(s: &str) -> bool {
    s.starts_with('/') && s.len() > 1
}

/// 仅当内部明确以文件 URI、绝对 `/` 或 `~/` 开头，且不触发行内 `/.../` 正则语法糖时，
/// 才允许剥离外部粘贴引号，避免破坏 `"foo/bar"`、`"hello world"` 与 `"/a\s+b/"` 等字面查询。
pub(super) fn has_pasted_path_signature(inner: &str) -> bool {
    let trimmed = inner.trim();
    if trimmed.is_empty() {
        return false;
    }
    if is_file_uri(trimmed) || trimmed.starts_with("~/") {
        return true;
    }
    if is_posix_abs_path(trimmed) {
        let no_trailing = trimmed.strip_suffix('/').unwrap_or(trimmed);
        let multi_segment_without_backslash =
            no_trailing[1..].contains('/') && !trimmed.contains('\\');
        return crate::search::regex_sugar::parse_regex_sugar(trimmed).is_none()
            || multi_segment_without_backslash;
    }
    false
}


/// 仅在剥离 `file://` 后解码 `%XX` UTF-8 字节；非合法十六进制转义原样保留，非法 UTF-8 整体回退原文。
pub(super) fn percent_decode_utf8_or_verbatim(s: &str) -> Cow<'_, str> {
    if !s.as_bytes().contains(&b'%') {
        return Cow::Borrowed(s);
    }
    match String::from_utf8(crate::path_utils::percent_decode_bytes(s)) {
        Ok(decoded) => Cow::Owned(decoded),
        Err(_) => Cow::Borrowed(s),
    }
}

pub(super) fn unescape_posix_shell_chars(s: &str) -> String {
    if !s.contains('\\') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(&next_ch) = chars.peek() {
                if matches!(next_ch, ' ' | '(' | ')' | '&' | '\'') {
                    chars.next();
                    out.push(next_ch);
                    continue;
                }
            }
        }
        out.push(ch);
    }
    out
}

/// 清洗单个粘贴路径片段（解包路径特征外层引号、剥离 `file://` 与可选 `%XX` 解码、POSIX shell 转义还原）。
pub fn sanitize_path_fragment(input: &str) -> String {
    let mut curr = input.trim();
    for _ in 0..2 {
        let mut unwrapped = None;
        for quote in ['"', '\''] {
            if let Some(inner) = curr
                .strip_prefix(quote)
                .and_then(|rest| rest.strip_suffix(quote))
            {
                if has_pasted_path_signature(inner) {
                    unwrapped = Some(inner.trim());
                    break;
                }
            }
        }
        match unwrapped {
            Some(next) => curr = next,
            None => break,
        }
    }

    let mut uri_stripped = false;
    if curr
        .as_bytes()
        .get(..16)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"file://localhost"))
        && curr.as_bytes().get(16) == Some(&b'/')
    {
        curr = &curr[16..];
        uri_stripped = true;
    } else if is_file_uri(curr) {
        curr = &curr[7..];
        uri_stripped = true;
    }

    if uri_stripped {
        let decoded = percent_decode_utf8_or_verbatim(curr);
        return crate::search::path_query::collapse_consecutive_slashes(decoded.as_ref());
    }

    if !curr.starts_with("regex:")
        && crate::search::regex_sugar::parse_regex_sugar(curr).is_none()
        && (curr.contains('/') || curr.starts_with("~/"))
    {
        return crate::search::path_query::collapse_consecutive_slashes(&unescape_posix_shell_chars(curr));
    }

    curr.to_string()
}

/// 清洗设置页路径/规则诊断输入：无条件解包外层成对引号，补全两斜杠 `file://` URI 前导斜杠并还原空格转义。
pub fn sanitize_diagnostic_input(input: &str) -> String {
    let mut curr = input.trim();
    if curr.is_empty() {
        return String::new();
    }

    for _ in 0..2 {
        let mut unwrapped = None;
        for quote in ['"', '\''] {
            if let Some(inner) = curr
                .strip_prefix(quote)
                .and_then(|rest| rest.strip_suffix(quote))
            {
                unwrapped = Some(inner.trim());
                break;
            }
        }
        match unwrapped {
            Some(next) => curr = next,
            None => break,
        }
    }
    if curr.is_empty() {
        return String::new();
    }

    let mut uri_stripped = false;
    if curr.eq_ignore_ascii_case("file://localhost") {
        return String::new();
    } else if curr
        .as_bytes()
        .get(..16)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"file://localhost"))
        && curr.as_bytes().get(16) == Some(&b'/')
    {
        curr = &curr[16..];
        uri_stripped = true;
    } else if is_file_uri(curr) {
        curr = &curr[7..];
        uri_stripped = true;
    }

    if uri_stripped {
        let decoded = percent_decode_utf8_or_verbatim(curr);
        if decoded.trim().is_empty() {
            return String::new();
        }
        let normalized = if decoded.starts_with('/') {
            decoded
        } else {
            Cow::Owned(format!("/{decoded}"))
        };
        return crate::search::path_query::collapse_consecutive_slashes(normalized.as_ref());
    }

    if curr.contains('/') || curr.starts_with("~/") {
        return crate::search::path_query::collapse_consecutive_slashes(&unescape_posix_shell_chars(curr));
    }

    curr.replace("\\ ", " ")
}

/// 清洗粘贴的输入文本；单路径/URI 片段直接就地清洗，普通多词查询按分词边界分别保留与清洗。
pub fn sanitize_path_input(input: &str) -> String {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let has_paired_outer_quote = ['"', '\''].iter().any(|&quote| {
        trimmed
            .strip_prefix(quote)
            .and_then(|rest| rest.strip_suffix(quote))
            .is_some_and(has_pasted_path_signature)
    });
    if has_paired_outer_quote
        || (!trimmed.chars().any(char::is_whitespace) && is_file_uri(trimmed))
    {
        return sanitize_path_fragment(trimmed);
    }

    let tokens = tokenize_query(trimmed);
    if tokens.is_empty() {
        return String::new();
    }
    tokens
        .into_iter()
        .map(|tok| {
            if tok.negated {
                if tok.quoted {
                    format!("!\"{}\"", tok.text)
                } else {
                    format!("!{}", tok.text)
                }
            } else if tok.quoted {
                format!("\"{}\"", tok.text)
            } else {
                tok.text
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub(super) fn find_closing_single_quote_at_token_end(input: &str, start: usize) -> Option<usize> {
    let bytes = input.as_bytes();
    for (offset, &b) in bytes[start..].iter().enumerate() {
        if b == b'\'' {
            let idx = start + offset;
            let after = idx + 1;
            if after >= input.len()
                || input[after..].chars().next().is_some_and(char::is_whitespace)
            {
                return Some(idx);
            }
        }
    }
    None
}

pub(super) fn unescape_double_quoted_inner(inner: &str) -> String {
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' && chars.peek() == Some(&'"') {
            chars.next();
            out.push('"');
        } else {
            out.push(c);
        }
    }
    out
}

/// 仅当连续 shell 转义片段内确实出现 `/` 时才允许剥离 `\ ` / `\(` 等 POSIX shell 转义，避免跨普通关键词误并词。
pub(super) fn token_can_unescape_posix_shell_escapes(rest: &str) -> bool {
    if rest.is_empty() || rest.starts_with('"') {
        return false;
    }
    let mut saw_slash = false;
    let mut chars = rest.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(&next_ch) = chars.peek() {
                if matches!(next_ch, ' ' | '(' | ')' | '&' | '\'' | '"' | '!' | '|') {
                    chars.next();
                    continue;
                }
            }
            continue;
        }
        if c.is_whitespace() || c == '"' {
            break;
        }
        if c == '/' {
            saw_slash = true;
        }
    }
    saw_slash
}

/// 判断空白后的词是否仍属于同一条粘贴路径：过滤指令、否定词、引号、正则/绝对路径开头均视为新词元边界。
fn pasted_path_continues(word: &str) -> bool {
    if word.is_empty() || word.starts_with(['/', '"', '\'', '!', '|']) {
        return false;
    }
    const DIRECTIVE_PREFIXES: &[&str] = &[
        "type:",
        "ext:",
        "size:",
        "mtime:",
        "modified:",
        "regex:",
        "in:",
    ];
    !DIRECTIVE_PREFIXES
        .iter()
        .any(|prefix| word.get(..prefix.len()).is_some_and(|head| head.eq_ignore_ascii_case(prefix)))
}

/// 从 `from` 处的空白继续向后寻找粘贴路径的下一词区间；不延续时返回 `None`。
fn pasted_path_continuation_end(input: &str, from: usize) -> Option<std::ops::Range<usize>> {
    let after = input[from..].trim_start();
    let next = input.len() - after.len();
    let word_end = next + after.find(char::is_whitespace).unwrap_or(after.len());
    pasted_path_continues(&input[next..word_end]).then_some(next..word_end)
}

/// 使用状态机扫描查询字符串，支持成对双引号 `"..."`、路径特征单双引号解包、URI/shell 转义清洗与正则透传保护。
///
/// - 仅在内部具备明确粘贴路径或 URI 特征时剥离外层成对引号，普通 `"foo/bar"`、`"hello world"`、`"README's"` 与 `"/a\s+b/"` 保持字面语义；
/// - 非路径情境下 `'` 始终视作普通字面字符，确保 `John's report.pdf` 与 `README's` 自然匹配；
/// - 未闭合的双引号 `"` 自动回退为普通字面量字符；
/// - 忽略空引号 `""`、`!""` 及孤立的 `!`；
/// - 针对 `regex:...` 词元与可被解析为正则语法糖的 `/.../` 词元保留反斜杠原貌，不破坏 `\D+`、`\.`、`\|` 等正则语法。
pub fn tokenize_query(input: &str) -> Vec<QueryToken> {
    let mut tokens = Vec::new();
    let len = input.len();
    let mut i = 0;

    while i < len {
        // 跳过前导空白
        while i < len {
            let ch = input[i..].chars().next().unwrap();
            if ch.is_whitespace() {
                i += ch.len_utf8();
            } else {
                break;
            }
        }
        if i >= len {
            break;
        }

        let token_start = i;
        let rest = &input[i..];

        // regex: 与行内正则语法糖 /.../ 整体保持反斜杠原样透传（不剥离 \D+ / \. / \|）
        let is_verbatim_regex = rest.starts_with("regex:") || {
            let ws_end = rest
                .char_indices()
                .find(|(_, c)| c.is_whitespace())
                .map(|(pos, _)| pos)
                .unwrap_or(rest.len());
            let candidate = &rest[..ws_end];
            candidate.starts_with('/') && crate::search::regex_sugar::parse_regex_sugar(candidate).is_some()
        };

        if is_verbatim_regex {
            let ws_end = rest
                .char_indices()
                .find(|(_, c)| c.is_whitespace())
                .map(|(pos, _)| pos)
                .unwrap_or(rest.len());
            let raw_slice = &rest[..ws_end];
            tokens.push(QueryToken {
                text: raw_slice.to_string(),
                quoted: false,
                negated: false,
                raw: raw_slice.to_string(),
                had_escaped_meta: false,
                was_sanitized_pasted_path: false,
            });
            i += ws_end;
            continue;
        }

        let mut negated = false;
        let first_char = rest.chars().next().unwrap();
        if first_char == '!' {
            negated = true;
            i += first_char.len_utf8();
            if i >= len || input[i..].chars().next().is_some_and(char::is_whitespace) {
                // 孤立 '!' 忽略
                continue;
            }
        }

        let body_start = i;
        let body_rest = &input[body_start..];

        // 整词粘贴路径/URI 快速通道：成对双引号、成对单引号、直接粘贴的 file://
        if body_rest.starts_with('"') {
            if let Some(close_idx) = find_closing_quote(input, body_start + 1) {
                let after = close_idx + 1;
                if after >= len || input[after..].chars().next().is_some_and(char::is_whitespace) {
                    let inner = unescape_double_quoted_inner(&input[body_start + 1..close_idx]);
                    if has_pasted_path_signature(&inner) {
                        let sanitized = sanitize_path_fragment(&inner);
                        i = after;
                        if !sanitized.is_empty() {
                            tokens.push(QueryToken {
                                text: sanitized,
                                quoted: false,
                                negated,
                                raw: input[token_start..i].to_string(),
                                had_escaped_meta: false,
                                was_sanitized_pasted_path: true,
                            });
                        }
                        continue;
                    }
                }
            }
        } else if body_rest.starts_with('\'') {
            if let Some(close_idx) = find_closing_single_quote_at_token_end(input, body_start + 1) {
                let inner = &input[body_start + 1..close_idx];
                if has_pasted_path_signature(inner) {
                    let sanitized = sanitize_path_fragment(inner);
                    i = close_idx + 1;
                    if !sanitized.is_empty() {
                        tokens.push(QueryToken {
                            text: sanitized,
                            quoted: false,
                            negated,
                            raw: input[token_start..i].to_string(),
                            had_escaped_meta: false,
                            was_sanitized_pasted_path: true,
                        });
                    }
                    continue;
                }
            }
        } else if let Some((prefix, path_rest, ws_end)) = body_rest
            .strip_prefix("in:")
            .map(|rest| ("in:", rest))
            .or(Some(("", body_rest)))
            .and_then(|(prefix, rest)| {
                if !is_file_uri(rest) {
                    return None;
                }
                let mut ws_end = rest
                    .char_indices()
                    .find(|(_, c)| c.is_whitespace())
                    .map(|(pos, _)| pos)
                    .unwrap_or(rest.len());
                if prefix.is_empty() {
                    while !rest[..ws_end].ends_with('/') {
                        let Some(continuation) = pasted_path_continuation_end(rest, ws_end) else {
                            break;
                        };
                        ws_end = continuation.end;
                    }
                }
                // 未加引号的 in: 负载若含管道符 `|`，交回常规解析以保留并集切分语义
                if !prefix.is_empty() && rest[..ws_end].contains('|') {
                    return None;
                }
                Some((prefix, rest, ws_end))
            })
        {
            let raw_slice = &path_rest[..ws_end];
            let sanitized = sanitize_path_fragment(raw_slice);
            i = body_start + prefix.len() + ws_end;
            if !sanitized.is_empty() {
                let text = if prefix.is_empty() {
                    sanitized
                } else {
                    format!("{prefix}{sanitized}")
                };
                tokens.push(QueryToken {
                    text,
                    quoted: false,
                    negated,
                    raw: input[token_start..i].to_string(),
                    had_escaped_meta: false,
                    was_sanitized_pasted_path: true,
                });
            }
            continue;
        }

        let allow_posix_shell_escapes = token_can_unescape_posix_shell_escapes(body_rest);
        let absorb_path_space = is_posix_abs_path(body_rest) || body_rest.starts_with("~/");
        let mut text = String::new();
        let mut started_with_quote = false;
        let mut has_unquoted_content = false;
        let mut had_escaped_meta = false;
        let mut was_sanitized_pasted_path = false;

        while i < len {
            let ch = input[i..].chars().next().unwrap();
            if ch.is_whitespace() {
                if absorb_path_space && !text.ends_with('/') {
                    if let Some(continuation) = pasted_path_continuation_end(input, i) {
                        text.push_str(&input[i..continuation.start]);
                        i = continuation.start;
                        was_sanitized_pasted_path = true;
                        continue;
                    }
                }
                break;
            }

            if ch == '"' {
                if let Some(close_idx) = find_closing_quote(input, i + 1) {
                    if i == body_start {
                        started_with_quote = true;
                    }
                    let inner = unescape_double_quoted_inner(&input[i + 1..close_idx]);
                    if text == "in:" && has_pasted_path_signature(&inner) {
                        text.push_str(&sanitize_path_fragment(&inner));
                        was_sanitized_pasted_path = true;
                        has_unquoted_content = true;
                    } else {
                        text.push_str(&inner);
                    }
                    i = close_idx + 1;
                    continue;
                }
                // 未闭合的双引号回退为普通字面字符 '"'
                text.push('"');
                has_unquoted_content = true;
                i += 1;
                continue;
            }

            if ch == '\'' && text == "in:" {
                if let Some(close_idx) = find_closing_single_quote_at_token_end(input, i + 1) {
                    let inner = &input[i + 1..close_idx];
                    if has_pasted_path_signature(inner) {
                        text.push_str(&sanitize_path_fragment(inner));
                        was_sanitized_pasted_path = true;
                        has_unquoted_content = true;
                        i = close_idx + 1;
                        continue;
                    }
                }
            }

            if ch == '\\' {
                let next_idx = i + 1;
                if let Some(next_ch) = input[next_idx..].chars().next() {
                    if matches!(next_ch, '"' | '!' | '|') {
                        if next_ch == '|' {
                            had_escaped_meta = true;
                        }
                        text.push(next_ch);
                        has_unquoted_content = true;
                        i = next_idx + next_ch.len_utf8();
                        continue;
                    }
                    if allow_posix_shell_escapes && matches!(next_ch, ' ' | '(' | ')' | '&' | '\'')
                    {
                        text.push(next_ch);
                        has_unquoted_content = true;
                        was_sanitized_pasted_path = true;
                        i = next_idx + next_ch.len_utf8();
                        continue;
                    }
                }
                text.push('\\');
                has_unquoted_content = true;
                i += 1;
                continue;
            }

            text.push(ch);
            has_unquoted_content = true;
            i += ch.len_utf8();
        }

        if text.is_empty() {
            // 忽略空引号 "" / !""
            continue;
        }

        if was_sanitized_pasted_path {
            text = crate::search::path_query::collapse_consecutive_slashes(&text);
        }

        let quoted = started_with_quote && !has_unquoted_content;
        tokens.push(QueryToken {
            text,
            quoted,
            negated,
            raw: input[token_start..i].to_string(),
            had_escaped_meta,
            was_sanitized_pasted_path,
        });
    }

    tokens
}

/// 判断经剥离 `/` 规范化后的否定路径片段（非绝对路径时）或绝对路径是否命中给定路径串。
pub(crate) fn path_matches_excluded_subpath(candidate_path: &str, needle_folded: &str) -> bool {
    if needle_folded.is_empty() {
        return false;
    }
    let cand_cow = crate::cjk::fold_cow(candidate_path);
    let cand = cand_cow.as_ref();

    if needle_folded.starts_with('/') {
        return cand == needle_folded
            || (cand.starts_with(needle_folded)
                && cand.as_bytes().get(needle_folded.len()) == Some(&b'/'));
    }

    let n_len = needle_folded.len();
    let mut search_from = 0usize;
    while let Some(rel_pos) = cand[search_from..].find(needle_folded) {
        let pos = search_from + rel_pos;
        let left_ok = pos == 0 || cand.as_bytes()[pos - 1] == b'/';
        let right_idx = pos + n_len;
        let right_ok = right_idx == cand.len() || cand.as_bytes()[right_idx] == b'/';
        if left_ok && right_ok {
            return true;
        }
        let step = cand[pos..].chars().next().map_or(1, char::len_utf8);
        search_from = pos + step;
    }
    false
}

/// 匹配当前大小写及 NFC/CJK 折叠策略的否定子串比对。
#[inline]
pub(crate) fn text_contains_excluded_term(haystack: &str, term: &str, case_sensitive: bool) -> bool {
    if case_sensitive {
        let hay_norm = crate::cjk::normalize_and_simplify_cow(haystack);
        let term_norm = crate::cjk::normalize_and_simplify_cow(term);
        hay_norm.contains(term_norm.as_ref())
    } else {
        let hay_folded = crate::cjk::fold_cow(haystack);
        let term_folded = crate::cjk::fold_cow(term);
        hay_folded.contains(term_folded.as_ref())
    }
}

/// 规范化 `!path` 否定路径模式：展开 `~/`、合并重复 `/` 并剥离尾部 `/`。
pub(super) fn normalize_exclude_path_pattern(raw: &str) -> String {
    let expanded = crate::search::path_query::expand_tilde(raw);
    let collapsed = crate::search::path_query::collapse_consecutive_slashes(&expanded);
    let trimmed = collapsed.trim_end_matches('/');
    crate::cjk::fold_str(trimmed)
}

