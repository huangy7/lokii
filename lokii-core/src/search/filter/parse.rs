use super::*;

/// 解析单项带单位的大小字符串（如 "10m"、"500k"、"1.5g"、"1024b"），遵循 macOS 原生十进制规范（1KB = 10^3, 1MB = 10^6 等）。
pub(crate) fn parse_size_bytes(s: &str) -> Option<u64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }

    let lower = s.to_ascii_lowercase();
    let (num_str, multiplier): (&str, u64) = if lower.ends_with("bytes") {
        (&s[..s.len() - 5], 1)
    } else if lower.ends_with("byte") {
        (&s[..s.len() - 4], 1)
    } else if lower.ends_with("kb") {
        (&s[..s.len() - 2], 1_000)
    } else if lower.ends_with("mb") {
        (&s[..s.len() - 2], 1_000_000)
    } else if lower.ends_with("gb") {
        (&s[..s.len() - 2], 1_000_000_000)
    } else if lower.ends_with("tb") {
        (&s[..s.len() - 2], 1_000_000_000_000)
    } else if lower.ends_with('k') {
        (&s[..s.len() - 1], 1_000)
    } else if lower.ends_with('m') {
        (&s[..s.len() - 1], 1_000_000)
    } else if lower.ends_with('g') {
        (&s[..s.len() - 1], 1_000_000_000)
    } else if lower.ends_with('t') {
        (&s[..s.len() - 1], 1_000_000_000_000)
    } else if lower.ends_with('b') {
        (&s[..s.len() - 1], 1)
    } else {
        (s, 1)
    };

    let num_str = num_str.trim();
    if num_str.is_empty() {
        return None;
    }

    // 优先尝试无损无符号整型解析并使用 saturating_mul 防御溢出
    if let Ok(val) = num_str.parse::<u64>() {
        return Some(val.saturating_mul(multiplier));
    }

    // 包含小数时采用浮点解析
    if let Ok(val) = num_str.parse::<f64>() {
        if val.is_nan() || val.is_infinite() || val < 0.0 {
            return None;
        }
        let result = val * (multiplier as f64);
        if result >= u64::MAX as f64 {
            return Some(u64::MAX);
        }
        return Some(result.round() as u64);
    }

    None
}

/// 解析单个大小过滤语法词元（如 ">10m", "<500k", "1.5m..100m"）。
pub(crate) fn parse_size_token(payload: &str) -> Option<SizeFilter> {
    let payload = payload.trim();
    if payload.is_empty() {
        return None;
    }

    // 1. 双点闭区间语法：min..max
    if let Some((left, right)) = payload.split_once("..") {
        let left = left.trim();
        let right = right.trim();
        if left.is_empty() && right.is_empty() {
            return None;
        }
        let min_bytes = if !left.is_empty() {
            Some(parse_size_bytes(left)?)
        } else {
            None
        };
        let max_bytes = if !right.is_empty() {
            Some(parse_size_bytes(right)?)
        } else {
            None
        };
        return Some(SizeFilter {
            min_bytes,
            max_bytes,
        });
    }

    // 2. 下限前缀：>=（闭区间）或 >（严格开区间，如 size:>0 排除 0 字节空文件）
    if let Some(rest) = payload.strip_prefix(">=") {
        let val = parse_size_bytes(rest)?;
        return Some(SizeFilter {
            min_bytes: Some(val),
            max_bytes: None,
        });
    }
    if let Some(rest) = payload.strip_prefix('>') {
        let val = parse_size_bytes(rest)?;
        return Some(if val == u64::MAX {
            SizeFilter {
                min_bytes: Some(1),
                max_bytes: Some(0),
            }
        } else {
            SizeFilter {
                min_bytes: Some(val + 1),
                max_bytes: None,
            }
        });
    }

    // 3. 上限前缀：<=（闭区间）或 <（严格开区间，如 size:<0 返回空区间）
    if let Some(rest) = payload.strip_prefix("<=") {
        let val = parse_size_bytes(rest)?;
        return Some(SizeFilter {
            min_bytes: None,
            max_bytes: Some(val),
        });
    }
    if let Some(rest) = payload.strip_prefix('<') {
        let val = parse_size_bytes(rest)?;
        return Some(if val == 0 {
            SizeFilter {
                min_bytes: Some(1),
                max_bytes: Some(0),
            }
        } else {
            SizeFilter {
                min_bytes: None,
                max_bytes: Some(val - 1),
            }
        });
    }

    // 4. 等值前缀：= 或直接数值匹配
    if let Some(rest) = payload.strip_prefix('=') {
        let val = parse_size_bytes(rest)?;
        return Some(SizeFilter {
            min_bytes: Some(val),
            max_bytes: Some(val),
        });
    }

    if let Some(val) = parse_size_bytes(payload) {
        return Some(SizeFilter {
            min_bytes: Some(val),
            max_bytes: Some(val),
        });
    }

    None
}

