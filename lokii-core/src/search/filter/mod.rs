use std::borrow::Cow;

use crate::compact_index::{CompactIndex, CompactRecord, EntryView};


mod compile;
mod parse;
mod tokenize;
mod ui_analysis;

#[cfg(test)]
mod tests;

pub use compile::CompiledRecordFilter;
pub use parse::{is_dotfile_query, parse_query_filter, parse_query_structured};
pub(crate) use parse::{parse_modified_token, parse_size_bytes};
pub use tokenize::{
    sanitize_diagnostic_input, sanitize_path_fragment, sanitize_path_input, tokenize_query,
};
pub(crate) use tokenize::{find_closing_quote, path_matches_excluded_subpath, text_contains_excluded_term};
use tokenize::normalize_exclude_path_pattern;
pub use ui_analysis::{
    analyze_query_for_ui, format_in_scope_token, rewrite_query_in_scope, FilterHighlightSpan,
    ModifiedTimePreset, QueryAnalysis,
};

/// 将用户或过滤规则中的扩展名规范化为 NFC 小写形态。
/// 纯 ASCII 仅做 ASCII 小写化，非 ASCII 经 Unicode NFC 与大小写折叠消除 NFD/NFC 差异。
#[inline]
pub(crate) fn normalize_ext_filter(raw: &str) -> String {
    let clean = raw.trim().trim_start_matches('.').trim();
    if clean.is_ascii() {
        clean.to_ascii_lowercase()
    } else {
        crate::cjk::fold_str(clean)
    }
}

/// 判断索引扩展名（可能包含大写或 NFD 组合字符）是否与已折叠的目标扩展名等价。
#[inline]
pub(crate) fn ext_matches_folded(ext: &str, target_folded: &str) -> bool {
    if target_folded.is_ascii() {
        ext.eq_ignore_ascii_case(target_folded)
    } else {
        crate::cjk::fold_cow(ext) == target_folded
    }
}

/// 规范视频扩展名判定（输入须为小写；`.ts` 专属 `FileType::Code`，避免跨类别重叠）。
#[inline]
pub fn is_video_extension_lower(ext_lower: &str) -> bool {
    matches!(
        ext_lower,
        "mp4" | "mov" | "mkv" | "avi" | "webm" | "m4v" | "flv" | "wmv"
    )
}

/// 规范音频扩展名判定（输入须为小写）。
#[inline]
pub fn is_audio_extension_lower(ext_lower: &str) -> bool {
    matches!(
        ext_lower,
        "mp3" | "m4a" | "wav" | "flac" | "aac" | "ogg" | "aiff" | "wma"
    )
}

/// 互斥具体文件分类，供大文件分析等统计视图与检索过滤共享同一扩展名白名单。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConcreteFileCategory {
    Video,
    Audio,
    Image,
    Document,
    Archive,
    Code,
    Other,
}

impl ConcreteFileCategory {
    /// 按已小写化的扩展名归类。
    #[inline]
    pub fn from_extension_lower(ext_lower: &str) -> Self {
        if is_video_extension_lower(ext_lower) {
            Self::Video
        } else if is_audio_extension_lower(ext_lower) {
            Self::Audio
        } else if FileType::Image.matches(false, ext_lower) {
            Self::Image
        } else if FileType::Document.matches(false, ext_lower) {
            Self::Document
        } else if FileType::Archive.matches(false, ext_lower) {
            Self::Archive
        } else if FileType::Code.matches(false, ext_lower) {
            Self::Code
        } else {
            Self::Other
        }
    }

    /// 按原始扩展名归类（≤16 字节大写 ASCII 走栈上零分配快路径）。
    #[inline]
    pub fn from_extension(ext: &str) -> Self {
        if !ext.bytes().any(|b| b.is_ascii_uppercase()) {
            return Self::from_extension_lower(ext);
        }
        if ext.len() <= 16 {
            let mut stack = [0u8; 16];
            for (dst, src) in stack.iter_mut().zip(ext.bytes()) {
                *dst = src.to_ascii_lowercase();
            }
            if let Ok(lower) = std::str::from_utf8(&stack[..ext.len()]) {
                return Self::from_extension_lower(lower);
            }
        }
        Self::from_extension_lower(&ext.to_ascii_lowercase())
    }
}

