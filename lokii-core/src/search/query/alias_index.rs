use std::any::Any;
use std::collections::HashMap;
use std::path::Path;

use crate::compact_index::{split_path, CompactIndex, DerivedAliasCache, EntryId};
use crate::localized_names::{
    extract_app_localized_names_cached, is_supported_system_dir_path,
    is_system_dir_candidate_name, LocalizedAliasSet, LocalizedNameResolver,
    SystemLocalizedNameResolver, SYSTEM_DIR_CANDIDATE_NAMES,
};
use crate::search::ranking::is_app_bundle_name;
use crate::string_pool::find_ascii_ignore_case;

/// 单个本地化名称变体的原文与预处理折叠串。
#[derive(Debug, Clone)]
pub(crate) struct AliasVariant {
    pub(crate) orig: String,
    pub(crate) folded: String,
}

/// 单个应用包或顶层系统目录的本地化索引项。
#[derive(Debug, Clone)]
pub(crate) struct LocalizedEntryAliases {
    pub(crate) ordinal: usize,
    pub(crate) path: String,
    pub(crate) display_name: String,
    pub(crate) variants: Vec<AliasVariant>,
}

/// 挂靠在主本地 `CompactIndex` 派生槽上的轻量应用与系统目录本地化别名表。
#[derive(Debug, Default)]
pub(crate) struct LocalizedAliasIndex {
    pub(crate) entries: Vec<LocalizedEntryAliases>,
    by_path: HashMap<String, usize>,
}

impl LocalizedAliasIndex {
    #[inline]
    pub(crate) fn display_name_for_path(&self, path: &str) -> Option<&str> {
        self.by_path
            .get(path)
            .and_then(|&idx| self.entries.get(idx))
            .map(|entry| entry.display_name.as_str())
    }
}

impl DerivedAliasCache for LocalizedAliasIndex {
    #[inline]
    fn path_may_affect(&self, path: &str) -> bool {
        path_may_affect_aliases(path)
    }

