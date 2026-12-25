use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::Path;

use lokii_core::cache::{
    load_compact, load_compact_with_snapshot, save_compact, save_compact_with_snapshot, Checkpoint,
};
use lokii_core::compact_index::{CompactIndex, EntryId};
use lokii_core::indexer::{FileEntry, IndexStore};
use lokii_core::scope_diff::{
    PrimaryScopeSnapshot, FILTER_RULES_VERSION, PRIMARY_SCOPE_SCHEMA_VERSION,
};
use lokii_core::search::{
    search_store, CaseSensitivity, QueryFilter, SearchMode, SearchRequest, SearchSort,
};

fn make_entry(
    name: &str,
    path: &str,
    is_dir: bool,
    size: u64,
    modified: u64,
    created_at: u64,
) -> FileEntry {
    let ext = if is_dir && !name.ends_with(".app") {
        String::new()
    } else {
        name.rsplit_once('.')
            .map(|(_, e)| e.to_ascii_lowercase())
            .unwrap_or_default()
    };
    FileEntry {
        name: name.to_string(),
        path: path.to_string(),
        is_dir,
        size,
        modified,
        created_at,
        extension: ext,
    }
}

fn roundtrip_via_v7(
    entries: Vec<FileEntry>,
    checkpoint: Option<Checkpoint>,
    snapshot: Option<&PrimaryScopeSnapshot>,
    cache_path: &Path,
) -> CompactIndex {
    let heap = CompactIndex::from_entries(entries).expect("build heap index");
    heap.validate().expect("heap validate");
    match (checkpoint, snapshot) {
        (Some(cp), Some(snap)) => {
            save_compact_with_snapshot(&heap, cp, snap, cache_path).expect("save v7 with snap");
            let (loaded, loaded_cp, loaded_snap) =
                load_compact_with_snapshot(cache_path).expect("load v7 with snap");
            assert_eq!(loaded_cp, (cp.event_id != 0).then_some(cp));
            assert_eq!(loaded_snap.as_ref(), Some(snap));
            loaded
        }
        _ => {
            save_compact(&heap, checkpoint, cache_path).expect("save v7");
            let (loaded, loaded_cp) = load_compact(cache_path).expect("load v7");
            assert_eq!(
                loaded_cp,
                checkpoint.filter(|c| c.event_id != 0)
            );
            loaded
        }
    }
}

fn assert_all_entries_match(expected: &[FileEntry], actual: &CompactIndex) {
    assert_eq!(actual.len(), expected.len());
    actual.validate().expect("v7 validate");
    assert!(
        actual.v7_section_sizes().is_some(),
        "expected MmapV7 backing"
    );
    for (idx, exp) in expected.iter().enumerate() {
        let view = actual.view(EntryId(idx)).expect("entry exists");
        assert_eq!(view.materialize(), *exp, "mismatch at ordinal {idx}");
    }
}

#[test]
fn v7_roundtrip_edge_cases_and_1024_plus_extensions() {
    let dir = tempfile::tempdir().unwrap();

    // 1. Empty index
    let empty_loaded = roundtrip_via_v7(vec![], None, None, &dir.path().join("empty.cache"));
    assert_eq!(empty_loaded.len(), 0);
    assert!(empty_loaded.is_empty());
    assert!(empty_loaded.v7_section_sizes().is_some());
    empty_loaded.validate().unwrap();
    let empty_store = IndexStore::new();
    empty_store.replace_compact(empty_loaded);
    assert!(empty_store.search("anything", 20).is_empty());

    // 2. Odd R = 1 and odd R = 3 with u32::MAX-1 / u32::MAX / u64::MAX + zero extensions
    let single = vec![FileEntry {
        name: "no_ext_item".into(),
        path: "/only/no_ext_item".into(),
        is_dir: false,
        size: u64::MAX,
        modified: u32::MAX as u64,
        created_at: (u32::MAX - 1) as u64,
        extension: String::new(),
    }];
    let single_loaded = roundtrip_via_v7(
        single.clone(),
        Some(Checkpoint {
            event_id: 77,
            fingerprint: 0x1234_5678,
        }),
        None,
        &dir.path().join("single_noext.cache"),
    );
    assert_all_entries_match(&single, &single_loaded);

    let zero_ext_three = vec![
        FileEntry {
            name: "alpha".into(),
            path: "/alpha".into(),
            is_dir: false,
            size: (u32::MAX - 1) as u64,
            modified: 123,
            created_at: u64::MAX,
            extension: String::new(),
        },
        FileEntry {
            name: "beta".into(),
            path: "/sub/beta".into(),
            is_dir: false,
            size: u32::MAX as u64,
            modified: u64::MAX,
            created_at: 456,
            extension: String::new(),
        },
        FileEntry {
            name: "alias_raw".into(),
            path: "/custom/raw_target_path".into(),
            is_dir: false,
            size: u64::MAX - 7,
            modified: (u32::MAX - 1) as u64,
            created_at: 0,
            extension: String::new(),
        },
    ];
    let loaded_zero3 = roundtrip_via_v7(
        zero_ext_three.clone(),
        None,
        None,
        &dir.path().join("zero_ext_three.cache"),
    );
    assert_all_entries_match(&zero_ext_three, &loaded_zero3);

    // 3. CJK / Traditional-Simplified / NFD-NFC / .app bundle / raw_path / >1024 extensions
    let mut rich = vec![
        make_entry("開發規範.md", "/Users/dev/docs/開發規範.md", false, 4096, 1_700_000_010, 1_700_000_000),
        make_entry("性能测试.txt", "/Users/dev/docs/性能测试.txt", false, u64::MAX, u32::MAX as u64, 1_700_000_001),
        make_entry("cafe\u{0301}.txt", "/Users/dev/Notes/cafe\u{0301}.txt", false, 2048, 1_700_000_020, 1_700_000_002),
        make_entry("Lokii.app", "/Applications/Lokii.app", true, 0, 1_700_000_030, 1_700_000_003),
        FileEntry {
            name: "raw_alias".into(),
            path: "/Users/dev/raw_actual_file".into(),
            is_dir: false,
            size: 99,
            modified: 1_700_000_040,
            created_at: 1_700_000_004,
            extension: String::new(),
        },
    ];
    for i in 0..1050usize {
        let ext = format!("ext{i:04}");
        let name = format!("multi_{i:04}.{ext}");
        let path = format!("/ext_bucket/{}/{name}", i % 17);
        rich.push(FileEntry {
            name,
            path,
            is_dir: false,
            size: (i as u64) * 1024,
            modified: 1_700_001_000 + i as u64,
            created_at: 1_700_000_500 + i as u64,
            extension: ext,
        });
    }
    assert!(rich.len() % 2 == 1, "exercise odd R alongside >1024 extensions");

    let snap = PrimaryScopeSnapshot {
        schema_version: PRIMARY_SCOPE_SCHEMA_VERSION,
        filter_rules_version: FILTER_RULES_VERSION,
        primary_roots: vec!["/Applications".into(), "/Users/dev".into(), "/ext_bucket".into()],
        shallow_app_roots: vec!["/Applications".into()],
        excluded_mount_roots: vec!["/Volumes/Backup".into()],
        exclude_paths: vec!["/System".into()],
        exclude: vec!["node_modules".into()],
        exclude_globs: vec![],
        include_hidden: false,
        exclude_sensitive: true,
        sensitive_names: vec![".ssh".into()],
        has_fda: true,
        granted_protected_dirs: vec![],
    };
    let cp = Checkpoint {
        event_id: 987_654,
        fingerprint: snap.fingerprint_fnv1a(),
    };
    let loaded_rich = roundtrip_via_v7(
        rich.clone(),
        Some(cp),
        Some(&snap),
        &dir.path().join("rich_v7.cache"),
    );
    assert_all_entries_match(&rich, &loaded_rich);
    assert!(loaded_rich.extension_id("ext0500").is_some());
    assert!(loaded_rich.extension_id("ext1049").is_some());
    assert!(loaded_rich.extension_id("missingext").is_none());
}