/// 文件分类枚举，用于在检索结果中按文件类型快速过滤。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FileType {
    /// 不限制文件类型（包含目录与所有文件）
    #[default]
    All,
    /// 文档类文件（PDF、Office、文本与标记语言等）
    Document,
    /// 源代码与脚本文件
    Code,
    /// 图像文件
    Image,
    /// 音视频多媒体文件
    Media,
    /// 压缩包与磁盘镜像文件
    Archive,
    /// 仅目录
    Folder,
}

impl FileType {
    /// 根据名称解析预设文件分类（如 "doc"、"code"、"image" 等）。
    pub fn from_category(cat: &str) -> Option<Self> {
        if cat.eq_ignore_ascii_case("all") {
            Some(Self::All)
        } else if cat.eq_ignore_ascii_case("doc") || cat.eq_ignore_ascii_case("document") {
            Some(Self::Document)
        } else if cat.eq_ignore_ascii_case("code") || cat.eq_ignore_ascii_case("dev") {
            Some(Self::Code)
        } else if cat.eq_ignore_ascii_case("img")
            || cat.eq_ignore_ascii_case("image")
            || cat.eq_ignore_ascii_case("pic")
        {
            Some(Self::Image)
        } else if cat.eq_ignore_ascii_case("media")
            || cat.eq_ignore_ascii_case("video")
            || cat.eq_ignore_ascii_case("audio")
        {
            Some(Self::Media)
        } else if cat.eq_ignore_ascii_case("archive") || cat.eq_ignore_ascii_case("zip") {
            Some(Self::Archive)
        } else if cat.eq_ignore_ascii_case("folder") || cat.eq_ignore_ascii_case("dir") {
            Some(Self::Folder)
        } else {
            None
        }
    }

    /// 判断给定的文件属性与扩展名是否匹配当前类型过滤规则。
    ///
    /// 匹配规则：
    /// - `All`：匹配所有项目（包括目录与各类文件）。
    /// - `Folder`：仅当 `is_dir` 为 true 时匹配。
    /// - 其它具体文件类别（`Document`, `Code`, `Image`, `Media`, `Archive`）：
    ///   排斥所有目录（若 `is_dir` 为 true 直接返回 false），
    ///   仅当扩展名属于对应类型的白名单时返回 true。
    #[inline]
    pub fn matches(&self, is_dir: bool, ext: &str) -> bool {
        match self {
            Self::All => true,
            Self::Folder => is_dir,
            _ if is_dir => false,
            Self::Document => matches!(
                ext,
                "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "txt" | "md"
                    | "markdown" | "rtf" | "pages" | "numbers" | "key" | "keynote" | "csv" | "epub" | "mobi" | "odt"
            ),
            Self::Code => matches!(
                ext,
                "rs" | "swift" | "c" | "cpp" | "h" | "hpp" | "m" | "mm" | "go" | "py"
                    | "js" | "ts" | "jsx" | "tsx" | "vue" | "svelte" | "html" | "css" | "scss"
                    | "json" | "yaml" | "yml" | "toml" | "xml" | "sql" | "sh" | "zsh" | "bash"
                    | "kt" | "java" | "rb" | "php" | "lua" | "zig" | "dart" | "proto" | "graphql"
            ),
            Self::Image => matches!(
                ext,
                "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "heic" | "heif"
                    | "tiff" | "bmp" | "ico" | "psd" | "ai" | "raw"
            ),
            Self::Media => is_video_extension_lower(ext) || is_audio_extension_lower(ext),
            Self::Archive => matches!(
                ext,
                "zip" | "tar" | "gz" | "tgz" | "7z" | "rar" | "bz2" | "xz" | "zst" | "dmg" | "iso" | "pkg"
            ),
        }
    }
}

/// 文件大小范围过滤条件。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SizeFilter {
    /// 最小字节阈值（包含），若为 `None` 则无下限。
    pub min_bytes: Option<u64>,
    /// 最大字节阈值（包含），若为 `None` 则无上限。
    pub max_bytes: Option<u64>,
}

impl SizeFilter {
    /// 判断当前大小过滤器是否未施加任何限制。
    #[inline]
    pub fn is_unconstrained(&self) -> bool {
        self.min_bytes.is_none() && self.max_bytes.is_none()
    }

