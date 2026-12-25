use regex::RegexBuilder;

use super::limits::{MAX_USER_REGEX_BYTES, REGEX_SIZE_LIMIT};

/// 用户正则编译失败的统一错误，两种检索模式共用同一文案。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RegexCompileError {
    TooLong,
    Invalid(String),
}

impl std::fmt::Display for RegexCompileError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLong => write!(
                formatter,
                "Regex pattern exceeds {} bytes limit",
                MAX_USER_REGEX_BYTES
            ),
            Self::Invalid(message) => write!(formatter, "Invalid regex: {message}"),
        }
    }
}

impl std::error::Error for RegexCompileError {}

/// 已完成 NFC 规范化并编译的用户正则。
#[derive(Debug)]
pub(crate) struct UserRegex {
    pub(crate) pattern: String,
    pub(crate) regex: regex::Regex,
    pub(crate) case_sensitive: bool,
}

impl UserRegex {
    #[inline]
    pub(crate) fn targets_hidden(&self) -> bool {
        self.pattern.starts_with(r"\.") || self.pattern.starts_with(r"^\.")
    }

    /// 提取正则在 `text` 上的高亮字节区间（支持捕获组靶向投影与非 ASCII NFC 映射）。
    ///
    /// 若用户显式定义了捕获组（`captures_len() > 1`），优先高亮 1..N 中非空的捕获组；
    /// 若单次匹配中所有捕获组均为空，则回退为整段匹配区间。
    pub(crate) fn highlight_spans(&self, text: &str) -> Vec<(usize, usize)> {
        if text.is_empty() {
            return Vec::new();
        }
        let is_ascii = text.is_ascii();
        let text_nfc = if is_ascii {
            std::borrow::Cow::Borrowed(text)
        } else {
            crate::cjk::normalize_nfc_cow(text)
        };
        let mut spans = Vec::new();
        let push_span = |out: &mut Vec<(usize, usize)>, s: usize, e: usize| {
            if s >= e {
                return;
            }
            if is_ascii {
                out.push((s, e));
            } else if let Some(orig) = super::map_norm_span_to_orig(text, &text_nfc, s, e) {
                out.push(orig);
            }
        };

        if self.regex.captures_len() > 1 {
            for caps in self.regex.captures_iter(&text_nfc) {
                let mut captured_any = false;
                for i in 1..caps.len() {
                    if let Some(m) = caps.get(i) {
                        if !m.as_str().is_empty() {
                            push_span(&mut spans, m.start(), m.end());
                            captured_any = true;
                        }
                    }
                }
                if !captured_any {
                    if let Some(m0) = caps.get(0) {
                        push_span(&mut spans, m0.start(), m0.end());
                    }
                }
            }
        } else {
            for m in self.regex.find_iter(&text_nfc) {
                push_span(&mut spans, m.start(), m.end());
            }
        }

        super::disjunction::merge_highlight_spans(spans, text.len())
    }
}

/// 唯一的用户正则编译入口。
///
/// 返回 `Ok(None)` 表示先 trim 再去除可选 `regex:` 前缀后为空模式。长度上限按
/// NFC 规范化前的原始字节数检查，保持名字模式既有边界，避免 NFD 输入因规范化变短绕过限制。
pub(crate) fn compile_user_regex(
    raw: &str,
    case_sensitive: bool,
) -> Result<Option<UserRegex>, RegexCompileError> {
    let trimmed = raw.trim();
    let raw = trimmed.strip_prefix("regex:").unwrap_or(trimmed);
    if raw.is_empty() {
        return Ok(None);
    }
    if raw.len() > MAX_USER_REGEX_BYTES {
        return Err(RegexCompileError::TooLong);
    }

    let pattern = crate::cjk::normalize_nfc_cow(raw).into_owned();
    let regex = RegexBuilder::new(&pattern)
        .case_insensitive(!case_sensitive)
        .size_limit(REGEX_SIZE_LIMIT)
        .build()
        .map_err(|error| RegexCompileError::Invalid(error.to_string()))?;
    Ok(Some(UserRegex {
        pattern,
        regex,
        case_sensitive,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compile_strips_prefix_and_returns_normalized_pattern() {
        let compiled = compile_user_regex("regex:Cafe\u{0301}", false)
            .expect("valid regex")
            .expect("non-empty");
        assert_eq!(compiled.pattern, "Café");
        assert!(compiled.regex.is_match("café"));
    }

    #[test]
    fn length_limit_uses_trimmed_raw_bytes_before_nfc() {
        let nfd = "e\u{0301}".repeat(342);
        assert_eq!(nfd.len(), 1026);
        assert_eq!(
            compile_user_regex(&nfd, false).unwrap_err(),
            RegexCompileError::TooLong
        );

        let exactly_limit = "a".repeat(1024);
        assert!(compile_user_regex(&exactly_limit, true).unwrap().is_some());

        let with_prefix = format!("regex:{}", "a".repeat(1025));
        assert_eq!(
            compile_user_regex(&with_prefix, false).unwrap_err(),
            RegexCompileError::TooLong
        );
    }

    #[test]
    fn empty_pattern_is_none() {
        assert!(compile_user_regex("regex:", false).unwrap().is_none());
        assert!(compile_user_regex("  regex:  ", false).unwrap().is_none());
        assert!(compile_user_regex("   ", true).unwrap().is_none());
    }

    #[test]
    fn trim_happens_before_stripping_regex_prefix() {
        let leading_ws = compile_user_regex("  regex:foo", false)
            .expect("valid regex")
            .expect("non-empty");
        assert_eq!(leading_ws.pattern, "foo");
        assert!(leading_ws.regex.is_match("foo"));

        let leading_pattern_space = compile_user_regex("regex: foo", false)
            .expect("valid regex")
            .expect("non-empty");
        assert_eq!(leading_pattern_space.pattern, " foo");
        assert!(leading_pattern_space.regex.is_match(" foo"));
        assert!(!leading_pattern_space.regex.is_match("foo"));
    }

    #[test]
    fn invalid_pattern_reports_message() {
        let err = compile_user_regex("regex:[invalid", false).unwrap_err();
        assert!(matches!(err, RegexCompileError::Invalid(_)));
        assert!(err.to_string().starts_with("Invalid regex: "));
    }
}