fn corpus_for_equivalence() -> Vec<FileEntry> {
    let mut entries = vec![
        make_entry("Applications", "/Applications", true, 0, 1_700_000_010, 100),
        make_entry("Lokii.app", "/Applications/Lokii.app", true, 0, 1_700_000_020, 200),
        make_entry("Info.plist", "/Applications/Lokii.app/Contents/Info.plist", false, 1024, 1_700_000_030, 300),
        make_entry("report.md", "/Users/dev/report.md", false, 8192, 1_700_000_100, 400),
        make_entry("report.md", "/Users/dev/deep/a/b/report.md", false, 4096, 1_700_000_050, 500),
        make_entry("report.md", "/Users/dev/.git/report.md", false, 512, 1_700_000_200, 600),
        make_entry(".gitignore", "/Users/dev/project/.gitignore", false, 128, 1_700_000_300, 700),
        make_entry("開發規範.md", "/Users/dev/docs/開發規範.md", false, 16_384, 1_700_000_400, 800),
        make_entry("性能测试.txt", "/Users/dev/docs/性能测试.txt", false, 32_768, 1_700_000_500, 900),
        make_entry("cafe\u{0301}.txt", "/Users/dev/Notes/cafe\u{0301}.txt", false, 2048, 1_700_000_600, 1000),
        make_entry("main.rs", "/Users/dev/src/main.rs", false, u64::MAX, u32::MAX as u64, u32::MAX as u64),
        make_entry("Cargo.toml", "/Users/dev/src/Cargo.toml", false, 1024, 1_700_000_700, 1100),
        FileEntry {
            name: "raw_alias".into(),
            path: "/Users/dev/custom/raw_report_target".into(),
            is_dir: false,
            size: 777,
            modified: 1_700_000_800,
            created_at: 1200,
            extension: "md".into(),
        },
    ];
    for i in 0..300usize {
        let dir = format!("/Users/dev/work/mod_{}", i % 12);
        let name = format!("HandlerService_{i:03}.{}", ["rs", "ts", "md", "txt"][i % 4]);
        entries.push(make_entry(
            &name,
            &format!("{dir}/{name}"),
            false,
            ((i + 1) as u64) * 512,
            1_700_000_000 + (i as u64) * 10,
            5000 + i as u64,
        ));
    }
    entries
}

type ResultSnapshot = (
    String,
    String,
    u64,
    u64,
    u64,
    Vec<(usize, usize)>,
    Vec<(usize, usize)>,
);

fn snapshot_results(store: &IndexStore, req: &SearchRequest<'_>) -> Vec<ResultSnapshot> {
    search_store(store, req)
        .results
        .into_iter()
        .map(|r| {
            (
                r.entry.path,
                r.entry.name,
                r.entry.size,
                r.entry.modified,
                r.score.to_bits(),
                r.match_positions,
                r.parent_match_positions,
            )
        })
        .collect()
}

