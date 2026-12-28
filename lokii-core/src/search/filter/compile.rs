use super::*;

/// 判断无后缀的隐藏点文件是否属于代码工程或环境配置文件（用于 `type:code` 分类判定）。
///
/// 将实体文件分类逻辑与用户查询意图探测彻底解耦：
/// 1. 严格排斥系统级描述文件、缓存与临时目录（如 `.localized`、`.DS_Store`、`.Trash` 等）；
/// 2. 覆盖常见配置尾缀（如 `.*ignore`、`.*rc`）；
/// 3. 精确匹配核心代码与开发环境配置资产（如 `.editorconfig`、`.clang-format`、`.env*` 等）。
#[inline]
pub(crate) fn is_code_dotfile(name: &str) -> bool {
    if !name.starts_with('.') || name.len() <= 1 {
        return false;
    }
    let lower = name.to_ascii_lowercase();

    // 系统级描述、临时、缓存与历史文件防御拦截
    if matches!(
        lower.as_str(),
        ".trash"
            | ".localized"
            | ".ds_store"
            | ".cache"
            | ".spotlight-v100"
            | ".fseventsd"
            | ".temporaryitems"
            | ".cfusertextencoding"
    ) || lower.ends_with("history")
    {
        return false;
    }

    // 1. 典型配置尾缀：.*ignore（如 .gitignore, .dockerignore, .npmignore）
    if lower.len() >= 7 && lower.ends_with("ignore") {
        return true;
    }

    // 2. 典型配置尾缀：.*rc（长度 >= 4，如 .zshrc, .bashrc, .npmrc, .prettierrc, .eslintrc）
    if lower.len() >= 4 && lower.ends_with("rc") {
        return true;
    }

    // 3. 常见核心开发环境与工程代码配置文件
    if lower.starts_with(".env") {
        return true;
    }

    matches!(
        lower.as_str(),
        ".editorconfig"
            | ".clang-format"
            | ".clang-tidy"
            | ".flake8"
            | ".mailmap"
            | ".gitattributes"
            | ".gitmodules"
            | ".gitconfig"
            | ".gitkeep"
            | ".bash_profile"
            | ".zprofile"
            | ".zshenv"
            | ".zlogin"
    )
}

/// 判断无扩展名的特殊文件名是否归类于代码工程文件（如 Makefile、Dockerfile 以及常见工程点配置文件等）。
#[inline]
pub(crate) fn is_code_special_filename(name: &str) -> bool {
    if matches!(
        name,
        "Makefile"
            | "makefile"
            | "Dockerfile"
            | "dockerfile"
            | "Containerfile"
            | "containerfile"
            | "Justfile"
            | "justfile"
            | "LICENSE"
            | "Gemfile"
            | "Rakefile"
            | "CMakeLists.txt"
    ) {
        return true;
    }
    is_code_dotfile(name)
}

/// 判断 `(parent, name)` 组成的非原始记录路径是否匹配包含 `/` 的否定路径模式（多段相对路径或绝对路径）。
pub(super) fn full_path_matches_excluded_subpath(parent: &str, name: &str, pat_folded: &str) -> bool {
    let Some((pat_prefix, pat_leaf)) = pat_folded.rsplit_once('/') else {
        return false;
    };
    if crate::cjk::fold_cow(name).as_ref() != pat_leaf {
        return false;
    }
    let parent_folded = crate::cjk::fold_cow(parent);
    let raw_parent = parent_folded.as_ref();
    // 非根父目录在 CompactIndex 中保留末尾 '/'（如 "/proj/src/"），剥离后再与 rsplit_once 得到的无尾斜杠前缀比对；
    // 根目录 "/"（len == 1）需保持原貌以便 !/test 精确命中根下条目。
    let parent_str = if raw_parent.len() > 1 {
        raw_parent.strip_suffix('/').unwrap_or(raw_parent)
    } else {
        raw_parent
    };
    if pat_folded.starts_with('/') {
        if pat_prefix.is_empty() {
            parent_str == "/"
        } else {
            parent_str == pat_prefix
        }
    } else {
        parent_str == pat_prefix
            || (parent_str.len() > pat_prefix.len()
                && parent_str.ends_with(pat_prefix)
                && parent_str.as_bytes()[parent_str.len() - pat_prefix.len() - 1] == b'/')
    }
}