#[inline]
pub(super) fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

#[inline]
pub(super) fn days_in_month(year: i32, month: u32) -> Option<u32> {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => Some(31),
        4 | 6 | 9 | 11 => Some(30),
        2 => Some(if is_leap_year(year) { 29 } else { 28 }),
        _ => None,
    }
}

pub(super) fn current_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub(super) fn local_ymd_from_unix(secs: u64) -> Option<(i32, u32, u32)> {
    let time = libc::time_t::try_from(secs).ok()?;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let ptr = unsafe { libc::localtime_r(&time, &mut tm) };
    if ptr.is_null() {
        return None;
    }
    Some((tm.tm_year + 1900, (tm.tm_mon + 1) as u32, tm.tm_mday as u32))
}

pub(super) fn local_timestamp(year: i32, month: u32, day: u32, hour: i32, min: i32, sec: i32) -> Option<u64> {
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_year = year - 1900;
    tm.tm_mon = (month as i32) - 1;
    tm.tm_mday = day as i32;
    tm.tm_hour = hour;
    tm.tm_min = min;
    tm.tm_sec = sec;
    tm.tm_isdst = -1;
    let t = unsafe { libc::mktime(&mut tm) };
    // 1970-01-01 在东半球正时区 mktime 可能返回负值，非 -1 错误码时钳位至 0
    if t == -1 && !(year == 1970 && month == 1 && day == 1) {
        return None;
    }
    Some(t.max(0) as u64)
}

pub(super) fn local_date_bounds(year: i32, month: u32, day: u32) -> Option<(u64, u64)> {
    if !(1970..=9999).contains(&year) {
        return None;
    }
    let max_day = days_in_month(year, month)?;
    if !(1..=max_day).contains(&day) {
        return None;
    }
    let start = local_timestamp(year, month, day, 0, 0, 0)?;
    let end = local_timestamp(year, month, day, 23, 59, 59)?;
    Some((start, end))
}

pub(super) fn previous_ymd(year: i32, month: u32, day: u32) -> Option<(i32, u32, u32)> {
    if day > 1 {
        return Some((year, month, day - 1));
    }
    if month > 1 {
        let prev_month = month - 1;
        let prev_day = days_in_month(year, prev_month)?;
        return Some((year, prev_month, prev_day));
    }
    if year > 1970 {
        return Some((year - 1, 12, 31));
    }
    None
}