fn assert_stores_equivalent(heap_store: &IndexStore, mmap_store: &IndexStore) {
    let queries = [
        ("report", SearchMode::Auto, CaseSensitivity::Auto),
        ("report", SearchMode::Substring, CaseSensitivity::Auto),
        ("Report", SearchMode::Substring, CaseSensitivity::Auto),
        ("Report", SearchMode::Substring, CaseSensitivity::Sensitive),
        ("dev/report", SearchMode::Auto, CaseSensitivity::Auto),
        ("docs/", SearchMode::Auto, CaseSensitivity::Auto),
        ("in:/Users/dev/docs", SearchMode::Auto, CaseSensitivity::Auto),
        ("in:/Users/dev *.md", SearchMode::Auto, CaseSensitivity::Auto),
        ("hs01*", SearchMode::Wildcard, CaseSensitivity::Auto),
        ("*HandlerService*", SearchMode::Wildcard, CaseSensitivity::Insensitive),
        ("hsl", SearchMode::Fuzzy, CaseSensitivity::Auto),
        ("regex:^handler.*0[12]\\.rs$", SearchMode::Regex, CaseSensitivity::Auto),
        (".md", SearchMode::Auto, CaseSensitivity::Auto),
        ("ext:md;txt size:>1000", SearchMode::Auto, CaseSensitivity::Auto),
        ("开发规范", SearchMode::Substring, CaseSensitivity::Auto),
        ("kaifa", SearchMode::Auto, CaseSensitivity::Auto),
        ("café", SearchMode::Substring, CaseSensitivity::Auto),
        ("Lokii", SearchMode::Substring, CaseSensitivity::Auto),
        ("custom/raw_report", SearchMode::Auto, CaseSensitivity::Auto),
        ("folder: in:/Users/dev", SearchMode::Auto, CaseSensitivity::Auto),
        ("file: report !deep", SearchMode::Auto, CaseSensitivity::Auto),
        ("Cargo | info.plist", SearchMode::Auto, CaseSensitivity::Auto),
    ];
    let sorts = [
        SearchSort::Relevance,
        SearchSort::SizeDesc,
        SearchSort::SizeAsc,
        SearchSort::ModifiedDesc,
        SearchSort::ModifiedAsc,
        SearchSort::CreatedDesc,
        SearchSort::CreatedAsc,
    ];
    for &(query, mode, case_sensitivity) in &queries {
        for sort in sorts {
            for &limit in &[5usize, 50usize, 500usize] {
                let req = SearchRequest {
                    query,
                    mode,
                    filter: QueryFilter::default(),
                    case_sensitivity,
                    max_results: limit,
                    sort,
                    match_path: false,
                };
                let expected = snapshot_results(heap_store, &req);
                let actual = snapshot_results(mmap_store, &req);
                assert_eq!(
                    actual, expected,
                    "equivalence mismatch for query={query:?} mode={mode:?} sort={sort:?} case={case_sensitivity:?} limit={limit}"
                );
            }
        }
    }
}

#[test]
fn v7_heap_vs_mmap_strict_rank_equivalence() {
    let dir = tempfile::tempdir().unwrap();
    let v7_path = dir.path().join("equiv_v7.cache");
    let entries = corpus_for_equivalence();

    let heap_index = CompactIndex::from_entries(entries).unwrap();
    save_compact(&heap_index, None, &v7_path).unwrap();
    let (mmap_index, _) = load_compact(&v7_path).unwrap();
    assert!(mmap_index.v7_section_sizes().is_some());

    let heap_store = IndexStore::new();
    heap_store.replace_compact(heap_index);
    heap_store.warm_query_index();

    let mmap_store = IndexStore::new();
    mmap_store.replace_compact(mmap_index);
    mmap_store.warm_query_index();

    assert_stores_equivalent(&heap_store, &mmap_store);
}