    #[inline]
    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AliasCandidateKind {
    App,
    SystemDir,
}

#[derive(Debug, Clone)]
pub(crate) struct AliasCandidate {
    pub(crate) ordinal: usize,
    pub(crate) path: String,
    pub(crate) name: String,
    pub(crate) modified: u64,
    pub(crate) kind: AliasCandidateKind,
}

fn is_nested_app_parent(parent: &str) -> bool {
    find_ascii_ignore_case(parent.as_bytes(), b".app/").is_some()
}

fn build_variants(alias_set: LocalizedAliasSet) -> Option<(String, Vec<AliasVariant>)> {
    let display_name = alias_set.display_name?;
    let mut variants = Vec::with_capacity(alias_set.aliases.len());
    for orig in alias_set.aliases {
        if orig.is_empty() {
            continue;
        }
        let folded = crate::cjk::fold_str(&orig);
        variants.push(AliasVariant { orig, folded });
    }
    if variants.is_empty() {
        return None;
    }
    Some((display_name, variants))
}

/// 从 `CompactIndex` 中筛出有资格参与本地化名称索引的顶层 `.app` 包与系统目录候选。
/// 通过扩展名桶与精确哈希桶精准定位候选唯一名，避免首次触达时线性扫描全名表并触发冷缺页；
/// 仅执行纯内存路径筛选，不在索引读锁内触及磁盘或 CoreFoundation。
pub(crate) fn collect_alias_candidates(
    index: &CompactIndex,
    home_dir: Option<&Path>,
) -> Vec<AliasCandidate> {
    let ranked = index.ranked_handle();
    let qv = index.query_view();
    let store = index.record_store();
    let has_overlay = qv.has_overlay();
    let mut candidate_name_ids = Vec::new();
    let mut push_base_dir_name = |name_id: u32| {
        if !(has_overlay && qv.is_overlay_name(name_id)) && ranked.name_meta(name_id).has_dir() {
            candidate_name_ids.push(name_id);
        }
    };

    let app_ext_hash = crate::string_pool::hash_ascii_lower_64(b"app");
    let ranked_len = ranked.len();
    for &rank_pos in ranked.ext_bucket(app_ext_hash) {
        let pos = rank_pos as usize;
        if pos < ranked_len {
            push_base_dir_name(ranked.rank_name_id(pos));
        }
    }

    for &sys_name in SYSTEM_DIR_CANDIDATE_NAMES {
        let h = crate::string_pool::hash_ascii_lower_64(sys_name.as_bytes());
        for &name_id in ranked.exact_bucket(h) {
            push_base_dir_name(name_id);
        }
    }

    if has_overlay {
        for &name_id in qv.overlay_names() {
            if qv.is_ready(name_id) {
                candidate_name_ids.push(name_id);
            }
        }
    }

    candidate_name_ids.sort_unstable();
    candidate_name_ids.dedup();

    let mut candidates = Vec::new();
    let mut path_buf = String::new();

    for name_id in candidate_name_ids {
        let Some(name) = index.name_text(name_id) else {
            continue;
        };
        let is_app = is_app_bundle_name(name);
        let is_sys = !is_app && is_system_dir_candidate_name(name);
        if !is_app && !is_sys {
            continue;
        }
        let bucket = qv.bucket(name_id);
        for &ord_u32 in bucket.entries {
            let ordinal = ord_u32 as usize;
            let Some(hot) = store.get_hot(ordinal) else {
                continue;
            };
            if !hot.is_dir {
                continue;
            }
            let Some(view) = index.view(EntryId(ordinal)) else {
                continue;
            };
            path_buf.clear();
            view.path_into(&mut path_buf);
            if path_buf.starts_with("/Volumes/") {
                continue;
            }
            if is_app {
                let parent = split_path(&path_buf).0;
                if is_nested_app_parent(parent) || parent.contains("/.Trash/") {
                    continue;
                }
                candidates.push(AliasCandidate {
                    ordinal,
                    path: path_buf.clone(),
                    name: name.to_owned(),
                    modified: view.modified,
                    kind: AliasCandidateKind::App,
                });
            } else if is_supported_system_dir_path(Path::new(&path_buf), name, home_dir) {
                candidates.push(AliasCandidate {
                    ordinal,
                    path: path_buf.clone(),
                    name: name.to_owned(),
                    modified: view.modified,
                    kind: AliasCandidateKind::SystemDir,
                });
            }
        }
    }

    candidates
}

/// 在不持有索引读写锁的情况下预热应用包本地化名称缓存，避免首屏或检索线程承受冷读盘开销。
pub(crate) fn prewarm_candidates_cache(candidates: &[AliasCandidate]) {
    for candidate in candidates {
        if candidate.kind == AliasCandidateKind::App {
            let _ = extract_app_localized_names_cached(
                Path::new(&candidate.path),
                &candidate.name,
                candidate.modified,
            );
        }
    }
}

/// 按传入的解析接缝构建内存本地化别名索引，支持生产系统解析与测试确定性注入。
pub(crate) fn build_localized_alias_index_with(
    index: &CompactIndex,
    resolver: &impl LocalizedNameResolver,
) -> LocalizedAliasIndex {
    let candidates = collect_alias_candidates(index, resolver.home_dir());
    let mut entries = Vec::with_capacity(candidates.len());
    let mut by_path = HashMap::with_capacity(candidates.len());

    for candidate in candidates {
        let alias_set = match candidate.kind {
            AliasCandidateKind::App => resolver.resolve_app(
                Path::new(&candidate.path),
                &candidate.name,
                candidate.modified,
            ),
            AliasCandidateKind::SystemDir => match resolver
                .resolve_system_dir(Path::new(&candidate.path), &candidate.name)
            {
                Some(set) => set,
                None => continue,
            },
        };
        let Some((display_name, variants)) = build_variants(alias_set) else {
            continue;
        };
        let idx = entries.len();
        by_path.insert(candidate.path.clone(), idx);
        entries.push(LocalizedEntryAliases {
            ordinal: candidate.ordinal,
            path: candidate.path,
            display_name,
            variants,
        });
    }

    LocalizedAliasIndex { entries, by_path }
}

/// 使用生产环境解析适配器获取或惰性初始化挂载于 `CompactIndex` 的别名表。
#[inline]
pub(crate) fn localized_aliases_for(index: &CompactIndex) -> &LocalizedAliasIndex {
    index.derived_cache_or_init(|| {
        let resolver = SystemLocalizedNameResolver::new();
        build_localized_alias_index_with(index, &resolver)
    })
}

/// 在预热路径复用已构造的解析适配器获取或初始化别名表，避免重复解析系统家目录。
#[inline]
pub(crate) fn localized_aliases_for_with<'a>(
    index: &'a CompactIndex,
    resolver: &impl LocalizedNameResolver,
) -> &'a LocalizedAliasIndex {
    index.derived_cache_or_init(|| build_localized_alias_index_with(index, resolver))
}