/// 针对当前紧凑索引完成编译的记录过滤器。
///
/// 通过在检索前预先将过滤规则投影为扩展名、文件名与父目录池位掩码，
/// 在单趟扫描时将代价较高的字符串比对退化为 O(1) 的下标寻址与位判断，
/// 达成零堆内存分配的亚毫秒级记录初筛。
#[derive(Debug, Clone)]
pub struct CompiledRecordFilter {
    pub(super) has_custom_ext: bool,
    empty_ext_id: Option<u32>,
    valid_ext_mask: Vec<bool>,
    has_type_filter: bool,
    allow_dirs: bool,
    dirs_only: bool,
    has_code_type: bool,
    valid_file_types: Vec<FileType>,
    custom_exts: Vec<String>,
    min_size_bytes: u64,
    max_size_bytes: u64,
    has_size_filter: bool,
    min_modified: u64,
    max_modified: u64,
    has_modified_filter: bool,
    has_explicit_type_all: bool,
    has_scope_filter: bool,
    scope_candidates: Vec<crate::search::path_query::PathCandidate>,
    scope_groups: Vec<Vec<crate::search::path_query::PathCandidate>>,
    scope_parent_mask: Vec<bool>,
    scope_raw_path_mask: Vec<bool>,
    has_negative_filter: bool,
    exclude_case_sensitive: bool,
    exclude_terms: Vec<String>,
    exclude_exts: Vec<String>,
    exclude_rel_single_paths: Vec<String>,
    exclude_slash_paths: Vec<String>,
    exclude_ext_mask: Vec<bool>,
    exclude_name_mask: Vec<bool>,
    localized_aliases_enabled: bool,
    // 64 位名称槽位位图作为热路径初筛，命中后再经有序键集合与路径列表精确核对同名应用。
    excluded_alias_name_bloom: u64,
    excluded_alias_keys: Vec<(u32, u32, bool)>,
    excluded_alias_paths: Vec<String>,
    exclude_parent_mask: Vec<bool>,
    exclude_raw_path_mask: Vec<bool>,
    exclude_path_leaf_mask: Vec<bool>,
    exclude_multi_leaf_mask: Vec<bool>,
}

impl Default for CompiledRecordFilter {
    /// 默认构造无限制直通过滤器。
    fn default() -> Self {
        Self {
            has_custom_ext: false,
            empty_ext_id: None,
            valid_ext_mask: Vec::new(),
            has_type_filter: false,
            allow_dirs: true,
            dirs_only: false,
            has_code_type: false,
            valid_file_types: Vec::new(),
            custom_exts: Vec::new(),
            min_size_bytes: 0,
            max_size_bytes: u64::MAX,
            has_size_filter: false,
            min_modified: 0,
            max_modified: u64::MAX,
            has_modified_filter: false,
            has_explicit_type_all: false,
            has_scope_filter: false,
            scope_candidates: Vec::new(),
            scope_groups: Vec::new(),
            scope_parent_mask: Vec::new(),
            scope_raw_path_mask: Vec::new(),
            has_negative_filter: false,
            exclude_case_sensitive: false,
            exclude_terms: Vec::new(),
            exclude_exts: Vec::new(),
            exclude_rel_single_paths: Vec::new(),
            exclude_slash_paths: Vec::new(),
            exclude_ext_mask: Vec::new(),
            exclude_name_mask: Vec::new(),
            localized_aliases_enabled: false,
            excluded_alias_name_bloom: 0,
            excluded_alias_keys: Vec::new(),
            excluded_alias_paths: Vec::new(),
            exclude_parent_mask: Vec::new(),
            exclude_raw_path_mask: Vec::new(),
            exclude_path_leaf_mask: Vec::new(),
            exclude_multi_leaf_mask: Vec::new(),
        }
    }
}

impl CompiledRecordFilter {
    /// 是否存在正向约束条件（类别、扩展名、大小、修改时间或 `in:` 作用域过滤）。
    #[inline]
    pub fn has_positive_filter(&self) -> bool {
        self.has_type_filter
            || self.has_custom_ext
            || self.has_size_filter
            || self.has_modified_filter
            || self.has_scope_filter
    }

    /// 基于固定粒度块摘要判定整块记录是否不可能命中当前过滤器，用于纯过滤枚举与属性排序整块跳扫。
    #[inline]
    pub(crate) fn may_match_zone(&self, zone: &crate::compact_index::RecordZone) -> bool {
        if !zone.has_live {
            return false;
        }
        if self.dirs_only && !zone.has_dir {
            return false;
        }
        if !self.allow_dirs && !zone.has_file {
            return false;
        }
        if self.has_modified_filter
            && (!zone.has_nonzero_modified
                || zone.max_modified < self.min_modified
                || zone.min_modified > self.max_modified)
        {
            return false;
        }
        if self.has_size_filter
            && (zone.max_size < self.min_size_bytes || zone.min_size > self.max_size_bytes)
        {
            return false;
        }
        true
    }

    /// 是否存在大小区间过滤。
    #[inline]
    pub fn has_size_filter(&self) -> bool {
        self.has_size_filter
    }