/// 解析相对时长字符串（如 "7d"、"90d"、"6m"、"1y"、"12h"、"30min"）为秒数。
pub(crate) fn parse_relative_duration_secs(s: &str) -> Option<u64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let split_idx = s.find(|c: char| !c.is_ascii_digit() && c != '.')?;
    if split_idx == 0 {
        return None;
    }
    let num_str = &s[..split_idx];
    let unit = s[split_idx..].trim();
    if unit.is_empty() || !unit.chars().all(|c| c.is_ascii_alphabetic()) {
        return None;
    }

    let multiplier: u64 = match unit.to_ascii_lowercase().as_str() {
        "min" | "mins" | "minute" | "minutes" => 60,
        "h" | "hr" | "hrs" | "hour" | "hours" => 3_600,
        "d" | "day" | "days" => 86_400,
        "w" | "wk" | "wks" | "week" | "weeks" => 7 * 86_400,
        "m" | "mo" | "mos" | "mon" | "month" | "months" => 30 * 86_400,
        "y" | "yr" | "yrs" | "year" | "years" => 365 * 86_400,
        _ => return None,
    };

    if let Ok(val) = num_str.parse::<u64>() {
        return Some(val.saturating_mul(multiplier));
    }
    if let Ok(val) = num_str.parse::<f64>() {
        if val.is_nan() || val.is_infinite() || val < 0.0 {
            return None;
        }
        let result = val * (multiplier as f64);
        if result >= u64::MAX as f64 {
            return Some(u64::MAX);
        }
        return Some(result.round() as u64);
    }
    None
}

/// 解析日历日期或关键词（`today`/`yesterday`/`YYYY`/`YYYY-MM`/`YYYY-MM-DD`）为本地时间闭区间 `[start, end]`。
pub(super) fn parse_calendar_date_range(s: &str, now_secs: u64) -> Option<(u64, u64)> {
    let trimmed = s.trim();
    if trimmed.eq_ignore_ascii_case("today") {
        let (y, m, d) = local_ymd_from_unix(now_secs)?;
        return local_date_bounds(y, m, d);
    }
    if trimmed.eq_ignore_ascii_case("yesterday") {
        let (y, m, d) = local_ymd_from_unix(now_secs)?;
        let (py, pm, pd) = previous_ymd(y, m, d)?;
        return local_date_bounds(py, pm, pd);
    }

    let bytes = trimmed.as_bytes();
    if bytes.len() == 4 && bytes.iter().all(|b| b.is_ascii_digit()) {
        let year = trimmed.parse::<i32>().ok()?;
        let (start, _) = local_date_bounds(year, 1, 1)?;
        let (_, end) = local_date_bounds(year, 12, 31)?;
        return Some((start, end));
    }
    if bytes.len() == 7
        && bytes[4] == b'-'
        && bytes[..4].iter().all(|b| b.is_ascii_digit())
        && bytes[5..].iter().all(|b| b.is_ascii_digit())
    {
        let year = trimmed[..4].parse::<i32>().ok()?;
        let month = trimmed[5..].parse::<u32>().ok()?;
        let last_day = days_in_month(year, month)?;
        let (start, _) = local_date_bounds(year, month, 1)?;
        let (_, end) = local_date_bounds(year, month, last_day)?;
        return Some((start, end));
    }
    if bytes.len() == 10
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[..4].iter().all(|b| b.is_ascii_digit())
        && bytes[5..7].iter().all(|b| b.is_ascii_digit())
        && bytes[8..].iter().all(|b| b.is_ascii_digit())
    {
        let year = trimmed[..4].parse::<i32>().ok()?;
        let month = trimmed[5..7].parse::<u32>().ok()?;
        let day = trimmed[8..].parse::<u32>().ok()?;
        return local_date_bounds(year, month, day);
    }
    None
}