#[test]
fn v7_delta_layer_mutations_and_rematerialize_match_heap() {
    let dir = tempfile::tempdir().unwrap();
    let v7_path = dir.path().join("delta_v7.cache");
    // Canonical corpus (no raw_path) keeps small apply_event_batch/add/remove on DeltaLayer.
    let canonical: Vec<FileEntry> = corpus_for_equivalence()
        .into_iter()
        .filter(|e| e.path.rsplit_once('/').is_none_or(|(_, base)| base == e.name))
        .collect();

    let mut heap_idx = CompactIndex::from_entries(canonical).unwrap();
    save_compact(&heap_idx, None, &v7_path).unwrap();
    let (mut mmap_idx, _) = load_compact(&v7_path).unwrap();

    // Small single-file create + rename + remove via apply_event_batch stays on MmapV7 + DeltaLayer.
    let batch_renames = vec![(
        "/Users/dev/Notes/cafe\u{0301}.txt".to_string(),
        "/Users/dev/Notes/cafe_renamed.txt".to_string(),
    )];
    let batch_removes = vec!["/Users/dev/deep/a/b/report.md".to_string()];
    let batch_creates = vec![
        make_entry("BrandNewOverlay.rs", "/Users/dev/new/BrandNewOverlay.rs", false, 4096, 1_800_000_000, 2000),
        make_entry("report.md", "/Users/dev/new/report.md", false, 9000, 1_800_000_010, 2001),
        make_entry("report.md", "/Users/dev/report.md", false, 12_345, 1_800_000_020, 2002),
    ];
    let res_h = heap_idx
        .apply_event_batch(&batch_renames, &[], &batch_removes, batch_creates.clone())
        .unwrap();
    let res_m = mmap_idx
        .apply_event_batch(&batch_renames, &[], &batch_removes, batch_creates)
        .unwrap();
    assert_eq!(res_h, res_m);
    assert!(
        mmap_idx.v7_section_sizes().is_some(),
        "small single-file batch must stay on MmapV7 + DeltaLayer"
    );

    let heap_store = IndexStore::new();
    heap_store.replace_compact(heap_idx);
    let mmap_store = IndexStore::new();
    mmap_store.replace_compact(mmap_idx);

    let extra = vec![make_entry(
        "OverlayAdded.md",
        "/Users/dev/docs/OverlayAdded.md",
        false,
        2222,
        1_800_000_030,
        2003,
    )];
    heap_store.add_entries(extra.clone());
    mmap_store.add_entries(extra);
    let mut drops = HashSet::new();
    drops.insert("/Users/dev/project/.gitignore".to_string());
    heap_store.remove_paths(&drops);
    mmap_store.remove_paths(&drops);
    assert!(
        mmap_store.read().v7_section_sizes().is_some(),
        "small add_entries/remove_paths must stay on MmapV7 + DeltaLayer"
    );
    assert_eq!(heap_store.len(), mmap_store.len());
    mmap_store.read().validate().unwrap();
    assert_stores_equivalent(&heap_store, &mmap_store);

    // Wide exclude_paths falls back cleanly and preserves exact parity.
    heap_store.exclude_paths(&["/Users/dev/work/mod_0".to_string()]);
    mmap_store.exclude_paths(&["/Users/dev/work/mod_0".to_string()]);
    assert_eq!(heap_store.len(), mmap_store.len());
    assert_stores_equivalent(&heap_store, &mmap_store);

    // Re-persist MmapV7 back to clean v7 and verify parity again.
    let v7_clean_path = dir.path().join("delta_clean_v7.cache");
    save_compact(&mmap_store.read(), None, &v7_clean_path).unwrap();
    let (clean_v7, _) = load_compact(&v7_clean_path).unwrap();
    assert!(clean_v7.v7_section_sizes().is_some());
    clean_v7.validate().unwrap();
    let clean_store = IndexStore::new();
    clean_store.replace_compact(clean_v7);
    assert_stores_equivalent(&heap_store, &clean_store);

    // Cross MMAP_DELTA_MAX_RECORDS (16_384) to trigger automatic materialize-to-Heap fallback.
    let many_creates: Vec<FileEntry> = (0..16_500usize)
        .map(|i| {
            make_entry(
                &format!("spill_{i:05}.log"),
                &format!("/Users/dev/spill/spill_{i:05}.log"),
                false,
                i as u64,
                1_800_001_000 + i as u64,
                3000,
            )
        })
        .collect();
    heap_store.replace_compact(CompactIndex::from_entries(corpus_for_equivalence()).unwrap());
    let spilled_v7 = dir.path().join("spilled_v7.cache");
    save_compact(&heap_store.read(), None, &spilled_v7).unwrap();
    let (spilled_loaded, _) = load_compact(&spilled_v7).unwrap();
    mmap_store.replace_compact(spilled_loaded);
    heap_store.add_entries(many_creates.clone());
    mmap_store.add_entries(many_creates);
    assert!(
        mmap_store.read().v7_section_sizes().is_none(),
        "exceeding delta cap should materialize to Heap"
    );
    assert_eq!(heap_store.len(), mmap_store.len());
    mmap_store.read().validate().unwrap();
    assert_eq!(
        snapshot_results(
            &heap_store,
            &SearchRequest {
                query: "spill_164",
                mode: SearchMode::Substring,
                filter: QueryFilter::default(),
                case_sensitivity: CaseSensitivity::Auto,
                max_results: 20,
                sort: SearchSort::Relevance,
                match_path: false,
            }
        ),
        snapshot_results(
            &mmap_store,
            &SearchRequest {
                query: "spill_164",
                mode: SearchMode::Substring,
                filter: QueryFilter::default(),
                case_sensitivity: CaseSensitivity::Auto,
                max_results: 20,
                sort: SearchSort::Relevance,
                match_path: false,
            }
        ),
    );
}

#[test]
fn v7_prefix_rename_rebase_and_retain_paths_preserve_search_parity() {
    let dir = tempfile::tempdir().unwrap();
    let v7_path = dir.path().join("ops_v7.cache");
    let entries = corpus_for_equivalence();

    let heap_orig = CompactIndex::from_entries(entries).unwrap();
    save_compact(&heap_orig, None, &v7_path).unwrap();
    let (mut mmap_idx, _) = load_compact(&v7_path).unwrap();
    let mut heap_idx = heap_orig;

    // 1. Subtree rename_prefix on MmapV7 stays on DeltaLayer when <= 1024 matches.
    let c_h0 = heap_idx
        .rename_prefix("/Users/dev/work/mod_2", "/Users/dev/work/mod_2_renamed")
        .unwrap();
    let c_m0 = mmap_idx
        .rename_prefix("/Users/dev/work/mod_2", "/Users/dev/work/mod_2_renamed")
        .unwrap();
    assert_eq!(c_h0, c_m0);
    assert!(
        mmap_idx.v7_section_sizes().is_some(),
        "small rename_prefix must stay on MmapV7 + DeltaLayer"
    );

    // 2. Prefix rename including directory subtree + raw_path falls back cleanly with exact parity.
    let renames = vec![
        (
            "/Users/dev/Notes".to_string(),
            "/Users/dev/NotesRenamed".to_string(),
        ),
        (
            "/Users/dev/custom/raw_report_target".to_string(),
            "/Users/dev/custom/raw_renamed".to_string(),
        ),
    ];
    let r_h = heap_idx.apply_event_batch(&renames, &[], &[], vec![]).unwrap();
    let r_m = mmap_idx.apply_event_batch(&renames, &[], &[], vec![]).unwrap();
    assert_eq!(r_h, r_m);

    let hs = IndexStore::new();
    hs.replace_compact(heap_idx);
    let ms = IndexStore::new();
    ms.replace_compact(mmap_idx);
    assert_stores_equivalent(&hs, &ms);

    // 2. retain_paths materialization + parity
    let removed_h = hs.retain_paths(|p, _| !p.contains("/work/mod_1"));
    let removed_m = ms.retain_paths(|p, _| !p.contains("/work/mod_1"));
    assert_eq!(removed_h, removed_m);
    assert_eq!(hs.len(), ms.len());
    assert_stores_equivalent(&hs, &ms);

    // 3. rebase_mount_root parity
    let mut h_rebase = CompactIndex::from_entries(corpus_for_equivalence()).unwrap();
    let rebase_v7_path = dir.path().join("rebase_v7.cache");
    save_compact(&h_rebase, None, &rebase_v7_path).unwrap();
    let (mut m_rebase, _) = load_compact(&rebase_v7_path).unwrap();
    let c_h = h_rebase.rebase_mount_root("/Users/dev/work", "/Volumes/Work").unwrap();
    let c_m = m_rebase.rebase_mount_root("/Users/dev/work", "/Volumes/Work").unwrap();
    assert_eq!(c_h, c_m);
    let hs2 = IndexStore::new();
    hs2.replace_compact(h_rebase);
    let ms2 = IndexStore::new();
    ms2.replace_compact(m_rebase);
    assert_stores_equivalent(&hs2, &ms2);
}