    /// 与另一大小过滤规则求交集。
    /// 若区间倒置（min_bytes > max_bytes），初筛器将直接拒绝所有记录（零命中）。
    pub fn intersect(&mut self, other: SizeFilter) {
        if let Some(other_min) = other.min_bytes {
            self.min_bytes = Some(match self.min_bytes {
                Some(curr_min) => curr_min.max(other_min),
                None => other_min,
            });
        }
        if let Some(other_max) = other.max_bytes {
            self.max_bytes = Some(match self.max_bytes {
                Some(curr_max) => curr_max.min(other_max),
                None => other_max,
            });
        }
    }
}

/// 文件修改时间范围过滤条件（Unix 秒时间戳，闭区间）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ModifiedFilter {
    /// 最小 Unix 秒时间戳（包含），若为 `None` 则无下限。
    pub min_secs: Option<u64>,
    /// 最大 Unix 秒时间戳（包含），若为 `None` 则无上限。
    pub max_secs: Option<u64>,
}

impl ModifiedFilter {
    /// 判断当前修改时间过滤器是否未施加任何限制。
    #[inline]
    pub fn is_unconstrained(&self) -> bool {
        self.min_secs.is_none() && self.max_secs.is_none()
    }

    /// 与另一修改时间过滤规则求交集。
    /// 若区间倒置（min_secs > max_secs），初筛器将直接拒绝所有记录（零命中）。
    pub fn intersect(&mut self, other: ModifiedFilter) {
        if let Some(other_min) = other.min_secs {
            self.min_secs = Some(match self.min_secs {
                Some(curr_min) => curr_min.max(other_min),
                None => other_min,
            });
        }
        if let Some(other_max) = other.max_secs {
            self.max_secs = Some(match self.max_secs {
                Some(curr_max) => curr_max.min(other_max),
                None => other_max,
            });
        }
    }
}

/// 查询级过滤条件，包含预设文件类别、自定义扩展名、文件大小区间、修改时间区间与 `!exclude` 否定排除规则。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct QueryFilter {
    /// 目标文件类别，默认为 `FileType::All`（兼容单分类模式）。
    pub file_type: FileType,
    /// 用户指定的自定义扩展名（如 `"jpg"`、`"png"` 等，大小写不敏感，兼容单后缀模式）。
    pub custom_ext: Option<String>,
    /// 复合目标文件类别列表。
    pub file_types: Vec<FileType>,
    /// 用户指定的多个自定义扩展名列表（大小写不敏感，不含前导点号）。
    pub custom_exts: Vec<String>,
    /// 文件大小区间过滤条件。
    pub size_filter: SizeFilter,
    /// 文件修改时间区间过滤条件。
    pub modified_filter: ModifiedFilter,
    /// 是否显式指定了 `type:all` 过滤词元。
    pub has_explicit_type_all: bool,
    /// 由独立 `.ext` 语法隐式推断出的候选扩展名与原始词元 (extension, raw_token)
    pub inferred_exts: Vec<(String, String)>,
    /// 由否定 `!.ext` 推断的长扩展名候选（>5 字符，如 `.markdown` / `.hidden`），
    /// 供分发层依据索引扩展名池裁决：若该扩展名不存在于索引中，自动回退为 `exclude_terms` 词元排除。
    pub inferred_exclude_exts: Vec<(String, String)>,
    /// 通过 `!term` / `!"phrase"` / `!.gitignore` 指定排除的文件名或路径子串词元。
    pub exclude_terms: Vec<String>,
    /// 通过 `!.ext` 指定排除的扩展名（不含前导点号，已归一化小写/折叠）。
    pub exclude_exts: Vec<String>,
    /// 通过 `!dir/` / `!src/test` / `!"my dir/"` 指定排除的路径分量或子路径（已剥离尾随 `/`）。
    pub exclude_paths: Vec<String>,
    /// 外部传入的目录作用域（如 CLI `--in <dir>`，已解析为绝对或用户目录路径），
    /// 在索引编译期与查询串内联的 `in:` 作用域取严格交集。
    pub scope_dir: Option<String>,
}

impl QueryFilter {
    /// 是否包含至少一项正向过滤约束（类别、扩展名、大小、修改时间或外部目录作用域）。
    #[inline]
    pub fn has_positive_constraint(&self) -> bool {
        self.file_type != FileType::All
            || self.file_types.iter().any(|&ft| ft != FileType::All)
            || self.custom_ext.as_deref().is_some_and(|s| !s.trim().is_empty())
            || self.custom_exts.iter().any(|s| !s.trim().is_empty())
            || !self.size_filter.is_unconstrained()
            || !self.modified_filter.is_unconstrained()
            || self.scope_dir.as_deref().is_some_and(|s| !s.trim().is_empty())
    }