/// 解析单个修改时间过滤语法词元（如 `<7d`、`>90d`、`30d..180d`、`today`、`>=2025-01-01`、`2025-01..2025-06`）。
pub(crate) fn parse_modified_token(payload: &str, now_secs: u64) -> Option<ModifiedFilter> {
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

        let left_rel = if left.is_empty() {
            None
        } else {
            parse_relative_duration_secs(left)
        };
        let right_rel = if right.is_empty() {
            None
        } else {
            parse_relative_duration_secs(right)
        };
        if (left.is_empty() || left_rel.is_some()) && (right.is_empty() || right_rel.is_some()) {
            return match (left_rel, right_rel) {
                (Some(d1), Some(d2)) => {
                    let lo = d1.min(d2);
                    let hi = d1.max(d2);
                    Some(ModifiedFilter {
                        min_secs: Some(now_secs.saturating_sub(hi)),
                        max_secs: Some(now_secs.saturating_sub(lo)),
                    })
                }
                (Some(d), None) => Some(ModifiedFilter {
                    min_secs: None,
                    max_secs: Some(now_secs.saturating_sub(d)),
                }),
                (None, Some(d)) => Some(ModifiedFilter {
                    min_secs: Some(now_secs.saturating_sub(d)),
                    max_secs: None,
                }),
                (None, None) => None,
            };
        }

        let left_cal = if left.is_empty() {
            None
        } else {
            Some(parse_calendar_date_range(left, now_secs)?)
        };
        let right_cal = if right.is_empty() {
            None
        } else {
            Some(parse_calendar_date_range(right, now_secs)?)
        };
        return Some(ModifiedFilter {
            min_secs: left_cal.map(|(s, _)| s),
            max_secs: right_cal.map(|(_, e)| e),
        });
    }

    if let Some(rest) = payload.strip_prefix(">=") {
        if let Some(d) = parse_relative_duration_secs(rest) {
            return Some(ModifiedFilter {
                min_secs: None,
                max_secs: Some(now_secs.saturating_sub(d)),
            });
        }
        let (start, _) = parse_calendar_date_range(rest, now_secs)?;
        return Some(ModifiedFilter {
            min_secs: Some(start),
            max_secs: None,
        });
    }

    if let Some(rest) = payload.strip_prefix('>') {
        if let Some(d) = parse_relative_duration_secs(rest) {
            return Some(ModifiedFilter {
                min_secs: None,
                max_secs: Some(now_secs.saturating_sub(d)),
            });
        }
        let (_, end) = parse_calendar_date_range(rest, now_secs)?;
        return Some(ModifiedFilter {
            min_secs: Some(end.saturating_add(1)),
            max_secs: None,
        });
    }

    if let Some(rest) = payload.strip_prefix("<=") {
        if let Some(d) = parse_relative_duration_secs(rest) {
            return Some(ModifiedFilter {
                min_secs: Some(now_secs.saturating_sub(d)),
                max_secs: None,
            });
        }
        let (_, end) = parse_calendar_date_range(rest, now_secs)?;
        return Some(ModifiedFilter {
            min_secs: None,
            max_secs: Some(end),
        });
    }

    if let Some(rest) = payload.strip_prefix('<') {
        if let Some(d) = parse_relative_duration_secs(rest) {
            return Some(ModifiedFilter {
                min_secs: Some(now_secs.saturating_sub(d)),
                max_secs: None,
            });
        }
        let (start, _) = parse_calendar_date_range(rest, now_secs)?;
        return Some(if start == 0 {
            ModifiedFilter {
                min_secs: Some(1),
                max_secs: Some(0),
            }
        } else {
            ModifiedFilter {
                min_secs: None,
                max_secs: Some(start - 1),
            }
        });
    }

    if let Some(rest) = payload.strip_prefix('=') {
        let (start, end) = parse_calendar_date_range(rest, now_secs)?;
        return Some(ModifiedFilter {
            min_secs: Some(start),
            max_secs: Some(end),
        });
    }

    if let Some(d) = parse_relative_duration_secs(payload) {
        return Some(ModifiedFilter {
            min_secs: Some(now_secs.saturating_sub(d)),
            max_secs: None,
        });
    }

    if let Some((start, end)) = parse_calendar_date_range(payload, now_secs) {
        return Some(ModifiedFilter {
            min_secs: Some(start),
            max_secs: Some(end),
        });
    }

    None
}