#[test]
fn v7_rejects_corrupt_and_truncated_files() {
    let dir = tempfile::tempdir().unwrap();
    let v7_path = dir.path().join("valid_v7.cache");
    let heap = CompactIndex::from_entries(corpus_for_equivalence()).unwrap();
    save_compact(&heap, None, &v7_path).unwrap();
    let valid_bytes = fs::read(&v7_path).unwrap();
    assert!(valid_bytes.len() > 256);

    let check_bad = |name: &str, bytes: &[u8]| {
        let p = dir.path().join(name);
        fs::write(&p, bytes).unwrap();
        assert!(
            load_compact_with_snapshot(&p).is_err(),
            "corrupt v7 `{name}` must be rejected"
        );
    };

    // 1. Bad footer magic
    let mut bad_footer = valid_bytes.clone();
    let flen = bad_footer.len();
    bad_footer[flen - 8..flen - 4].copy_from_slice(b"LK7X");
    check_bad("bad_footer.cache", &bad_footer);

    // 2. Flipped header/TOC byte -> checksum mismatch
    let mut bad_checksum = valid_bytes.clone();
    bad_checksum[20] ^= 0x01;
    check_bad("bad_checksum.cache", &bad_checksum);

    // 3. Truncated files
    check_bad("trunc_63.cache", &valid_bytes[..63]);
    check_bad("trunc_mid.cache", &valid_bytes[..valid_bytes.len() / 2]);
    check_bad("trunc_footer.cache", &valid_bytes[..valid_bytes.len() - 4]);

    // 4. total_file_size mismatch in header [56..64]
    let mut bad_total_len = valid_bytes.clone();
    let wrong_total = (valid_bytes.len() as u64).wrapping_sub(8);
    bad_total_len[56..64].copy_from_slice(&wrong_total.to_le_bytes());
    check_bad("bad_total_len.cache", &bad_total_len);

    // 5. Unaligned section offset in first TOC entry (offset is at 64 + 8 = 72),
    // with recomputed header+TOC FNV-1a checksum so TOC parser itself rejects it.
    let mut bad_align = valid_bytes.clone();
    let orig_off = u64::from_le_bytes(bad_align[72..80].try_into().unwrap());
    bad_align[72..80].copy_from_slice(&(orig_off + 1).to_le_bytes());
    let sec_cnt = u32::from_le_bytes(bad_align[24..28].try_into().unwrap()) as usize;
    let toc_end = 64 + sec_cnt * 24;
    let mut h = 0x811c_9dc5u32;
    for &b in &bad_align[..toc_end] {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    bad_align[flen - 4..flen].copy_from_slice(&h.to_le_bytes());
    check_bad("bad_align.cache", &bad_align);

    // Unused BTreeMap import check avoidance in test helper sanity
    let _ = BTreeMap::<u32, u32>::new();
}

#[test]
fn v7_apply_event_batch_handles_subtree_removes_excludes_and_dir_renames_without_heap_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let v7_path = dir.path().join("subtree_delta.cache");

    // 刻意构造：
    // 0. `"/"` 根条目：与 macOS `index_paths = ["/"]` 实机一致（会产生 1 条 `raw_path = "/"`），不得导致每批 FSEvents 退回 Heap
    // 1. `/Users/dev/outer/inner/leaf.rs`：中间目录 `/Users/dev/outer/` 自身无直接文件（DIR_FLAG_LIVE=0），仅有孙代文件
    // 2. `/Users/dev/outer_sibling/stay.rs`：兄弟前缀不能被误删
    // 3. `/Users/dev/trash_dir/sub/drop.log`：用于验证 excluded 子树删除且不计入 removed
    // 4. `/Users/dev/rename_me/sub/child.rs`：用于验证非空目录重命名及二次删除（跨越 base 与 delta_parents）
    let mut entries = vec![
        make_entry("/", "/", true, 0, 100, 10),
        make_entry("outer", "/Users/dev/outer", true, 0, 100, 10),
        make_entry("inner", "/Users/dev/outer/inner", true, 0, 100, 10),
        make_entry("leaf.rs", "/Users/dev/outer/inner/leaf.rs", false, 128, 200, 20),
        make_entry("stay.rs", "/Users/dev/outer_sibling/stay.rs", false, 256, 200, 20),
        make_entry("trash_dir", "/Users/dev/trash_dir", true, 0, 100, 10),
        make_entry("drop.log", "/Users/dev/trash_dir/sub/drop.log", false, 64, 200, 20),
        make_entry("rename_me", "/Users/dev/rename_me", true, 0, 100, 10),
        make_entry("child.rs", "/Users/dev/rename_me/sub/child.rs", false, 512, 300, 30),
        make_entry("direct.txt", "/Users/dev/rename_me/direct.txt", false, 99, 300, 30),
        make_entry("dup_target.rs", "/Users/dev/work/dup_target.rs", false, 10, 100, 10),
    ];
    for i in 0..40usize {
        let name = format!("keep_{i:02}.rs");
        entries.push(make_entry(
            &name,
            &format!("/Users/dev/work/{name}"),
            false,
            100 + i as u64,
            1000 + i as u64,
            500 + i as u64,
        ));
    }

    let mut heap = CompactIndex::from_entries(entries).unwrap();
    save_compact(&heap, None, &v7_path).unwrap();
    let (mut mmap, _, _) = load_compact_with_snapshot(&v7_path).unwrap();
    assert!(mmap.v7_section_sizes().is_some(), "must start as MmapV7");

    // 批次 1：含非空目录重命名、excluded 子树删除、仅含孙代文件的目录删除、及 upsert 覆盖，必须全程保持 MmapV7！
    let renames = vec![("/Users/dev/rename_me".to_string(), "/Users/dev/renamed_dir".to_string())];
    let excluded = vec!["/Users/dev/trash_dir".to_string()];
    let removes = vec!["/Users/dev/outer".to_string()];
    let creates = vec![
        make_entry("dup_target.rs", "/Users/dev/work/dup_target.rs", false, 999, 9999, 99),
        make_entry("fresh.rs", "/Users/dev/renamed_dir/fresh.rs", false, 42, 8888, 88),
    ];
    let heap_res = heap
        .apply_event_batch(&renames, &excluded, &removes, creates.clone())
        .unwrap();
    let mmap_res = mmap
        .apply_event_batch(&renames, &excluded, &removes, creates)
        .unwrap();
    assert_eq!(mmap_res, heap_res, "(added, removed) counts must match Heap exactly");
    assert!(
        mmap.v7_section_sizes().is_some(),
        "batch with dir rename + excluded subtree + nested remove must stay on MmapV7"
    );

    let heap_store = IndexStore::new();
    let mmap_store = IndexStore::new();

    // 批次 2：继续删除刚刚在 delta_parents 中创建的重命名后目录 `/Users/dev/renamed_dir`
    let removes2 = vec!["/Users/dev/renamed_dir".to_string()];
    let heap_res2 = heap.apply_event_batch(&[], &[], &removes2, Vec::new()).unwrap();
    let mmap_res2 = mmap.apply_event_batch(&[], &[], &removes2, Vec::new()).unwrap();
    assert_eq!(mmap_res2, heap_res2);
    assert!(
        mmap.v7_section_sizes().is_some(),
        "deleting renamed delta subtree must still stay on MmapV7"
    );
    assert_eq!(mmap.len(), heap.len());

    // 确认孙代文件、excluded 文件与二次删除目录全清除，且兄弟目录 stay.rs 完好无损
    let mmap_paths: Vec<String> = {
        let mut ps: Vec<String> = mmap.iter().map(|(_, v)| v.materialize().path).collect();
        ps.sort();
        ps
    };
    let heap_paths: Vec<String> = {
        let mut ps: Vec<String> = heap.iter().map(|(_, v)| v.materialize().path).collect();
        ps.sort();
        ps
    };
    assert_eq!(mmap_paths, heap_paths);
    assert!(!mmap_paths.iter().any(|p| p.contains("/outer/") || p.ends_with("/outer")));
    assert!(!mmap_paths.iter().any(|p| p.contains("trash_dir")));
    assert!(!mmap_paths.iter().any(|p| p.contains("rename_me") || p.contains("renamed_dir")));
    assert!(mmap_paths.iter().any(|p| p == "/Users/dev/outer_sibling/stay.rs"));

    heap_store.replace_compact(heap);
    mmap_store.replace_compact(mmap);
    assert_stores_equivalent(&heap_store, &mmap_store);
}

