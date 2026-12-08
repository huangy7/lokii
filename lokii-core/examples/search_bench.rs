use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::time::Instant;

use lokii_core::compact_index::IndexMemoryStats;
use lokii_core::indexer::{FileEntry, IndexStore};
use lokii_core::search::{
    search_store, AdvancedSearchResult, CaseSensitivity, QueryFilter, SearchMode, SearchRequest,
    SearchSort,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, PartialEq, Eq)]
enum BenchShape {
    Realistic,
    Unique,
    Mixed,
}

impl BenchShape {
    fn parse(raw: &str) -> Self {
        match raw {
            "unique" => Self::Unique,
            "mixed" => Self::Mixed,
            _ => Self::Realistic,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Realistic => "realistic",
            Self::Unique => "unique",
            Self::Mixed => "mixed",
        }
    }
}

struct BenchCaseSpec {
    id: String,
    category: &'static str,
    query: String,
    mode: SearchMode,
    sort: SearchSort,
    case_sensitivity: CaseSensitivity,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct MemoryReport {
    records_bytes: usize,
    pools_estimated_bytes: usize,
    query_index_bytes: usize,
    total_estimated_bytes: usize,
}

impl From<IndexMemoryStats> for MemoryReport {
    fn from(stats: IndexMemoryStats) -> Self {
        Self {
            records_bytes: stats.records_bytes,
            pools_estimated_bytes: stats.pools_estimated_bytes,
            query_index_bytes: stats.query_index_bytes,
            total_estimated_bytes: stats.total_estimated_bytes,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CaseReport {
    id: String,
    category: String,
    query: String,
    mode: String,
    sort: String,
    limit: usize,
    p50_ms: f64,
    p95_ms: f64,
    max_ms: f64,
    result_count: usize,
    fingerprint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BenchReport {
    track: String,
    entries: usize,
    unique_names: usize,
    unique_parents: usize,
    shape: String,
    cache_path: Option<String>,
    build_ms: f64,
    warm_ms: f64,
    warmup_iters: usize,
    bench_iters: usize,
    memory: MemoryReport,
    cases: Vec<CaseReport>,
}

struct SplitMix64(u64);

impl SplitMix64 {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn next_usize(&mut self, bound: usize) -> usize {
        if bound <= 1 {
            return 0;
        }
        (self.next_u64() as usize) % bound
    }
}

fn generate_synthetic_entries(count: usize, shape: BenchShape) -> Vec<FileEntry> {
    let mut rng = SplitMix64(0x2026_1208_5a5a_c3c3);
    let mut records = Vec::with_capacity(count);

    let shared_stems = [
        "index",
        "main",
        "lib",
        "mod",
        "config",
        "settings",
        "readme",
        "package",
        "cargo",
        "utils",
        "helper",
        "types",
        "error",
        "server",
        "client",
        "router",
        "handler",
        "service",
        "model",
        "schema",
        "test",
        "spec",
        "user_config",
        "build",
    ];
    let shared_exts = ["rs", "ts", "tsx", "json", "md", "toml", "txt", "py", "swift", "log"];
    let cjk_names = [
        ("开发规范.md", "md"),
        ("開發規範.md", "md"),
        ("架构设计文档.pdf", "pdf"),
        ("项目周报_2026.docx", "docx"),
        ("性能测试报告.txt", "txt"),
    ];
    let dotfiles = [
        ".gitignore",
        ".env",
        ".editorconfig",
        ".DS_Store",
        ".cargo_lock",
    ];
    let dir_segments = [
        "src",
        "components",
        "services",
        "tests",
        "assets",
        "docs",
        "scripts",
        "Desktop",
        "Downloads",
        "Documents",
    ];

    let parent_buckets = match shape {
        BenchShape::Unique => (count / 2).max(1),
        BenchShape::Realistic => (count / 6).max(64),
        BenchShape::Mixed => (count / 12).max(64),
    };

    for ordinal in 0..count {
        let roll = rng.next_usize(1000);
        let (name, extension, is_dir): (String, String, bool) = match shape {
            BenchShape::Unique => {
                if ordinal < 16 {
                    match ordinal {
                        0 => ("Foo.app".into(), "app".into(), false),
                        1 => ("Foo.app".into(), "app".into(), true),
                        2 => (".gitignore".into(), "".into(), false),
                        3 => ("开发规范.md".into(), "md".into(), false),
                        4 => ("archive.tar.gz".into(), "gz".into(), false),
                        5 => ("Makefile".into(), "".into(), false),
                        _ => (format!("file_{ordinal:07}.rs"), "rs".into(), false),
                    }
                } else {
                    let ext = if ordinal % 7 == 0 {
                        "txt"
                    } else if ordinal % 11 == 0 {
                        "ts"
                    } else {
                        "rs"
                    };
                    (format!("file_{ordinal:07}.{ext}"), ext.into(), ordinal % 29 == 0)
                }
            }
            BenchShape::Realistic => {
                if roll < 320 {
                    // 唯一文件名占比约 32%
                    let ext = shared_exts[rng.next_usize(shared_exts.len())];
                    if ordinal % 97 == 0 {
                        (format!("archive_{ordinal:07}.tar.gz"), "gz".into(), false)
                    } else {
                        (format!("file_{ordinal:07}.{ext}"), ext.into(), ordinal % 31 == 0)
                    }
                } else if roll < 380 {
                    let dot = dotfiles[ordinal % dotfiles.len()];
                    (dot.into(), "".into(), false)
                } else if roll < 420 {
                    let (cjk, ext) = cjk_names[ordinal % cjk_names.len()];
                    (cjk.into(), ext.into(), false)
                } else if roll < 445 {
                    let is_bundle_dir = ordinal % 3 != 0;
                    let idx = ordinal % 12;
                    let name = if idx == 0 {
                        "Foo.app".to_string()
                    } else {
                        format!("SampleApp{idx:02}.app")
                    };
                    (name, "app".into(), is_bundle_dir)
                } else if roll < 470 {
                    let noext = ["Makefile", "LICENSE", "Dockerfile", "CHANGELOG", "noext"];
                    (noext[ordinal % noext.len()].into(), "".into(), ordinal % 5 == 0)
                } else {
                    // 约 53% 落入不同重名桶（含 100..500 个高频名及超大热桶）
                    let stem = shared_stems[ordinal % shared_stems.len()];
                    let ext = shared_exts[(ordinal / shared_stems.len()) % shared_exts.len()];
                    let variant = (ordinal / 7) % 18;
                    if variant == 0 {
                        (format!("{stem}.{ext}"), ext.into(), false)
                    } else {
                        (format!("file_{variant:03}.{ext}"), ext.into(), false)
                    }
                }
            }
            BenchShape::Mixed => {
                if ordinal % 4 == 0 {
                    let (cjk, ext) = cjk_names[ordinal % cjk_names.len()];
                    (cjk.into(), ext.into(), false)
                } else if ordinal % 4 == 1 {
                    (format!("file_{ordinal:07}.rs"), "rs".into(), ordinal % 37 == 0)
                } else {
                    (format!("file_{:03}.rs", ordinal % 100), "rs".into(), false)
                }
            }
        };

        let parent_path = match shape {
            BenchShape::Unique => {
                let pid = if ordinal >= 10_000 && ordinal < 10_250 {
                    // 确保目标目录含约 250 条记录，稳定衡量小目录 in: 延迟
                    1234
                } else {
                    ordinal % parent_buckets
                };
                if ordinal == 0 {
                    "/".to_string()
                } else if ordinal == 1 {
                    "/a/b/c/d/e/f/g/h/i/j/k/l/m/n/o/".to_string()
                } else if ordinal == 2 {
                    "/.hidden_dir/sub/".to_string()
                } else {
                    format!("/synthetic/developer/project_{pid:07}/src/long_directory_component/")
                }
            }
            BenchShape::Mixed => {
                let pid = if ordinal >= 20_000 && ordinal < 20_250 {
                    1234
                } else {
                    (ordinal / 100) % parent_buckets
                };
                format!("/synthetic/developer/project_{pid:07}/src/long_directory_component/")
            }
            BenchShape::Realistic => {
                let pid = if ordinal >= 10_000 && ordinal < 10_240 {
                    1234
                } else {
                    rng.next_usize(parent_buckets)
                };
                if pid == 1234 {
                    "/Users/tester/developer/project_0001234/src/".to_string()
                } else {
                    let depth = 2 + (pid % 11); // 深度 2..=12 层
                    let hidden_parent = (pid % 17) == 0;
                    let mut p = String::from("/Users/tester/");
                    if hidden_parent {
                        p.push_str(".hidden_workspace/");
                    }
                    p.push_str(&format!("ws_{:05}/", pid % 10000));
                    for d in 0..(depth.saturating_sub(2)) {
                        let seg = dir_segments[(pid + d) % dir_segments.len()];
                        p.push_str(seg);
                        p.push('/');
                    }
                    p
                }
            }
        };

        let path = if parent_path == "/" {
            format!("/{name}")
        } else {
            format!("{parent_path}{name}")
        };

        records.push(FileEntry {
            name,
            path,
            is_dir,
            size: (rng.next_u64() % (64 * 1024 * 1024)) + 64,
            modified: 1_700_000_000 + (rng.next_u64() % 30_000_000),
            created_at: 1_650_000_000 + (rng.next_u64() % 20_000_000),
            extension,
        });
    }

    records
}

fn synthetic_case_specs(shape: BenchShape) -> Vec<BenchCaseSpec> {
    let small_abs_dir = match shape {
        BenchShape::Realistic => "/Users/tester/developer/project_0001234/src",
        BenchShape::Unique | BenchShape::Mixed => "/synthetic/developer/project_0001234",
    };

    vec![
        BenchCaseSpec {
            id: "substring_broad".into(),
            category: "substring",
            query: "file".into(),
            mode: SearchMode::Substring,
            sort: SearchSort::Relevance,
            case_sensitivity: CaseSensitivity::Auto,
        },
        BenchCaseSpec {
            id: "substring_narrow".into(),
            category: "substring",
            query: "file_001".into(),
            mode: SearchMode::Substring,
            sort: SearchSort::Relevance,
            case_sensitivity: CaseSensitivity::Auto,
        },
        BenchCaseSpec {
            id: "substring_multi".into(),
            category: "substring",
            query: "user config".into(),
            mode: SearchMode::Substring,
            sort: SearchSort::Relevance,
            case_sensitivity: CaseSensitivity::Auto,
        },
        BenchCaseSpec {
            id: "substring_dotfile".into(),
            category: "substring",
            query: ".gitignore".into(),
            mode: SearchMode::Substring,
            sort: SearchSort::Relevance,
            case_sensitivity: CaseSensitivity::Auto,
        },
        BenchCaseSpec {
            id: "substring_pinyin".into(),
            category: "substring",
            query: "kaifa".into(),
            mode: SearchMode::Substring,
            sort: SearchSort::Relevance,
            case_sensitivity: CaseSensitivity::Auto,
        },
        BenchCaseSpec {
            id: "substring_empty_pos_filter".into(),
            category: "substring",
            query: "type:code".into(),
            mode: SearchMode::Substring,
            sort: SearchSort::Relevance,
            case_sensitivity: CaseSensitivity::Auto,
        },
        BenchCaseSpec {
            id: "substring_miss".into(),
            category: "substring",
            query: "missing-needle-xyz".into(),
            mode: SearchMode::Auto,
            sort: SearchSort::Relevance,
            case_sensitivity: CaseSensitivity::Auto,
        },
        BenchCaseSpec {
            id: "ext_rs".into(),
            category: "extension",
            query: ".rs".into(),
            mode: SearchMode::Auto,
            sort: SearchSort::Relevance,
            case_sensitivity: CaseSensitivity::Auto,
        },
        BenchCaseSpec {
            id: "ext_bare_dot".into(),
            category: "extension",
            query: ".".into(),
            mode: SearchMode::Auto,
            sort: SearchSort::Relevance,
            case_sensitivity: CaseSensitivity::Auto,
        },
        BenchCaseSpec {
            id: "wildcard_ext".into(),
            category: "wildcard",
            query: "*.rs".into(),
            mode: SearchMode::Wildcard,
            sort: SearchSort::Relevance,
            case_sensitivity: CaseSensitivity::Auto,
        },
        BenchCaseSpec {
            id: "wildcard_multidot".into(),
            category: "wildcard",
            query: "*.tar.gz".into(),
            mode: SearchMode::Wildcard,
            sort: SearchSort::Relevance,
            case_sensitivity: CaseSensitivity::Auto,
        },
        BenchCaseSpec {
            id: "wildcard_prefix".into(),
            category: "wildcard",
            query: "file*".into(),
            mode: SearchMode::Wildcard,
            sort: SearchSort::Relevance,
            case_sensitivity: CaseSensitivity::Auto,
        },
        BenchCaseSpec {
            id: "wildcard_infix".into(),
            category: "wildcard",
            query: "*001*".into(),
            mode: SearchMode::Wildcard,
            sort: SearchSort::Relevance,
            case_sensitivity: CaseSensitivity::Auto,
        },
        BenchCaseSpec {
            id: "wildcard_star".into(),
            category: "wildcard",
            query: "*".into(),
            mode: SearchMode::Wildcard,
            sort: SearchSort::Relevance,
            case_sensitivity: CaseSensitivity::Auto,
        },
        BenchCaseSpec {
            id: "regex_prefix".into(),
            category: "regex",
            query: "regex:^file_00".into(),
            mode: SearchMode::Regex,
            sort: SearchSort::Relevance,
            case_sensitivity: CaseSensitivity::Auto,
        },
        BenchCaseSpec {
            id: "fuzzy_short".into(),
            category: "fuzzy",
            query: "f001".into(),
            mode: SearchMode::Fuzzy,
            sort: SearchSort::Relevance,
            case_sensitivity: CaseSensitivity::Auto,
        },
        BenchCaseSpec {
            id: "path_in_abs_word".into(),
            category: "path",
            query: format!("in:{small_abs_dir} file"),
            mode: SearchMode::Auto,
            sort: SearchSort::Relevance,
            case_sensitivity: CaseSensitivity::Auto,
        },
        BenchCaseSpec {
            id: "path_in_abs_only".into(),
            category: "path",
            query: format!("in:{small_abs_dir}"),
            mode: SearchMode::Auto,
            sort: SearchSort::Relevance,
            case_sensitivity: CaseSensitivity::Auto,
        },
        BenchCaseSpec {
            id: "path_rel_dir".into(),
            category: "path",
            query: "src/".into(),
            mode: SearchMode::Auto,
            sort: SearchSort::Relevance,
            case_sensitivity: CaseSensitivity::Auto,
        },
        BenchCaseSpec {
            id: "path_dir_and_name".into(),
            category: "path",
            query: "src/file_001".into(),
            mode: SearchMode::Auto,
            sort: SearchSort::Relevance,
            case_sensitivity: CaseSensitivity::Auto,
        },
        BenchCaseSpec {
            id: "disjunction_or".into(),
            category: "disjunction",
            query: "file_001 | archive.tar.gz".into(),
            mode: SearchMode::Auto,
            sort: SearchSort::Relevance,
            case_sensitivity: CaseSensitivity::Auto,
        },
        BenchCaseSpec {
            id: "sort_modified_ext".into(),
            category: "custom_sort",
            query: ".rs".into(),
            mode: SearchMode::Auto,
            sort: SearchSort::ModifiedDesc,
            case_sensitivity: CaseSensitivity::Auto,
        },
        BenchCaseSpec {
            id: "sort_size_in_abs".into(),
            category: "custom_sort",
            query: format!("in:{small_abs_dir}"),
            mode: SearchMode::Auto,
            sort: SearchSort::SizeDesc,
            case_sensitivity: CaseSensitivity::Auto,
        },
        BenchCaseSpec {
            id: "sort_modified_word".into(),
            category: "custom_sort",
            query: "file".into(),
            mode: SearchMode::Substring,
            sort: SearchSort::ModifiedDesc,
            case_sensitivity: CaseSensitivity::Auto,
        },
    ]
}

fn sample_real_cache_specs(store: &IndexStore) -> Vec<BenchCaseSpec> {
    let read = store.read();
    let mut ext_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut parent_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut token_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut rel_seg_counts: BTreeMap<String, usize> = BTreeMap::new();

    for (_id, view) in read.iter() {
        if !view.is_dir && !view.extension.is_empty() && view.extension.is_ascii() {
            let ext = view.extension.to_ascii_lowercase();
            if ext.len() <= 10 && ext.bytes().all(|b| b.is_ascii_alphanumeric()) {
                *ext_counts.entry(ext).or_insert(0) += 1;
            }
        }
        if view.parent.len() > 2 && view.parent.starts_with('/') && !view.parent.contains(' ') {
            let trimmed = view.parent.trim_end_matches('/');
            if !trimmed.is_empty() {
                *parent_counts.entry(trimmed.to_string()).or_insert(0) += 1;
            }
        }
        for seg in view.parent.split('/').filter(|s| s.len() >= 3 && s.is_ascii() && !s.contains(' ')) {
            *rel_seg_counts.entry(seg.to_string()).or_insert(0) += 1;
        }
        for tok in view
            .name
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|t| t.len() >= 3 && t.len() <= 16)
        {
            *token_counts.entry(tok.to_ascii_lowercase()).or_insert(0) += 1;
        }
    }

    let mut exts: Vec<(String, usize)> = ext_counts.into_iter().collect();
    exts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let top_ext = exts.first().map(|e| e.0.clone()).unwrap_or_else(|| "json".into());
    let mid_ext = exts
        .get(exts.len().min(6) / 2)
        .map(|e| e.0.clone())
        .unwrap_or_else(|| top_ext.clone());

    let mut tokens: Vec<(String, usize)> = token_counts.into_iter().collect();
    tokens.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let broad_tok = tokens
        .iter()
        .find(|(t, _)| t.len() >= 4)
        .map(|t| t.0.clone())
        .unwrap_or_else(|| "index".into());
    let narrow_tok = tokens
        .iter()
        .find(|(t, c)| t.len() >= 5 && *c >= 10 && *c <= 300)
        .or_else(|| tokens.last())
        .map(|t| t.0.clone())
        .unwrap_or_else(|| "config".into());

    let mut small_parents: Vec<(String, usize)> = parent_counts
        .into_iter()
        .filter(|(_, c)| (30..=500).contains(c))
        .collect();
    small_parents.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let abs_dir = small_parents
        .first()
        .map(|(p, _)| p.clone())
        .unwrap_or_else(|| "/Users".into());

    let mut rel_segs: Vec<(String, usize)> = rel_seg_counts.into_iter().collect();
    rel_segs.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let rel_dir = rel_segs
        .iter()
        .find(|(s, c)| *c >= 20 && *c <= 20_000 && !s.starts_with('.'))
        .or_else(|| rel_segs.first())
        .map(|(s, _)| s.clone())
        .unwrap_or_else(|| "src".into());

    drop(read);

    let broad_prefix: String = broad_tok.chars().take(3).collect();
    vec![
        BenchCaseSpec {
            id: "real_substring_broad".into(),
            category: "substring",
            query: broad_tok.clone(),
            mode: SearchMode::Substring,
            sort: SearchSort::Relevance,
            case_sensitivity: CaseSensitivity::Auto,
        },
        BenchCaseSpec {
            id: "real_substring_narrow".into(),
            category: "substring",
            query: narrow_tok.clone(),
            mode: SearchMode::Substring,
            sort: SearchSort::Relevance,
            case_sensitivity: CaseSensitivity::Auto,
        },
        BenchCaseSpec {
            id: "real_substring_multi".into(),
            category: "substring",
            query: format!("{broad_tok} {narrow_tok}"),
            mode: SearchMode::Substring,
            sort: SearchSort::Relevance,
            case_sensitivity: CaseSensitivity::Auto,
        },
        BenchCaseSpec {
            id: "real_substring_dotfile".into(),
            category: "substring",
            query: ".gitignore".into(),
            mode: SearchMode::Substring,
            sort: SearchSort::Relevance,
            case_sensitivity: CaseSensitivity::Auto,
        },
        BenchCaseSpec {
            id: "real_substring_empty_pos".into(),
            category: "substring",
            query: "type:code".into(),
            mode: SearchMode::Substring,
            sort: SearchSort::Relevance,
            case_sensitivity: CaseSensitivity::Auto,
        },
        BenchCaseSpec {
            id: "real_ext_top".into(),
            category: "extension",
            query: format!(".{top_ext}"),
            mode: SearchMode::Auto,
            sort: SearchSort::Relevance,
            case_sensitivity: CaseSensitivity::Auto,
        },
        BenchCaseSpec {
            id: "real_ext_mid".into(),
            category: "extension",
            query: format!(".{mid_ext}"),
            mode: SearchMode::Auto,
            sort: SearchSort::Relevance,
            case_sensitivity: CaseSensitivity::Auto,
        },
        BenchCaseSpec {
            id: "real_ext_bare_dot".into(),
            category: "extension",
            query: ".".into(),
            mode: SearchMode::Auto,
            sort: SearchSort::Relevance,
            case_sensitivity: CaseSensitivity::Auto,
        },
        BenchCaseSpec {
            id: "real_wildcard_ext".into(),
            category: "wildcard",
            query: format!("*.{top_ext}"),
            mode: SearchMode::Wildcard,
            sort: SearchSort::Relevance,
            case_sensitivity: CaseSensitivity::Auto,
        },
        BenchCaseSpec {
            id: "real_wildcard_prefix".into(),
            category: "wildcard",
            query: format!("{broad_tok}*"),
            mode: SearchMode::Wildcard,
            sort: SearchSort::Relevance,
            case_sensitivity: CaseSensitivity::Auto,
        },
        BenchCaseSpec {
            id: "real_wildcard_infix".into(),
            category: "wildcard",
            query: format!("*{narrow_tok}*"),
            mode: SearchMode::Wildcard,
            sort: SearchSort::Relevance,
            case_sensitivity: CaseSensitivity::Auto,
        },
        BenchCaseSpec {
            id: "real_wildcard_star".into(),
            category: "wildcard",
            query: "*".into(),
            mode: SearchMode::Wildcard,
            sort: SearchSort::Relevance,
            case_sensitivity: CaseSensitivity::Auto,
        },
        BenchCaseSpec {
            id: "real_regex_prefix".into(),
            category: "regex",
            query: format!("regex:^{broad_prefix}"),
            mode: SearchMode::Regex,
            sort: SearchSort::Relevance,
            case_sensitivity: CaseSensitivity::Auto,
        },
        BenchCaseSpec {
            id: "real_fuzzy_short".into(),
            category: "fuzzy",
            query: broad_prefix,
            mode: SearchMode::Fuzzy,
            sort: SearchSort::Relevance,
            case_sensitivity: CaseSensitivity::Auto,
        },
        BenchCaseSpec {
            id: "real_path_in_abs_word".into(),
            category: "path",
            query: format!("in:{abs_dir} {broad_tok}"),
            mode: SearchMode::Auto,
            sort: SearchSort::Relevance,
            case_sensitivity: CaseSensitivity::Auto,
        },
        BenchCaseSpec {
            id: "real_path_in_abs_only".into(),
            category: "path",
            query: format!("in:{abs_dir}"),
            mode: SearchMode::Auto,
            sort: SearchSort::Relevance,
            case_sensitivity: CaseSensitivity::Auto,
        },
        BenchCaseSpec {
            id: "real_path_rel_dir".into(),
            category: "path",
            query: format!("{rel_dir}/"),
            mode: SearchMode::Auto,
            sort: SearchSort::Relevance,
            case_sensitivity: CaseSensitivity::Auto,
        },
        BenchCaseSpec {
            id: "real_disjunction_or".into(),
            category: "disjunction",
            query: format!("{broad_tok} | {narrow_tok}"),
            mode: SearchMode::Auto,
            sort: SearchSort::Relevance,
            case_sensitivity: CaseSensitivity::Auto,
        },
        BenchCaseSpec {
            id: "real_sort_modified_ext".into(),
            category: "custom_sort",
            query: format!(".{top_ext}"),
            mode: SearchMode::Auto,
            sort: SearchSort::ModifiedDesc,
            case_sensitivity: CaseSensitivity::Auto,
        },
        BenchCaseSpec {
            id: "real_sort_size_in_abs".into(),
            category: "custom_sort",
            query: format!("in:{abs_dir}"),
            mode: SearchMode::Auto,
            sort: SearchSort::SizeDesc,
            case_sensitivity: CaseSensitivity::Auto,
        },
    ]
}

fn compute_fingerprint(results: &[AdvancedSearchResult]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    let mix = |h: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *h ^= b as u64;
            *h = h.wrapping_mul(0x0100_0000_01b3);
        }
    };
    mix(&mut h, &(results.len() as u64).to_le_bytes());
    for item in results {
        mix(&mut h, item.entry.path.as_bytes());
        mix(&mut h, &[0xff]);
        mix(&mut h, item.entry.name.as_bytes());
        mix(&mut h, &item.score.to_bits().to_le_bytes());
        mix(&mut h, &(item.match_positions.len() as u64).to_le_bytes());
        for &(s, e) in &item.match_positions {
            mix(&mut h, &(s as u64).to_le_bytes());
            mix(&mut h, &(e as u64).to_le_bytes());
        }
        mix(
            &mut h,
            &(item.parent_match_positions.len() as u64).to_le_bytes(),
        );
        for &(s, e) in &item.parent_match_positions {
            mix(&mut h, &(s as u64).to_le_bytes());
            mix(&mut h, &(e as u64).to_le_bytes());
        }
    }
    h
}

fn percentile_ms(sorted_samples: &[f64], p: f64) -> f64 {
    if sorted_samples.is_empty() {
        return 0.0;
    }
    let idx = ((sorted_samples.len() - 1) as f64 * p).round() as usize;
    sorted_samples[idx.min(sorted_samples.len() - 1)]
}

fn run_bench_cases(
    store: &IndexStore,
    specs: &[BenchCaseSpec],
    warmup_iters: usize,
    bench_iters: usize,
) -> Vec<CaseReport> {
    let mut reports = Vec::with_capacity(specs.len() * 2);
    for spec in specs {
        for &limit in &[50usize, 500usize] {
            let req = SearchRequest {
                query: &spec.query,
                mode: spec.mode,
                filter: QueryFilter::default(),
                case_sensitivity: spec.case_sensitivity,
                max_results: limit,
                sort: spec.sort,
            };

            let mut baseline_fp = 0u64;
            let mut result_count = 0usize;
            for w in 0..warmup_iters {
                let outcome = search_store(store, &req);
                if w == 0 {
                    result_count = outcome.results.len();
                    baseline_fp = compute_fingerprint(&outcome.results);
                }
                std::hint::black_box(&outcome.results);
            }

            let mut samples = Vec::with_capacity(bench_iters);
            for i in 0..bench_iters {
                let t0 = Instant::now();
                let outcome = search_store(store, &req);
                let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
                if warmup_iters == 0 && i == 0 {
                    result_count = outcome.results.len();
                    baseline_fp = compute_fingerprint(&outcome.results);
                } else {
                    let fp = compute_fingerprint(&outcome.results);
                    assert_eq!(
                        fp, baseline_fp,
                        "non-deterministic result detected for case={} limit={limit}",
                        spec.id
                    );
                }
                samples.push(elapsed_ms);
            }
            samples.sort_by(f64::total_cmp);

            reports.push(CaseReport {
                id: spec.id.clone(),
                category: spec.category.to_string(),
                query: spec.query.clone(),
                mode: format!("{:?}", spec.mode),
                sort: format!("{:?}", spec.sort),
                limit,
                p50_ms: percentile_ms(&samples, 0.50),
                p95_ms: percentile_ms(&samples, 0.95),
                max_ms: samples.last().copied().unwrap_or(0.0),
                result_count,
                fingerprint: format!("{baseline_fp:016x}"),
            });
        }
    }
    reports
}

fn compare_with_baseline(report: &BenchReport, baseline_path: &str) -> Result<(), String> {
    let raw = std::fs::read_to_string(baseline_path)
        .map_err(|e| format!("failed to read baseline json `{baseline_path}`: {e}"))?;
    let base: BenchReport = serde_json::from_str(&raw)
        .map_err(|e| format!("failed to parse baseline json `{baseline_path}`: {e}"))?;

    let mut base_map: HashMap<(&str, usize), &CaseReport> = HashMap::new();
    for c in &base.cases {
        base_map.insert((c.id.as_str(), c.limit), c);
    }

    println!("\n=== Comparison vs Baseline ({baseline_path}) ===");
    println!(
        "{:<28} {:>5} | {:>9} -> {:>9} ({:>6}) | {:>9} -> {:>9} ({:>6}) | FP",
        "Case", "Lim", "Base p50", "Curr p50", "Speed", "Base p95", "Curr p95", "Speed"
    );
    println!("{}", "-".repeat(106));

    let mut mismatches = Vec::new();
    for curr in &report.cases {
        if let Some(prev) = base_map.get(&(curr.id.as_str(), curr.limit)) {
            let sp50 = if curr.p50_ms > 0.0 {
                prev.p50_ms / curr.p50_ms
            } else {
                0.0
            };
            let sp95 = if curr.p95_ms > 0.0 {
                prev.p95_ms / curr.p95_ms
            } else {
                0.0
            };
            let fp_ok =
                prev.fingerprint == curr.fingerprint && prev.result_count == curr.result_count;
            let fp_tag = if fp_ok { "OK" } else { "MISMATCH!" };
            if !fp_ok {
                mismatches.push(format!(
                    "{} (limit={}): baseline count={} fp={}, current count={} fp={}",
                    curr.id,
                    curr.limit,
                    prev.result_count,
                    prev.fingerprint,
                    curr.result_count,
                    curr.fingerprint
                ));
            }
            println!(
                "{:<28} {:>5} | {:>7.3}ms -> {:>7.3}ms ({:>5.2}x) | {:>7.3}ms -> {:>7.3}ms ({:>5.2}x) | {}",
                curr.id,
                curr.limit,
                prev.p50_ms,
                curr.p50_ms,
                sp50,
                prev.p95_ms,
                curr.p95_ms,
                sp95,
                fp_tag
            );
        }
    }

    let mem_delta = report.memory.total_estimated_bytes as isize
        - base.memory.total_estimated_bytes as isize;
    println!(
        "\nMemory: baseline={:.2} MB, current={:.2} MB, delta={:+.2} MB (query_index={:.2} MB)",
        base.memory.total_estimated_bytes as f64 / (1024.0 * 1024.0),
        report.memory.total_estimated_bytes as f64 / (1024.0 * 1024.0),
        mem_delta as f64 / (1024.0 * 1024.0),
        report.memory.query_index_bytes as f64 / (1024.0 * 1024.0),
    );

    if !mismatches.is_empty() {
        return Err(format!(
            "result fingerprint verification failed ({} mismatches):\n{}",
            mismatches.len(),
            mismatches.join("\n")
        ));
    }
    Ok(())
}

fn print_summary(report: &BenchReport) {
    println!(
        "Track={} entries={} unique_names={} unique_parents={} shape={} build={:.1}ms warm={:.1}ms mem={:.2}MB (qi={:.2}MB)",
        report.track,
        report.entries,
        report.unique_names,
        report.unique_parents,
        report.shape,
        report.build_ms,
        report.warm_ms,
        report.memory.total_estimated_bytes as f64 / (1024.0 * 1024.0),
        report.memory.query_index_bytes as f64 / (1024.0 * 1024.0),
    );
    println!(
        "{:<28} {:>5} | {:>9} | {:>9} | {:>9} | {:>6} | {:<16} | Query",
        "Case", "Lim", "p50", "p95", "max", "Hits", "Fingerprint"
    );
    println!("{}", "-".repeat(110));
    for c in &report.cases {
        println!(
            "{:<28} {:>5} | {:>7.3}ms | {:>7.3}ms | {:>7.3}ms | {:>6} | {} | {}",
            c.id, c.limit, c.p50_ms, c.p95_ms, c.max_ms, c.result_count, c.fingerprint, c.query
        );
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let flag_val = |flag: &str| {
        args.windows(2)
            .find(|pair| pair[0] == flag)
            .map(|pair| pair[1].clone())
    };

    let warmup_iters = flag_val("--warmup")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(2);
    let bench_iters = flag_val("--iters")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(15)
        .max(1);

    let store = IndexStore::new();
    let (track, shape_str, cache_path_used, build_ms, specs) = if let Some(cache_arg) =
        flag_val("--cache")
    {
        let resolved: PathBuf = if cache_arg == "default" {
            lokii_core::cache::cache_path()
        } else {
            PathBuf::from(&cache_arg)
        };
        let t0 = Instant::now();
        let (compact, _ckpt) = lokii_core::cache::load_compact(&resolved).unwrap_or_else(|e| {
            eprintln!("failed to load cache `{}`: {e}", resolved.display());
            std::process::exit(2);
        });
        store.replace_compact(compact);
        let build_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let specs = sample_real_cache_specs(&store);
        (
            "real_cache".to_string(),
            "cache".to_string(),
            Some(resolved.display().to_string()),
            build_ms,
            specs,
        )
    } else {
        let count = flag_val("--entries")
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(500_000);
        let shape = BenchShape::parse(
            flag_val("--shape")
                .as_deref()
                .unwrap_or("realistic"),
        );
        let entries = generate_synthetic_entries(count, shape);
        let t0 = Instant::now();
        store.replace(entries);
        let build_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let specs = synthetic_case_specs(shape);
        (
            "synthetic".to_string(),
            shape.as_str().to_string(),
            None,
            build_ms,
            specs,
        )
    };

    let warm_t0 = Instant::now();
    store.warm_query_index();
    let warm_ms = warm_t0.elapsed().as_secs_f64() * 1000.0;

    let cases = run_bench_cases(&store, &specs, warmup_iters, bench_iters);

    let read = store.read();
    let entries = read.len();
    let (unique_names, unique_parents, _, _) = read.pool_counts();
    let memory = MemoryReport::from(read.memory_stats());
    drop(read);

    let report = BenchReport {
        track,
        entries,
        unique_names,
        unique_parents,
        shape: shape_str,
        cache_path: cache_path_used,
        build_ms,
        warm_ms,
        warmup_iters,
        bench_iters,
        memory,
        cases,
    };

    print_summary(&report);

    if let Some(json_out) = flag_val("--json-out") {
        let json = serde_json::to_string_pretty(&report).expect("serialize bench report");
        std::fs::write(&json_out, json).unwrap_or_else(|e| {
            eprintln!("failed to write `{json_out}`: {e}");
            std::process::exit(2);
        });
        println!("\nWrote baseline JSON to {json_out}");
    }

    if let Some(compare_path) = flag_val("--compare") {
        if let Err(err) = compare_with_baseline(&report, &compare_path) {
            eprintln!("\nERROR: {err}");
            std::process::exit(1);
        }
    }
}