/// 判断给定的词元或查询串是否为点文件（隐藏配置/工程文件）而非扩展名过滤。
///
/// 判定规则：
/// 1. 基础守卫：必须以 `.` 开头，且长度大于 1，不包含空格与路径分隔符；
/// 2. 结构特征：包含后续点号（如 `.env.local`、`.config.json` 等多段点文件）；
/// 3. 分隔符特征：包含连字符或下划线（如 `.clang-format`、`.bash_profile`、`.ds_store` 等典型文件名）；
/// 4. 常见配置尾缀：以 `rc` 结尾且长度 >= 4（如 `.zshrc`、`.bashrc`、`.npmrc`），或以 `ignore` 结尾（如 `.gitignore`、`.dockerignore`）；
/// 5. 常见点文件族前缀（长度 >= 4，覆盖键入过程中的中间态与衍生文件，如 `.git*`、`.env*`、`.docker*`、`.zsh*`、`.bash*`、`.cargo*` 等）；
/// 6. 知名单段点文件与隐藏目录白名单（如 `.vscode`、`.idea`、`.profile`、`.local` 等）。
pub fn is_dotfile_query(query: &str) -> bool {
    let s = query.trim();
    if !s.starts_with('.') || s.len() <= 1 || s.contains(' ') || s.contains('/') {
        return false;
    }

    let rest = &s[1..];
    // 多段点号（如 .env.local, .foo.bar）
    if rest.contains('.') {
        return true;
    }

    // 包含常见点文件名分隔符（如 .clang-format, .bash_profile, .ds_store）
    if rest.contains('-') || rest.contains('_') {
        return true;
    }

    let lower = s.to_ascii_lowercase();

    // 典型配置尾缀：.*rc（长度 >= 4，避免匹配 .rc 资源脚本扩展名，覆盖 .zshrc, .bashrc, .npmrc, .vimrc 等）
    if lower.len() >= 4 && lower.ends_with("rc") {
        return true;
    }

    // 典型排除尾缀：.*ignore（如 .gitignore, .dockerignore, .npmignore）
    if lower.len() >= 7 && lower.ends_with("ignore") {
        return true;
    }

    // 常见点文件/配置族前缀（覆盖输入过程中的中间态与派生文件，如 .giti、.dock、.zsh 等）
    const DOTFILE_FAMILY_PREFIXES: &[&str] = &[
        ".git",
        ".env",
        ".docker",
        ".editor",
        ".eslint",
        ".prett",
        ".config",
        ".cargo",
        ".vscode",
        ".idea",
        ".clang",
        ".rustf",
        ".pylint",
        ".ruboc",
        ".flake",
        ".gnupg",
        ".mailm",
        ".zsh",
        ".bash",
        ".npm",
        ".yarn",
    ];

    if DOTFILE_FAMILY_PREFIXES.iter().any(|p| lower.starts_with(p)) {
        return true;
    }

    // 知名单段点文件与隐藏目录
    matches!(
        lower.as_str(),
        ".local"
            | ".ssh"
            | ".profile"
            | ".zprofile"
            | ".zshenv"
            | ".zlogin"
            | ".cache"
            | ".localized"
            | ".trash"
    )
}