    /// 是否存在修改时间区间过滤。
    #[inline]
    pub fn has_modified_filter(&self) -> bool {
        self.has_modified_filter
    }

    /// 是否存在 `!` 否定排除条件。
    #[inline]
    pub fn has_negative_filter(&self) -> bool {
        self.has_negative_filter
    }

    #[inline]
    pub(crate) fn localized_aliases_enabled(&self) -> bool {
        self.localized_aliases_enabled
    }

    /// 判断当前过滤器是否为全放行的直通模式（既无正向约束也无否定排除）。
    #[inline]
    pub fn is_passthrough(&self) -> bool {
        !self.has_positive_filter() && !self.has_negative_filter
    }

    /// 是否显式指定了 `type:all`。
    #[inline]
    pub fn has_explicit_type_all(&self) -> bool {
        self.has_explicit_type_all
    }

    #[inline]
    pub(crate) fn targets_hidden_scope(&self) -> bool {
        self.scope_groups.iter().flat_map(|g| g.iter()).any(|c| {
            c.pattern
                .split(['/', '\\'])
                .any(|seg| seg.starts_with('.'))
        })
    }

    /// 是否指定了自定义扩展名。
    #[inline]
    pub fn has_custom_ext(&self) -> bool {
        self.has_custom_ext
    }

    /// 是否允许目录项通过。
    #[inline]
    pub fn allow_dirs(&self) -> bool {
        self.allow_dirs
    }

    /// 是否仅允许目录项通过。
    #[inline]
    pub fn dirs_only(&self) -> bool {
        self.dirs_only
    }

    /// 返回编译期解析得到的 `in:<scope>` 作用域候选列表。
    #[inline]
    pub(crate) fn scope_candidates(&self) -> &[crate::search::path_query::PathCandidate] {
        &self.scope_candidates
    }