/// 判断新增或变更路径是否可能影响 `.app` 包或顶层系统目录，用于无物化场景跳过无关失效。
#[inline]
pub(crate) fn path_may_affect_aliases(path: &str) -> bool {
    let name = split_path(path).1;
    is_app_bundle_name(name)
        || is_system_dir_candidate_name(name)
        || find_ascii_ignore_case(path.as_bytes(), b".app").is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indexer::FileEntry;
    use std::path::PathBuf;

    struct StubResolver {
        home: PathBuf,
        apps: HashMap<String, LocalizedAliasSet>,
        sys_dirs: HashMap<String, LocalizedAliasSet>,
    }

    impl LocalizedNameResolver for StubResolver {
        fn home_dir(&self) -> Option<&Path> {
            Some(&self.home)
        }

        fn resolve_app(&self, path: &Path, _disk_name: &str, _modified: u64) -> LocalizedAliasSet {
            self.apps
                .get(&path.to_string_lossy().into_owned())
                .cloned()
                .unwrap_or_default()
        }

        fn resolve_system_dir(&self, path: &Path, _disk_name: &str) -> Option<LocalizedAliasSet> {
            self.sys_dirs
                .get(&path.to_string_lossy().into_owned())
                .cloned()
        }
    }

    fn dir(name: &str, path: &str, ext: &str) -> FileEntry {
        FileEntry {
            name: name.to_string(),
            path: path.to_string(),
            is_dir: true,
            size: 0,
            modified: 1_700_000_000,
            created_at: 1_700_000_000,
            extension: ext.to_string(),
        }
    }

    #[test]
    fn resolver_seam_filters_ineligible_paths_and_injects_deterministic_aliases() {
        let home = PathBuf::from("/Users/tester");
        let index = CompactIndex::from_entries([
            dir("WeChat.app", "/Applications/WeChat.app", "app"),
            dir(
                "Helper.app",
                "/Applications/WeChat.app/Contents/MacOS/Helper.app",
                "app",
            ),
            dir("Old.app", "/Users/tester/.Trash/Old.app", "app"),
            dir("Ext.app", "/Volumes/SSD/Ext.app", "app"),
            dir("Desktop", "/Users/tester/Desktop", ""),
            dir("Desktop", "/Users/tester/Work/Desktop", ""),
            dir("Documents", "/Users/tester/Documents", ""),
            dir("Applications", "/Applications", ""),
        ])
        .unwrap();

        let mut apps = HashMap::new();
        apps.insert(
            "/Applications/WeChat.app".to_string(),
            LocalizedAliasSet {
                display_name: Some("微信".to_string()),
                aliases: vec!["微信".to_string(), "weixin".to_string()],
            },
        );
        apps.insert(
            "/Applications/WeChat.app/Contents/MacOS/Helper.app".to_string(),
            LocalizedAliasSet {
                display_name: Some("助手".to_string()),
                aliases: vec!["助手".to_string()],
            },
        );

        let mut sys_dirs = HashMap::new();
        sys_dirs.insert(
            "/Users/tester/Desktop".to_string(),
            LocalizedAliasSet {
                display_name: Some("桌面".to_string()),
                aliases: vec!["桌面".to_string()],
            },
        );
        sys_dirs.insert(
            "/Users/tester/Documents".to_string(),
            LocalizedAliasSet {
                display_name: Some("文稿".to_string()),
                aliases: vec!["文稿".to_string(), "文档".to_string()],
            },
        );
        sys_dirs.insert(
            "/Applications".to_string(),
            LocalizedAliasSet {
                display_name: Some("应用程序".to_string()),
                aliases: vec!["应用程序".to_string()],
            },
        );

        let resolver = StubResolver {
            home,
            apps,
            sys_dirs,
        };
        let built = localized_aliases_for_with(&index, &resolver);

        assert_eq!(built.display_name_for_path("/Applications/WeChat.app"), Some("微信"));
        assert_eq!(built.display_name_for_path("/Users/tester/Desktop"), Some("桌面"));
        assert_eq!(built.display_name_for_path("/Users/tester/Documents"), Some("文稿"));
        assert_eq!(built.display_name_for_path("/Applications"), Some("应用程序"));
        assert_eq!(built.display_name_for_path("/Users/tester/Work/Desktop"), None);
        assert_eq!(
            built.display_name_for_path("/Applications/WeChat.app/Contents/MacOS/Helper.app"),
            None
        );
        assert_eq!(built.display_name_for_path("/Users/tester/.Trash/Old.app"), None);
        assert_eq!(built.display_name_for_path("/Volumes/SSD/Ext.app"), None);
        assert!(index.has_derived_cache());
    }
}