/// 解析检索输入中的类型、扩展名与文件大小过滤指令，提取清理后的纯检索词与对应的 `QueryFilter`。
///
/// 支持语法规则：
/// 解析检索输入中的类型、扩展名、文件大小与 `!exclude` 过滤指令，返回结构化词法产物 `ParsedQuery`。
///
/// 支持语法规则：
/// 1. `type:<category>`：设置文件分类（如 `type:code`、`type:doc`、`type:img` 等），支持逗号分隔复合分类（如 `type:code,doc`）。未知分类将退化为普通检索词。
/// 2. `ext:<extension>`：指定精确扩展名（如 `ext:png`、`ext:.pdf` 等），支持逗号分隔多扩展名（如 `ext:rs,swift,ts`），自动剥离前导点号。
/// 3. `size:<condition>`：指定文件大小约束（如 `size:>10m`、`size:<500k`、`size:1.5m..100m` 等），支持十进制单位与多个条件交集收敛。
/// 4. 独立 `.ext`：未加引号且多正向词元存在时识别为隐式自定义扩展名。
/// 5. `!exclude` 否定词元：
///    - 未加引号的 `!.ext`（且非 `is_dotfile_query`）-> `exclude_exts`；
///    - 含 `/`（如 `!node_modules/`、`!src/test`、`!"my dir/"`）-> 剥离尾 `/` 加入 `exclude_paths`；
///    - 其余（`!test`、`!.gitignore`、`!".pdf"`）-> `exclude_terms`。
/// 6. 成对双引号 `"..."` 包裹的词元保留字面含义，不参与过滤标签与模式触发解析。
/// 7. `mtime:<condition>` / `modified:<condition>`：按修改时间过滤（相对时长如 `<7d`、`>90d`、`30d..180d`，以及 `today`/`yesterday`/`YYYY`/`YYYY-MM`/`YYYY-MM-DD`）。
pub fn parse_query_structured(input: &str) -> ParsedQuery {
    parse_query_structured_at(input, current_unix_secs())
}

