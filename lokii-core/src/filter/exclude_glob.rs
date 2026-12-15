use crate::cjk::normalize_nfc_cow;
use regex::{Regex, RegexBuilder};
use std::borrow::Cow;
use std::iter::Peekable;
use std::str::Chars;

#[derive(Clone, Debug)]
pub(super) struct ExcludeGlob {
    pub(super) raw: String,
    regex: Regex,
    ascii_affix: Option<AsciiAffix>,
}

#[derive(Clone, Debug)]
enum AsciiAffix {
    Prefix(String),
    Suffix(String),
}

impl PartialEq for ExcludeGlob {
    fn eq(&self, other: &Self) -> bool {
        self.raw == other.raw
    }
}

impl Eq for ExcludeGlob {}

impl ExcludeGlob {
    pub(super) fn compile(raw: &str) -> Option<Self> {
        let regex = compile_regex(raw)?;
        let is_ascii_literal = |text: &str| {
            !text.is_empty() && text.is_ascii() && !text.contains(['*', '?', '[', '{', '\\'])
        };
        let ascii_affix = raw
            .strip_suffix('*')
            .filter(|text| is_ascii_literal(text))
            .map(|text| AsciiAffix::Prefix(text.to_owned()))
            .or_else(|| {
                raw.strip_prefix('*')
                    .filter(|text| is_ascii_literal(text))
                    .map(|text| AsciiAffix::Suffix(text.to_owned()))
            });
        Some(Self {
            raw: raw.to_owned(),
            regex,
            ascii_affix,
        })
    }

    pub(super) fn matches<'a>(&self, name: &'a str, normalized: &mut Option<Cow<'a, str>>) -> bool {
        // 常见 ASCII 前后缀用切片匹配。非 ASCII 交给正则的 Unicode 大小写语义。
        match &self.ascii_affix {
            Some(AsciiAffix::Prefix(prefix)) if name.is_ascii() => {
                name.len() >= prefix.len() && name[..prefix.len()].eq_ignore_ascii_case(prefix)
            }
            Some(AsciiAffix::Suffix(suffix)) if name.is_ascii() => {
                name.len() >= suffix.len()
                    && name[name.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
            }
            _ => self
                .regex
                .is_match(normalized.get_or_insert_with(|| normalize_nfc_cow(name))),
        }
    }
}

pub(crate) fn is_valid(pattern: &str) -> bool {
    compile_regex(pattern).is_some()
}

fn compile_regex(pattern: &str) -> Option<Regex> {
    if pattern.is_empty() || pattern.contains(['/', '\0']) {
        return None;
    }
    let pattern = normalize_nfc_cow(pattern);
    let mut chars = pattern.chars().peekable();
    let mut out = String::from(r"\A(?:");
    let mut brace_depth = 0;

    // 正则按 Unicode 标量处理 ? 和字符组，分支后续的字面量参与整个匹配。
    // 每个非语法字符均转义，防止用户的名称被当成正则语法。
    while let Some(c) = chars.next() {
        match c {
            '\\' => push_literal(&mut out, chars.next()?),
            '*' => {
                while chars.next_if_eq(&'*').is_some() {}
                out.push_str(".*");
            }
            '?' => out.push('.'),
            '[' => push_class(&mut out, &mut chars)?,
            '{' => {
                brace_depth += 1;
                out.push_str("(?:");
            }
            '}' => {
                if brace_depth == 0 {
                    return None;
                }
                brace_depth -= 1;
                out.push(')');
            }
            ',' if brace_depth > 0 => out.push('|'),
            _ => push_literal(&mut out, c),
        }
    }
    if brace_depth != 0 {
        return None;
    }
    out.push_str(r")\z");
    RegexBuilder::new(&out)
        .case_insensitive(true)
        .dot_matches_new_line(true)
        .build()
        .ok()
}

fn push_class(out: &mut String, chars: &mut Peekable<Chars<'_>>) -> Option<()> {
    out.push('[');
    if chars.next_if(|c| matches!(c, '!' | '^')).is_some() {
        out.push('^');
    }
    loop {
        let start = chars.next()?;
        push_literal(out, if start == '\\' { chars.next()? } else { start });
        if chars.next_if_eq(&'-').is_some() {
            if chars.peek() == Some(&']') {
                push_literal(out, '-');
            } else {
                out.push('-');
                let end = chars.next()?;
                push_literal(out, if end == '\\' { chars.next()? } else { end });
            }
        }
        if chars.next_if_eq(&']').is_some() {
            out.push(']');
            return Some(());
        }
    }
}

fn push_literal(out: &mut String, c: char) {
    let mut buf = [0; 4];
    out.push_str(&regex::escape(c.encode_utf8(&mut buf)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn character_groups_ranges_and_escapes_match_single_components() {
        for (pattern, matching, non_matching) in [
            (r"release\[?\]", "release[甲]", "release[甲乙]"),
            ("file[a-z].txt", "fileZ.txt", "file甲.txt"),
            ("[!甲乙]-?.txt", "丙-1.txt", "甲-1.txt"),
            ("file[&-].txt", "file-.txt", "filea.txt"),
            ("x{a,b{c,d}}.txt", "xbd.txt", "xb.txt"),
            ("?.pdf", "\n.pdf", "\n甲.pdf"),
        ] {
            let glob = ExcludeGlob::compile(pattern).expect(pattern);
            assert!(glob.matches(matching, &mut None), "{pattern} → {matching}");
            assert!(
                !glob.matches(non_matching, &mut None),
                "{pattern} → {non_matching}"
            );
        }
        for pattern in [
            "backup{old",
            "backup}",
            "[unclosed",
            "a[z-a]",
            "**/cache",
            "trail\\",
        ] {
            assert!(!is_valid(pattern), "{pattern}");
        }
    }
}