#[test]
fn v7_delta_name_slot_reuse_recomputes_signature_and_folded() {
    let dir = tempfile::tempdir().unwrap();
    let v7_path = dir.path().join("delta_slot_reuse.cache");

    let mut base_entries = corpus_for_equivalence();
    base_entries.push(make_entry(
        "existing.md",
        "/Users/dev/codes/workspace/flystone-slim/docs/design/existing.md",
        false,
        128,
        1_800_000_000,
        1000,
    ));

    let mut heap = CompactIndex::from_entries(base_entries).unwrap();
    save_compact(&heap, None, &v7_path).unwrap();
    let (mut mmap, _) = load_compact(&v7_path).unwrap();
    assert!(mmap.v7_section_sizes().is_some(), "must start as MmapV7");

    // 周期 1：释放含繁体折叠缓存的增量名槽位，再由新创建的中文+ASCII 文件名复用该槽位。
    let temp_folded_path = "/Users/dev/tmp/Temp_繁體_ABC.tmp";
    let temp_folded_entry = make_entry("Temp_繁體_ABC.tmp", temp_folded_path, false, 64, 1_800_000_001, 1001);
    heap.apply_event_batch(&[], &[], &[], vec![temp_folded_entry.clone()])
        .unwrap();
    mmap.apply_event_batch(&[], &[], &[], vec![temp_folded_entry])
        .unwrap();
    assert!(mmap.v7_section_sizes().is_some());

    let remove_temp = vec![temp_folded_path.to_string()];
    heap.apply_event_batch(&[], &[], &remove_temp, Vec::new())
        .unwrap();
    mmap.apply_event_batch(&[], &[], &remove_temp, Vec::new())
        .unwrap();
    assert!(mmap.v7_section_sizes().is_some());

    let report_path = "/Users/dev/codes/workspace/flystone-slim/docs/design/2026-12-14-nft流控策略压测报告.html";
    let report_entry = make_entry(
        "2026-12-14-nft流控策略压测报告.html",
        report_path,
        false,
        39_000,
        1_800_000_002,
        1002,
    );
    heap.apply_event_batch(&[], &[], &[], vec![report_entry.clone()])
        .unwrap();
    mmap.apply_event_batch(&[], &[], &[], vec![report_entry])
        .unwrap();
    assert!(mmap.v7_section_sizes().is_some(), "cycle 1 must stay on MmapV7");
    mmap.validate().expect("cycle 1 mmap validate must pass");

    let verify_queries = |heap_store: &IndexStore,
                          mmap_store: &IndexStore,
                          expected_path: &str,
                          cases: &[(&str, SearchMode, CaseSensitivity, SearchSort, bool)]| {
        for &(query, mode, case_sensitivity, sort, match_path) in cases {
            let req = SearchRequest {
                query,
                mode,
                filter: QueryFilter::default(),
                case_sensitivity,
                max_results: 50,
                sort,
                match_path,
            };
            let expected = snapshot_results(heap_store, &req);
            let actual = snapshot_results(mmap_store, &req);
            assert_eq!(
                actual, expected,
                "parity mismatch for query={query:?} mode={mode:?} sort={sort:?} match_path={match_path}"
            );
            assert!(
                actual.iter().any(|r| r.0 == expected_path),
                "expected {expected_path:?} in results for query={query:?} mode={mode:?} sort={sort:?} match_path={match_path}, got {:?}",
                actual.iter().map(|r| &r.0).collect::<Vec<_>>()
            );
        }
    };

    let heap_store = IndexStore::new();
    heap_store.replace_compact(heap);
    let mmap_store = IndexStore::new();
    mmap_store.replace_compact(mmap);

    verify_queries(
        &heap_store,
        &mmap_store,
        report_path,
        &[
            ("2026-12-14-nft流控策略压测报告.html", SearchMode::Auto, CaseSensitivity::Auto, SearchSort::Relevance, false),
            ("flystone-slim/docs/design/2026-12-14-nft流控策略压测报告.html", SearchMode::Auto, CaseSensitivity::Auto, SearchSort::Relevance, false),
            ("flystone-slim/docs/design/2026-12-14-nft流控策略压测报告.html", SearchMode::Auto, CaseSensitivity::Auto, SearchSort::Relevance, true),
            ("流控策略", SearchMode::Auto, CaseSensitivity::Auto, SearchSort::Relevance, false),
            ("liukong", SearchMode::Auto, CaseSensitivity::Auto, SearchSort::Relevance, false),
            ("*流控*.html", SearchMode::Wildcard, CaseSensitivity::Auto, SearchSort::Relevance, false),
            ("nft.*压测报告\\.html$", SearchMode::Regex, CaseSensitivity::Auto, SearchSort::Relevance, false),
            ("2026nfthtml", SearchMode::Fuzzy, CaseSensitivity::Auto, SearchSort::Relevance, false),
            ("2026-12-14-nft流控策略压测报告.html", SearchMode::Auto, CaseSensitivity::Auto, SearchSort::ModifiedDesc, false),
        ],
    );

    // 周期 2：释放纯 ASCII 增量名槽位，再由需要繁简与大小写折叠的新文件名复用，确认 delta_folded 同步重建。
    let ascii_tmp = "/Users/dev/tmp/ephemeral_slot.tmp";
    let ascii_entry = make_entry("ephemeral_slot.tmp", ascii_tmp, false, 16, 1_800_000_003, 1003);
    heap_store.add_entries(vec![ascii_entry.clone()]);
    mmap_store.add_entries(vec![ascii_entry]);
    let mut rm2 = HashSet::new();
    rm2.insert(ascii_tmp.to_string());
    heap_store.remove_paths(&rm2);
    mmap_store.remove_paths(&rm2);

    let trad_path = "/Users/dev/codes/workspace/flystone-slim/docs/design/2026-12-14-壓測報告_UPPER.html";
    let trad_entry = make_entry(
        "2026-12-14-壓測報告_UPPER.html",
        trad_path,
        false,
        512,
        1_800_000_004,
        1004,
    );
    heap_store.add_entries(vec![trad_entry.clone()]);
    mmap_store.add_entries(vec![trad_entry]);
    assert!(mmap_store.read().v7_section_sizes().is_some(), "cycle 2 must stay on MmapV7");
    mmap_store.read().validate().expect("cycle 2 mmap validate must pass");

    verify_queries(
        &heap_store,
        &mmap_store,
        trad_path,
        &[("压测报告_upper", SearchMode::Auto, CaseSensitivity::Insensitive, SearchSort::Relevance, false)],
    );

    // 周期 3：释放带折叠缓存的增量名槽位，再由纯 ASCII 文件名复用，确认不会残留旧折叠串或缺失签名。
    let mut rm3 = HashSet::new();
    rm3.insert(trad_path.to_string());
    heap_store.remove_paths(&rm3);
    mmap_store.remove_paths(&rm3);

    let plain_path = "/Users/dev/codes/workspace/flystone-slim/docs/design/plain_reused.rs";
    let plain_entry = make_entry("plain_reused.rs", plain_path, false, 256, 1_800_000_005, 1005);
    heap_store.add_entries(vec![plain_entry.clone()]);
    mmap_store.add_entries(vec![plain_entry]);
    assert!(mmap_store.read().v7_section_sizes().is_some(), "cycle 3 must stay on MmapV7");
    mmap_store.read().validate().expect("cycle 3 mmap validate must pass");

    verify_queries(
        &heap_store,
        &mmap_store,
        plain_path,
        &[("plain_reused.rs", SearchMode::Auto, CaseSensitivity::Auto, SearchSort::Relevance, false)],
    );
    assert_stores_equivalent(&heap_store, &mmap_store);
}