pub(crate) fn parse_query_structured_at(input: &str, now_secs: u64) -> ParsedQuery {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return ParsedQuery::default();
    }

    let tokens = tokenize_query(trimmed);
    let positive_candidate_count = tokens.iter().filter(|t| !t.negated).count();

    let mut positive_tokens = Vec::new();
    let mut file_types = Vec::new();
    let mut custom_exts = Vec::new();
    let mut inferred_exts = Vec::new();
    let mut inferred_exclude_exts = Vec::new();
    let mut size_filter = SizeFilter::default();
    let mut modified_filter = ModifiedFilter::default();
    let mut has_explicit_type_all = false;
    let mut exclude_terms = Vec::new();
    let mut exclude_exts = Vec::new();
    let mut exclude_paths = Vec::new();

    for token in tokens {
        if token.negated {
            let payload = token.text.as_str();
            if !token.quoted
                && !is_dotfile_query(payload)
                && payload.starts_with('.')
                && payload.len() > 1
                && !payload.contains('/')
                && payload[1..].chars().count() <= 16
                && payload[1..].chars().all(|c| c.is_alphanumeric())
            {
                let ext = normalize_ext_filter(payload);
                if !ext.is_empty() {
                    if !exclude_exts.contains(&ext) {
                        exclude_exts.push(ext.clone());
                    }
                    // 超过 5 字符的否定点词（如 !.markdown 与 !.hidden）登记为待索引校验候选，
                    // 避免误把点文件前缀排除成不存在的扩展名。
                    if payload[1..].chars().count() > 5 {
                        inferred_exclude_exts.push((ext, payload.to_string()));
                    }
                }
            } else if payload.contains('/') {
                let norm = normalize_exclude_path_pattern(payload);
                if !norm.is_empty() && !exclude_paths.contains(&norm) {
                    exclude_paths.push(norm);
                }
            } else if !payload.is_empty() {
                let term = payload.to_string();
                if !exclude_terms.contains(&term) {
                    exclude_terms.push(term);
                }
            }
            continue;
        }

        // 成对双引号保护的词元不解析为 type:/ext:/size:/.ext，直接作为正向字面词元保留
        if token.quoted {
            positive_tokens.push(token);
            continue;
        }

        let term = token.text.as_str();

        // 1. type:<category>（支持以逗号切分的复合分类，如 type:code,doc）
        if term.len() >= 5 && term.is_char_boundary(5) && term[..5].eq_ignore_ascii_case("type:") {
            let cat_str = &term[5..];
            let parts: Vec<&str> = cat_str
                .split(',')
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .collect();

            if !parts.is_empty() {
                let parsed_parts: Vec<Option<FileType>> = parts
                    .iter()
                    .map(|&p| FileType::from_category(p))
                    .collect();

                if parsed_parts.iter().all(|opt| opt.is_some()) {
                    for ft in parsed_parts.into_iter().flatten() {
                        if ft == FileType::All {
                            file_types.clear();
                            has_explicit_type_all = true;
                        } else if !file_types.contains(&ft) {
                            file_types.push(ft);
                        }
                    }
                    continue;
                }
            }

            // 未知或空分类保留为检索词
            positive_tokens.push(token);
            continue;
        }

        // 2. ext:<extension>（支持以逗号切分的多扩展名，如 ext:rs,swift,ts）
        if term.len() >= 4 && term.is_char_boundary(4) && term[..4].eq_ignore_ascii_case("ext:") {
            let ext_payload = &term[4..];
            let parts: Vec<&str> = ext_payload
                .split(',')
                .map(|p| p.trim().trim_start_matches('.'))
                .filter(|p| !p.is_empty())
                .collect();

            if !parts.is_empty() {
                for p in parts {
                    let lower = normalize_ext_filter(p);
                    if !custom_exts.contains(&lower) {
                        custom_exts.push(lower);
                    }
                }
                continue;
            }
        }

        // 3. size:<condition>（支持 size:>10m, size:<500k, size:1.5m..100m 以及多个 size 组合）
        if term.len() >= 5 && term.is_char_boundary(5) && term[..5].eq_ignore_ascii_case("size:") {
            let size_payload = &term[5..];
            if let Some(parsed) = parse_size_token(size_payload) {
                size_filter.intersect(parsed);
                continue;
            }
            positive_tokens.push(token);
            continue;
        }

        // 3b. mtime:<condition> / modified:<condition>
        if let Some(modified_payload) = term
            .get(..6)
            .filter(|p| p.eq_ignore_ascii_case("mtime:"))
            .map(|_| &term[6..])
            .or_else(|| {
                term.get(..9)
                    .filter(|p| p.eq_ignore_ascii_case("modified:"))
                    .map(|_| &term[9..])
            })
        {
            if let Some(parsed) = parse_modified_token(modified_payload, now_secs) {
                modified_filter.intersect(parsed);
                continue;
            }
            positive_tokens.push(token);
            continue;
        }

        // 4. 独立 .ext（非隐藏点文件与相对路径守卫；上限 16 字符以兼容 .markdown/.numbers/.xcodeproj 等长扩展名，
        // 后续由 `resolve_inferred_exts` 依托索引真实扩展名池裁决）
        if positive_candidate_count > 1
            && term.starts_with('.')
            && term.len() > 1
            && !term.contains('/')
        {
            if is_dotfile_query(term) {
                positive_tokens.push(token);
                continue;
            }
            let candidate = &term[1..];
            if !candidate.is_empty()
                && candidate.chars().count() <= 16
                && candidate.chars().all(|c| c.is_alphanumeric())
            {
                let lower = normalize_ext_filter(candidate);
                if !lower.is_empty() {
                    if !custom_exts.contains(&lower) {
                        custom_exts.push(lower.clone());
                    }
                    inferred_exts.push((lower, term.to_string()));
                    continue;
                }
            }
        }

        positive_tokens.push(token);
    }

    let primary_file_type = file_types.first().copied().unwrap_or(FileType::All);
    let primary_custom_ext = custom_exts.first().cloned();
    let clean_query = positive_tokens
        .iter()
        .map(|t| t.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");

    ParsedQuery {
        positive_tokens,
        clean_query,
        filter: QueryFilter {
            file_type: primary_file_type,
            custom_ext: primary_custom_ext,
            file_types,
            custom_exts,
            size_filter,
            modified_filter,
            has_explicit_type_all,
            inferred_exts,
            inferred_exclude_exts,
            exclude_terms,
            exclude_exts,
            exclude_paths,
            scope_dir: None,
        },
    }
}

/// 兼容旧签名入口：提取清理后的查询文本与内联 `QueryFilter`。
pub fn parse_query_filter(input: &str) -> (String, QueryFilter) {
    let parsed = parse_query_structured(input);
    (parsed.clean_query, parsed.filter)
}