    /// 将内联过滤条件与外层传入条件合并（内联类别/扩展/大小覆盖外层默认值，否定条件取并集）。
    pub fn merged_with(&self, caller: &QueryFilter) -> QueryFilter {
        let effective_file_type =
            if self.file_type != FileType::All || self.has_explicit_type_all {
                self.file_type
            } else {
                caller.file_type
            };

        let effective_custom_ext = self
            .custom_ext
            .clone()
            .or_else(|| caller.custom_ext.clone());

        let effective_file_types = if !self.file_types.is_empty() || self.has_explicit_type_all {
            self.file_types.clone()
        } else if !caller.file_types.is_empty() {
            caller.file_types.clone()
        } else if effective_file_type != FileType::All {
            vec![effective_file_type]
        } else {
            Vec::new()
        };

        let effective_custom_exts = if !self.custom_exts.is_empty() {
            self.custom_exts.clone()
        } else if !caller.custom_exts.is_empty() {
            caller.custom_exts.clone()
        } else if let Some(ext) = &effective_custom_ext {
            vec![ext.clone()]
        } else {
            Vec::new()
        };

        let effective_size_filter = if !self.size_filter.is_unconstrained() {
            self.size_filter
        } else {
            caller.size_filter
        };

        let effective_modified_filter = if !self.modified_filter.is_unconstrained() {
            self.modified_filter
        } else {
            caller.modified_filter
        };

        let mut exclude_terms = caller.exclude_terms.clone();
        for t in &self.exclude_terms {
            if !exclude_terms.contains(t) {
                exclude_terms.push(t.clone());
            }
        }
        let mut exclude_exts = caller.exclude_exts.clone();
        for e in &self.exclude_exts {
            if !exclude_exts.contains(e) {
                exclude_exts.push(e.clone());
            }
        }
        let mut exclude_paths = caller.exclude_paths.clone();
        for p in &self.exclude_paths {
            if !exclude_paths.contains(p) {
                exclude_paths.push(p.clone());
            }
        }

        QueryFilter {
            file_type: effective_file_type,
            custom_ext: effective_custom_ext,
            file_types: effective_file_types,
            custom_exts: effective_custom_exts,
            size_filter: effective_size_filter,
            modified_filter: effective_modified_filter,
            has_explicit_type_all: self.has_explicit_type_all || caller.has_explicit_type_all,
            inferred_exts: self.inferred_exts.clone(),
            inferred_exclude_exts: self.inferred_exclude_exts.clone(),
            exclude_terms,
            exclude_exts,
            exclude_paths,
            scope_dir: self.scope_dir.clone().or_else(|| caller.scope_dir.clone()),
        }
    }
}

/// 词法状态机产出的结构化检索词元，保留引号保护与 `!` 否定状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryToken {
    /// 剥离成对双引号及外部 `\"`/`\!`/`\|` 转义与前导 `!` 后的词元内容。
    pub text: String,
    /// 该词元整体是否由成对双引号包裹（如 `"hello world"` 或 `!"my dir/"`）。
    pub quoted: bool,
    /// 是否以未转义、未加引号的 `!` 开头。
    pub negated: bool,
    /// 原始输入片段（在推断 `.ext` 回退等场景中用于还原）。
    pub raw: String,
    /// 词元外部是否存在反斜杠转义（如 `\|`）。
    pub had_escaped_meta: bool,
    /// 词元是否经粘贴路径/URI/shell 转义清洗还原；为 true 时禁止再次推导为正则语法糖。
    pub was_sanitized_pasted_path: bool,
}

/// 结构化词法与过滤解析结果，供下游搜索引擎直接使用词元边界与正负过滤条件。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParsedQuery {
    /// 剥离过滤语法后保留的正向内容词元列表。
    pub positive_tokens: Vec<QueryToken>,
    /// 兼容字符串拼接表示（当词元包含空格时下游优先读取 `positive_tokens`）。
    pub clean_query: String,
    /// 解析提取出的内联正负过滤条件。
    pub filter: QueryFilter,
}