    /// 收集当前 `in:<scope>` / `--in` 作用域覆盖的非空且未受排除父目录 ID（`(pid, is_direct)`）。
    ///
    /// 若任一作用域组为绝对路径，直接通过目录树 DFS 连续子树区间定位并用交集后的 `allows_parent_id` 过滤，
    /// 避免在局部作用域查询中扫描全盘父目录表。
    pub(crate) fn collect_scope_parent_ids(&self, index: &CompactIndex) -> Option<Vec<(u32, bool)>> {
        if !self.has_scope_filter {
            return None;
        }
        let mut out = Vec::new();
        if let Some(abs_group) = self
            .scope_groups
            .iter()
            .find(|group| !group.is_empty() && group.iter().all(|c| c.is_absolute))
        {
            for cand in abs_group {
                index.for_each_subtree_parent_folded(&cand.pattern, |pid, is_direct| {
                    if self.allows_parent_id(pid) && index.parent_ref_count(pid) > 0 {
                        out.push((pid, is_direct));
                    }
                });
            }
            if out.len() > 1 {
                out.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)));
                out.dedup_by(|b, a| {
                    if a.0 == b.0 {
                        a.1 |= b.1;
                        true
                    } else {
                        false
                    }
                });
            }
        } else {
            for (idx, &ok) in self.scope_parent_mask.iter().enumerate() {
                if !ok {
                    continue;
                }
                let pid = idx as u32;
                if self.allows_parent_id(pid) && index.parent_ref_count(pid) > 0 {
                    out.push((pid, false));
                }
            }
        }
        Some(out)
    }

    /// 判断父目录槽位 `pid` 是否通过 `in:` 作用域与否定父目录掩码（用于父目录驱动扫描前 O(1) 剪枝）。
    #[inline]
    pub(crate) fn allows_parent_id(&self, pid: u32) -> bool {
        if self.has_scope_filter
            && !self
                .scope_parent_mask
                .get(pid as usize)
                .copied()
                .unwrap_or(false)
        {
            return false;
        }
        if self.has_negative_filter
            && self
                .exclude_parent_mask
                .get(pid as usize)
                .copied()
                .unwrap_or(false)
        {
            return false;
        }
        true
    }

    /// 针对特定紧凑索引将 `QueryFilter` 编译为位掩码与标量过滤器（默认大小写不敏感排除）。
    pub fn compile(index: &CompactIndex, filter: &QueryFilter) -> Self {
        Self::compile_with_case(index, filter, false)
    }

    /// 针对特定紧凑索引与当前大小写敏感状态编译记录过滤器。
    pub fn compile_with_case(
        index: &CompactIndex,
        filter: &QueryFilter,
        case_sensitive: bool,
    ) -> Self {
        Self::compile_with_case_and_scope(index, filter, case_sensitive, &[])
    }

    /// 针对特定紧凑索引、大小写敏感状态与单组作用域候选编译记录过滤器（自动并入 `filter.scope_dir` 取交集）。
    pub(crate) fn compile_with_case_and_scope(
        index: &CompactIndex,
        filter: &QueryFilter,
        case_sensitive: bool,
        scope_candidates: &[crate::search::path_query::PathCandidate],
    ) -> Self {
        let mut groups: Vec<Vec<crate::search::path_query::PathCandidate>> = Vec::new();
        if !scope_candidates.is_empty() {
            groups.push(scope_candidates.to_vec());
        }
        if let Some(raw_scope) = filter
            .scope_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let root_group = crate::search::path_query::build_dir_candidates(raw_scope, true);
            if !root_group.is_empty() {
                groups.push(root_group);
            }
        }
        Self::compile_with_options(index, filter, case_sensitive, &groups, true)
    }

    fn compile_single_scope_masks(
        index: &CompactIndex,
        scope_candidates: &[crate::search::path_query::PathCandidate],
    ) -> (Vec<bool>, Vec<bool>) {
        let parent_mask = if scope_candidates.iter().all(|c| c.is_absolute) {
            let patterns: Vec<&str> = scope_candidates
                .iter()
                .map(|cand| cand.pattern.as_str())
                .collect();
            index.collect_subtree_parent_mask(&patterns)
        } else {
            index.evaluate_parents_dfs(false, |parent| {
                let matched =
                    crate::search::path_query::match_scope_candidates_raw(parent, scope_candidates);
                (matched, matched && parent.len() > 1)
            })
        };
        let raw_mask = index.evaluate_raw_path_mask(|raw| {
            let (parent, _) = crate::compact_index::split_path(raw);
            crate::search::path_query::match_scope_candidates_raw(parent, scope_candidates)
        });
        (parent_mask, raw_mask)
    }

    /// 携带显式本地化别名开关的多组作用域记录过滤器编译入口，供非主分片或离线分片跳过别名表初始化。
    /// 每组内部候选按别名/漂移取并集，多组之间（如 `--in <dir>` 与行内 `in:`）严格取交集，
    /// 并将结果预投影为 `parents` / `raw_paths` 位掩码，使各检索模式均以 O(1) 查表正交复用作用域过滤。
    pub(crate) fn compile_with_options(
        index: &CompactIndex,
        filter: &QueryFilter,
        case_sensitive: bool,
        scope_groups: &[Vec<crate::search::path_query::PathCandidate>],
        enable_localized_aliases: bool,
    ) -> Self {
        let empty_ext_id = index.extension_id("");

        // 1. 规范化 custom_exts（兼容单字段 custom_ext）
        let mut clean_custom_exts: Vec<String> = filter
            .custom_exts
            .iter()
            .map(|c| normalize_ext_filter(c))
            .filter(|t| !t.is_empty())
            .collect();

        if clean_custom_exts.is_empty() {
            if let Some(target) = filter
                .custom_ext
                .as_deref()
                .map(normalize_ext_filter)
                .filter(|t| !t.is_empty())
            {
                clean_custom_exts.push(target);
            }
        }

        // 2. 规范化 file_types（兼容单字段 file_type）
        let mut raw_file_types = filter.file_types.clone();
        if raw_file_types.is_empty() && filter.file_type != FileType::All {
            raw_file_types.push(filter.file_type);
        }

        let valid_file_types: Vec<FileType> = raw_file_types
            .into_iter()
            .filter(|&ft| ft != FileType::All)
            .collect();

        let has_custom_ext = !clean_custom_exts.is_empty();
        let has_type_filter = !valid_file_types.is_empty();

        let (allow_dirs, dirs_only) = if has_custom_ext {
            (false, false)
        } else if has_type_filter {
            let has_folder = valid_file_types.contains(&FileType::Folder);
            let non_folder_count = valid_file_types
                .iter()
                .filter(|&&ft| ft != FileType::Folder)
                .count();

            if has_folder && non_folder_count == 0 {
                (true, true)
            } else if has_folder {
                (true, false)
            } else {
                (false, false)
            }
        } else {
            (true, false)
        };

        let has_code_type = !has_custom_ext && valid_file_types.contains(&FileType::Code);

        let valid_ext_mask = if has_custom_ext {
            index.evaluate_extensions(|ext| {
                clean_custom_exts
                    .iter()
                    .any(|target| ext_matches_folded(ext, target))
            })
        } else if has_type_filter {
            if dirs_only {
                Vec::new()
            } else {
                index.evaluate_extensions(|ext| {
                    valid_file_types.iter().any(|ft| ft.matches(false, ext))
                })
            }
        } else {
            Vec::new()
        };

        let min_size_bytes = filter.size_filter.min_bytes.unwrap_or(0);
        let max_size_bytes = filter.size_filter.max_bytes.unwrap_or(u64::MAX);
        let has_size_filter =
            filter.size_filter.min_bytes.is_some() || filter.size_filter.max_bytes.is_some();
        let min_modified = filter.modified_filter.min_secs.unwrap_or(0);
        let max_modified = filter.modified_filter.max_secs.unwrap_or(u64::MAX);
        let has_modified_filter = filter.modified_filter.min_secs.is_some()
            || filter.modified_filter.max_secs.is_some();

        // 3. 编译否定排除条件（术语、扩展名与路径/目录）
        let exclude_terms: Vec<String> = filter
            .exclude_terms
            .iter()
            .filter(|t| !t.is_empty())
            .cloned()
            .collect();
        let exclude_exts: Vec<String> = filter
            .exclude_exts
            .iter()
            .map(|e| normalize_ext_filter(e))
            .filter(|e| !e.is_empty())
            .collect();

        let mut exclude_rel_single_paths = Vec::new();
        let mut exclude_slash_paths = Vec::new();
        for raw in &filter.exclude_paths {
            let norm = normalize_exclude_path_pattern(raw);
            if norm.is_empty() {
                continue;
            }
            if norm.contains('/') {
                if !exclude_slash_paths.contains(&norm) {
                    exclude_slash_paths.push(norm);
                }
            } else if !exclude_rel_single_paths.contains(&norm) {
                exclude_rel_single_paths.push(norm);
            }
        }

        let has_negative_filter = !exclude_terms.is_empty()
            || !exclude_exts.is_empty()
            || !exclude_rel_single_paths.is_empty()
            || !exclude_slash_paths.is_empty();

        let exclude_ext_mask = if exclude_exts.is_empty() {
            Vec::new()
        } else {
            index.evaluate_extensions(|ext| {
                exclude_exts
                    .iter()
                    .any(|target| ext_matches_folded(ext, target))
            })
        };

        let exclude_name_mask = if exclude_terms.is_empty() {
            Vec::new()
        } else {
            index.evaluate_name_mask(|name| {
                exclude_terms
                    .iter()
                    .any(|term| text_contains_excluded_term(name, term, case_sensitive))
            })
        };

        let mut excluded_alias_name_bloom = 0u64;
        let mut excluded_alias_keys = Vec::new();
        let mut excluded_alias_paths = Vec::new();
        if enable_localized_aliases && !exclude_terms.is_empty() {
            let aliases = crate::search::query::alias_index::localized_aliases_for(index);
            let store = index.record_store();
            for entry in &aliases.entries {
                if entry.variants.iter().any(|alias| {
                    exclude_terms.iter().any(|term| {
                        text_contains_excluded_term(&alias.orig, term, case_sensitive)
                    })
                }) {
                    if let Some(hot) = store.get_hot(entry.ordinal) {
                        excluded_alias_name_bloom |= 1u64 << (hot.name & 63);
                        excluded_alias_keys.push((hot.name, hot.path, hot.raw_path));
                        excluded_alias_paths.push(entry.path.clone());
                    }
                }
            }
            excluded_alias_keys.sort_unstable();
            excluded_alias_keys.dedup();
        }

        let exclude_path_leaf_mask = if exclude_rel_single_paths.is_empty() {
            Vec::new()
        } else {
            index.evaluate_name_mask(|name| {
                let folded = crate::cjk::fold_cow(name);
                exclude_rel_single_paths
                    .iter()
                    .any(|pat| folded.as_ref() == pat.as_str())
            })
        };

        let exclude_multi_leaf_mask = if exclude_slash_paths.is_empty() {
            Vec::new()
        } else {
            let leaves: Vec<&str> = exclude_slash_paths
                .iter()
                .filter_map(|p| p.rsplit('/').next())
                .filter(|leaf| !leaf.is_empty())
                .collect();
            if leaves.is_empty() {
                Vec::new()
            } else {
                index.evaluate_name_mask(|name| {
                    let folded = crate::cjk::fold_cow(name);
                    leaves.iter().any(|&leaf| folded.as_ref() == leaf)
                })
            }
        };

        let exclude_parent_mask = if exclude_terms.is_empty()
            && exclude_rel_single_paths.is_empty()
            && exclude_slash_paths.is_empty()
        {
            Vec::new()
        } else {
            index.evaluate_parents_dfs(false, |parent| {
                let matched = exclude_terms
                    .iter()
                    .any(|term| text_contains_excluded_term(parent, term, case_sensitive))
                    || exclude_rel_single_paths
                        .iter()
                        .any(|pat| path_matches_excluded_subpath(parent, pat))
                    || exclude_slash_paths
                        .iter()
                        .any(|pat| path_matches_excluded_subpath(parent, pat));
                (matched, matched && parent.len() > 1)
            })
        };

        let exclude_raw_path_mask = if exclude_terms.is_empty()
            && exclude_rel_single_paths.is_empty()
            && exclude_slash_paths.is_empty()
        {
            Vec::new()
        } else {
            index.evaluate_raw_path_mask(|raw| {
                exclude_terms
                    .iter()
                    .any(|term| text_contains_excluded_term(raw, term, case_sensitive))
                    || exclude_rel_single_paths
                        .iter()
                        .any(|pat| path_matches_excluded_subpath(raw, pat))
                    || exclude_slash_paths
                        .iter()
                        .any(|pat| path_matches_excluded_subpath(raw, pat))
            })
        };

        // 4. 编译多组作用域位掩码（绝对路径走目录树子树区间零 formatting 投影，相对路径走 DFS 剪枝；多组间取交集）
        let non_empty_groups: Vec<Vec<crate::search::path_query::PathCandidate>> = scope_groups
            .iter()
            .filter(|group| !group.is_empty())
            .cloned()
            .collect();
        let has_scope_filter = !non_empty_groups.is_empty();
        let (scope_parent_mask, scope_raw_path_mask) = if let Some((first, rest)) =
            non_empty_groups.split_first()
        {
            let (mut parent_mask, mut raw_mask) = Self::compile_single_scope_masks(index, first);
            for group in rest {
                let (p2, r2) = Self::compile_single_scope_masks(index, group);
                for (a, b) in parent_mask.iter_mut().zip(p2.iter()) {
                    *a &= *b;
                }
                for (a, b) in raw_mask.iter_mut().zip(r2.iter()) {
                    *a &= *b;
                }
            }
            (parent_mask, raw_mask)
        } else {
            (Vec::new(), Vec::new())
        };
        let scope_candidates = non_empty_groups.first().cloned().unwrap_or_default();

        Self {
            has_custom_ext,
            empty_ext_id,
            valid_ext_mask,
            has_type_filter,
            allow_dirs,
            dirs_only,
            has_code_type,
            valid_file_types,
            custom_exts: clean_custom_exts,
            min_size_bytes,
            max_size_bytes,
            has_size_filter,
            min_modified,
            max_modified,
            has_modified_filter,
            has_explicit_type_all: filter.has_explicit_type_all,
            has_scope_filter,
            scope_candidates,
            scope_groups: non_empty_groups,
            scope_parent_mask,
            scope_raw_path_mask,
            has_negative_filter,
            exclude_case_sensitive: case_sensitive,
            exclude_terms,
            exclude_exts,
            exclude_rel_single_paths,
            exclude_slash_paths,
            exclude_ext_mask,
            exclude_name_mask,
            localized_aliases_enabled: enable_localized_aliases,
            excluded_alias_name_bloom,
            excluded_alias_keys,
            excluded_alias_paths,
            exclude_parent_mask,
            exclude_raw_path_mask,
            exclude_path_leaf_mask,
            exclude_multi_leaf_mask,
        }
    }

    /// 评估单条 `EntryView` 是否满足过滤条件。
    pub fn matches_view(&self, view: &EntryView<'_>) -> bool {
        if self.is_passthrough() {
            return true;
        }

        // 0. `in:<scope>` 作用域校验
        let view_parent_cow = (self.has_scope_filter || (self.has_negative_filter && view.raw_path().is_none()))
            .then(|| match view.raw_path() {
                Some(raw) => std::borrow::Cow::Borrowed(crate::compact_index::split_path(raw).0),
                None => view.parent_cow(),
            });
        if self.has_scope_filter {
            let parent = view_parent_cow.as_deref().unwrap_or("");
            let parent_folded = crate::cjk::fold_cow(parent);
            if !self.scope_groups.iter().all(|group| {
                crate::search::path_query::match_scope_candidates(&parent_folded, group).is_some()
            }) {
                return false;
            }
        }

        // 1. 否定排除优先拦截（必须先于正向直通或目录放行执行）
        if self.has_negative_filter {
            if view.is_dir
                && !self.excluded_alias_paths.is_empty()
                && self
                    .excluded_alias_paths
                    .iter()
                    .any(|path| view.path_equals(path))
            {
                return false;
            }
            if !self.exclude_exts.is_empty()
                && self
                    .exclude_exts
                    .iter()
                    .any(|target| ext_matches_folded(view.extension, target))
            {
                return false;
            }
            if let Some(raw) = view.raw_path() {
                if self.exclude_terms.iter().any(|term| {
                    text_contains_excluded_term(view.name, term, self.exclude_case_sensitive)
                        || text_contains_excluded_term(raw, term, self.exclude_case_sensitive)
                }) || self
                    .exclude_rel_single_paths
                    .iter()
                    .chain(self.exclude_slash_paths.iter())
                    .any(|pat| path_matches_excluded_subpath(raw, pat))
                {
                    return false;
                }
            } else {
                let parent = view_parent_cow.as_deref().unwrap_or("");
                if self.exclude_terms.iter().any(|term| {
                    text_contains_excluded_term(view.name, term, self.exclude_case_sensitive)
                        || text_contains_excluded_term(parent, term, self.exclude_case_sensitive)
                }) {
                    return false;
                }
                if !self.exclude_rel_single_paths.is_empty() {
                    let name_folded = crate::cjk::fold_cow(view.name);
                    if self.exclude_rel_single_paths.iter().any(|pat| {
                        name_folded.as_ref() == pat.as_str()
                            || path_matches_excluded_subpath(parent, pat)
                    }) {
                        return false;
                    }
                }
                if self.exclude_slash_paths.iter().any(|pat| {
                    path_matches_excluded_subpath(parent, pat)
                        || full_path_matches_excluded_subpath(parent, view.name, pat)
                }) {
                    return false;
                }
            }
        }

        if self.has_modified_filter
            && (view.modified == 0
                || view.modified < self.min_modified
                || view.modified > self.max_modified)
        {
            return false;
        }

        if !self.has_type_filter && !self.has_custom_ext && !self.has_size_filter {
            return true;
        }
        if view.is_dir {
            if !self.allow_dirs {
                return false;
            }
            if self.dirs_only {
                return view.size >= self.min_size_bytes && view.size <= self.max_size_bytes;
            }
            return !self.has_size_filter;
        }
        if self.dirs_only {
            return false;
        }
        if view.size < self.min_size_bytes || view.size > self.max_size_bytes {
            return false;
        }
        if !self.has_type_filter && !self.has_custom_ext {
            return true;
        }
        if self.has_custom_ext {
            if view.extension.is_empty() && view.name.starts_with('.') && view.name.len() > 1 {
                let dotfile_candidate = &view.name[1..];
                if self
                    .custom_exts
                    .iter()
                    .any(|target| ext_matches_folded(dotfile_candidate, target))
                {
                    return true;
                }
            }
            return self
                .custom_exts
                .iter()
                .any(|target| ext_matches_folded(view.extension, target));
        }
        if self.has_code_type
            && view.extension.is_empty()
            && is_code_special_filename(view.name)
        {
            return true;
        }
        self.valid_file_types
            .iter()
            .any(|ft| ft.matches(false, view.extension))
    }

    /// 评估单条底层 `CompactRecord` 是否满足过滤条件。
    ///
    /// 对于特殊无后缀工程文件或带 `/` 的嵌套排除路径，调用方具备 `CompactIndex` 引用时应优先使用 `matches_record_in`。
    pub fn matches_record<'a>(
        &self,
        record: &CompactRecord,
        get_name: impl FnOnce() -> Option<&'a str>,
    ) -> bool {
        self.matches_record_core(
            None,
            None,
            0,
            crate::compact_index::HotRecord::from_compact(record),
            Some(record.size),
            Some(record.modified),
            get_name,
        )
    }

    /// 结合完整 `CompactIndex` 上下文评估单条底层 `CompactRecord`（支持跨层级否定路径精确判定）。
    pub fn matches_record_in(
        &self,
        index: &CompactIndex,
        record: &CompactRecord,
        name: Option<&str>,
    ) -> bool {
        let hot = crate::compact_index::HotRecord::from_compact(record);
        self.matches_record_core(
            Some(index),
            None,
            0,
            hot,
            Some(record.size),
            Some(record.modified),
            || name.or_else(|| Some(index.record_name_hot(hot))),
        )
    }

    /// 结合完整 `CompactIndex` 上下文评估单条热记录视图（按需懒读 `size`/`modified` 冷列）。
    #[inline]
    pub(crate) fn matches_hot_in(
        &self,
        index: &CompactIndex,
        store: crate::compact_index::RecordStore<'_>,
        ordinal: usize,
        hot: crate::compact_index::HotRecord,
        name: Option<&str>,
    ) -> bool {
        self.matches_record_core(Some(index), Some(store), ordinal, hot, None, None, || {
            name.or_else(|| Some(index.record_name_hot(hot)))
        })
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn matches_record_core<'a>(
        &self,
        index: Option<&CompactIndex>,
        store: Option<crate::compact_index::RecordStore<'_>>,
        ordinal: usize,
        record: crate::compact_index::HotRecord,
        size_opt: Option<u64>,
        modified_opt: Option<u64>,
        get_name: impl FnOnce() -> Option<&'a str>,
    ) -> bool {
        if self.is_passthrough() {
            return true;
        }

        // 0a. `in:<scope>` 作用域位图初筛（单次数组寻址）
        if self.has_scope_filter {
            let in_scope = if record.raw_path {
                self.scope_raw_path_mask
                    .get(record.path as usize)
                    .copied()
                    .unwrap_or(false)
            } else {
                self.scope_parent_mask
                    .get(record.path as usize)
                    .copied()
                    .unwrap_or(false)
            };
            if !in_scope {
                return false;
            }
        }

        // 0b. 否定排除优先拦截（必须先于仅大小放行、目录放行与无正向约束放行）
        if self.has_negative_filter {
            if record.is_dir
                && (self.excluded_alias_name_bloom & (1u64 << (record.name & 63))) != 0
                && self
                    .excluded_alias_keys
                    .binary_search(&(record.name, record.path, record.raw_path))
                    .is_ok()
            {
                return false;
            }
            if self
                .exclude_ext_mask
                .get(record.extension as usize)
                .copied()
                .unwrap_or(false)
            {
                return false;
            }
            if record.raw_path {
                if self
                    .exclude_raw_path_mask
                    .get(record.path as usize)
                    .copied()
                    .unwrap_or(false)
                    || self
                        .exclude_name_mask
                        .get(record.name as usize)
                        .copied()
                        .unwrap_or(false)
                {
                    return false;
                }
            } else {
                if self
                    .exclude_parent_mask
                    .get(record.path as usize)
                    .copied()
                    .unwrap_or(false)
                    || self
                        .exclude_name_mask
                        .get(record.name as usize)
                        .copied()
                        .unwrap_or(false)
                    || self
                        .exclude_path_leaf_mask
                        .get(record.name as usize)
                        .copied()
                        .unwrap_or(false)
                {
                    return false;
                }
                if self
                    .exclude_multi_leaf_mask
                    .get(record.name as usize)
                    .copied()
                    .unwrap_or(false)
                {
                    if let Some(idx) = index {
                        let parent = idx.record_parent_cow_hot(record);
                        let rec_name = idx.record_name_hot(record);
                        if self
                            .exclude_slash_paths
                            .iter()
                            .any(|pat| full_path_matches_excluded_subpath(parent.as_ref(), rec_name, pat))
                        {
                            return false;
                        }
                    }
                }
            }
        }

        if self.has_modified_filter {
            let modified = modified_opt.unwrap_or_else(|| store.map_or(0, |s| s.modified(ordinal)));
            if modified == 0 || modified < self.min_modified || modified > self.max_modified {
                return false;
            }
        }

        if !self.has_type_filter && !self.has_custom_ext && !self.has_size_filter {
            return true;
        }

        // 1. 目录守卫：纯目录检索时按目录项自身大小比对，混排检索时目录不参与大小比较
        if record.is_dir {
            if !self.allow_dirs {
                return false;
            }
            if self.dirs_only {
                if !self.has_size_filter {
                    return true;
                }
                let size = size_opt.unwrap_or_else(|| store.map_or(0, |s| s.size(ordinal)));
                return size >= self.min_size_bytes && size <= self.max_size_bytes;
            }
            return !self.has_size_filter;
        }
        if self.dirs_only {
            return false;
        }

        // 2. 文件大小标量范围比对（无大小约束时跳过冷列读取）
        if self.has_size_filter {
            let size = size_opt.unwrap_or_else(|| store.map_or(0, |s| s.size(ordinal)));
            if size < self.min_size_bytes || size > self.max_size_bytes {
                return false;
            }
        }

        // 3. 用户仅指定大小过滤而无类型与扩展名约束时，直通放行非目录文件
        if !self.has_type_filter && !self.has_custom_ext {
            return true;
        }

        // 4. 扩展名位掩码初筛与特殊代码文件名 / 根点文件兜底
        if self.has_custom_ext {
            let is_empty = self.empty_ext_id == Some(record.extension);
            if is_empty {
                if let Some(name) = get_name() {
                    if name.starts_with('.') && name.len() > 1 {
                        let dotfile_candidate = &name[1..];
                        if self
                            .custom_exts
                            .iter()
                            .any(|target| ext_matches_folded(dotfile_candidate, target))
                        {
                            return true;
                        }
                    }
                }
            }
        } else if self.has_code_type {
            let is_empty = self.empty_ext_id == Some(record.extension);
            if is_empty {
                if let Some(name) = get_name() {
                    if is_code_special_filename(name) {
                        return true;
                    }
                }
            }
        }
        self.valid_ext_mask
            .get(record.extension as usize)
            .copied()
            .unwrap_or(false)
    }
}