#[test]
fn v7_delta_zero_direct_ref_dir_and_tombstoned_ext_parity() {
    let temp = tempfile::tempdir().unwrap();
    let base_entries = vec![
        make_entry("main.rs", "/Users/alice/projects/app/main.rs", false, 200, 1_700_000_010, 1_600_000_010),
        make_entry("a.myse", "/Users/alice/projects/app/a.myse", false, 50, 1_700_000_011, 1_600_000_011),
        make_entry(".mysecret", "/Users/alice/projects/app/.mysecret", false, 60, 1_700_000_012, 1_600_000_012),
    ];

    let cache_path = temp.path().join("delta_dir_ext.v7");
    let mmap_store = IndexStore::new();
    mmap_store.replace_compact(roundtrip_via_v7(base_entries.clone(), None, None, &cache_path));
    let heap_store = IndexStore::new();
    heap_store.replace(base_entries);

    // 1. Add a direct child under `/Users/alice/projects/` (whose base `dir_direct_refs == 0`).
    let added = make_entry(
        "README.md",
        "/Users/alice/projects/README.md",
        false,
        120,
        1_700_000_020,
        1_600_000_020,
    );
    heap_store.add_entries(vec![added.clone()]);
    mmap_store.add_entries(vec![added]);

    // Also tombstone all records with extension `.myse` so dotfile `.myse` fallback must trigger.
    let mut rm = HashSet::new();
    rm.insert("/Users/alice/projects/app/a.myse".to_string());
    heap_store.remove_paths(&rm);
    mmap_store.remove_paths(&rm);

    assert!(mmap_store.read().v7_section_sizes().is_some(), "must remain MmapV7");
    mmap_store.read().validate().expect("v7 validate must pass");

    let run = |store: &IndexStore, q: &str, match_path: bool| -> Vec<String> {
        search_store(
            store,
            &SearchRequest {
                query: q,
                filter: QueryFilter::default(),
                max_results: 50,
                mode: SearchMode::Auto,
                case_sensitivity: CaseSensitivity::Auto,
                sort: SearchSort::Relevance,
                match_path,
            },
        )
        .results
        .into_iter()
        .map(|r| r.entry.path)
        .collect()
    };

    // Relative path, `in:` scope, negation path filter, and tombstoned ext fallback must match Heap.
    for (q, mp, expected_present, expected_absent) in [
        ("projects/README.md", true, Some("/Users/alice/projects/README.md"), None),
        ("in:projects README", false, Some("/Users/alice/projects/README.md"), None),
        ("README !projects/", false, None, Some("/Users/alice/projects/README.md")),
        ("README !alice", false, None, Some("/Users/alice/projects/README.md")),
        (".myse", false, Some("/Users/alice/projects/app/.mysecret"), None),
    ] {
        let h = run(&heap_store, q, mp);
        let m = run(&mmap_store, q, mp);
        assert_eq!(h, m, "Heap vs MmapV7 mismatch for {q:?}");
        if let Some(p) = expected_present {
            assert!(m.iter().any(|x| x == p), "expected {p} for {q:?}, got {m:?}");
        }
        if let Some(p) = expected_absent {
            assert!(!m.iter().any(|x| x == p), "expected {p} excluded for {q:?}, got {m:?}");
        }
    }

    // 1b. Re-adding a delta file with a previously cached dead base extension resurrects `.myse`.
    let resurrected = make_entry(
        "b.myse",
        "/Users/alice/projects/app/b.myse",
        false,
        75,
        1_700_000_025,
        1_600_000_025,
    );
    heap_store.add_entries(vec![resurrected.clone()]);
    mmap_store.add_entries(vec![resurrected]);
    assert_eq!(run(&heap_store, ".myse", false), run(&mmap_store, ".myse", false));
    assert_eq!(
        run(&mmap_store, ".myse", false),
        vec!["/Users/alice/projects/app/b.myse".to_string()]
    );

    // 2. Rename prefix rejects non-rooted prefix cleanly and updates extension on file rename.
    let cache_path2 = temp.path().join("delta_repersist.v7");
    save_compact(&mmap_store.read(), None, &cache_path2).unwrap();
    let (mut mmap_idx, _) = load_compact(&cache_path2).unwrap();
    assert_eq!(mmap_idx.rename_prefix("relative/old", "relative/new"), Ok(0));
    assert_eq!(
        mmap_idx.rename_prefix(
            "/Users/alice/projects/README.md",
            "/Users/alice/projects/README.markdown"
        ),
        Ok(1)
    );
    let cache_path3 = temp.path().join("delta_repersist_after_rename.v7");
    save_compact(&mmap_idx, None, &cache_path3).unwrap();
    let (reloaded, _) = load_compact(&cache_path3).unwrap();
    let reloaded_store = IndexStore::new();
    reloaded_store.replace_compact(reloaded);
    assert_eq!(
        run(&reloaded_store, ".markdown", false),
        vec!["/Users/alice/projects/README.markdown".to_string()]
    );
}
