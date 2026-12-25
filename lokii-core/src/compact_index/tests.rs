use super::*;

#[test]
fn legacy_cache_decode_borrows_strings_and_compact_outlives_payload() {
    let originals = vec![
        FileEntry {
            name: "中文.rs".into(),
            path: "/space dir/中文.rs".into(),
            extension: "rs".into(),
            is_dir: false,
            size: u64::MAX,
            modified: u64::MAX,
            created_at: u64::MAX,
        },
        FileEntry {
            name: "alias".into(),
            path: "/actual".into(),
            extension: "".into(),
            is_dir: true,
            size: 0,
            modified: 0,
            created_at: 0,
        },
    ];
    let compact = {
        let payload = bitcode::encode(&originals);
        let decoded: Vec<BorrowedFileEntry<'_>> = bitcode::decode(&payload).unwrap();
        let payload_start = payload.as_ptr() as usize;
        let payload_end = payload_start + payload.len();
        for record in &decoded {
            for text in [record.name, record.path, record.extension] {
                if !text.is_empty() {
                    assert!((payload_start..payload_end).contains(&(text.as_ptr() as usize)));
                    assert!(text.as_ptr() as usize + text.len() <= payload_end);
                }
            }
        }
        CompactIndex::from_borrowed_entries(decoded).unwrap()
    };
    for (ordinal, original) in originals.iter().enumerate() {
        assert_eq!(&compact.materialize(EntryId(ordinal)).unwrap(), original);
    }
    compact.validate().unwrap();
}

// 经编码再按 CacheIndex 解码：顺带守住借用编码与读取侧的线格式一致。
fn cache_fixture() -> CacheIndex {
    let encoded = CompactIndex::from_entries([FileEntry {
        name: "main.rs".into(),
        path: "/src/main.rs".into(),
        extension: "rs".into(),
        is_dir: false,
        size: u64::MAX,
        modified: u64::MAX,
        created_at: u64::MAX,
    }])
    .unwrap()
    .encode_cache();
    bitcode::decode(&encoded).unwrap()
}

#[test]
fn borrowed_cache_encoding_matches_owned() {
    let encoded = CompactIndex::from_entries([
        FileEntry {
            name: "main.rs".into(),
            path: "/src/main.rs".into(),
            extension: "rs".into(),
            is_dir: false,
            size: 1,
            modified: 2,
            created_at: 3,
        },
        FileEntry {
            name: "src".into(),
            path: "/src".into(),
            extension: String::new(),
            is_dir: true,
            size: 0,
            modified: 0,
            created_at: 0,
        },
        FileEntry {
            name: "报告\u{1F4C4}.txt".into(),
            path: "/文档/报告\u{1F4C4}.txt".into(),
            extension: "txt".into(),
            is_dir: false,
            size: 4,
            modified: 5,
            created_at: 6,
        },
    ])
    .unwrap()
    .encode_cache();
    let owned: CacheIndex = bitcode::decode(&encoded).unwrap();
    assert_eq!(bitcode::encode(&owned), encoded);
}

#[test]
fn cache_rejects_each_out_of_range_reference() {
    for field in 0..4 {
        let mut cache = cache_fixture();
        match field {
            0 => cache.records[0].name = u32::MAX,
            1 => cache.records[0].extension = u32::MAX,
            2 => cache.records[0].path = u32::MAX,
            _ => cache.records[0].raw_path = true,
        }
        assert!(matches!(
            CompactIndex::from_cache(cache),
            Err(IndexError::InvalidReference)
        ));
    }
}

#[test]
fn cache_rejects_duplicate_and_unused_strings() {
    let mut duplicate = cache_fixture();
    duplicate.names.push(duplicate.names[0].clone());
    let mut second = duplicate.records[0];
    second.name = 1;
    duplicate.records.push(second);
    assert!(matches!(
        CompactIndex::from_cache(duplicate),
        Err(IndexError::InvalidReference)
    ));

    let mut unused = cache_fixture();
    unused.parents.push("/unused/".into());
    assert!(matches!(
        CompactIndex::from_cache(unused),
        Err(IndexError::InvalidReference)
    ));
}

#[test]
fn cache_rejects_invalid_split_path_representation() {
    for field in 0..3 {
        let mut cache = cache_fixture();
        match field {
            0 => cache.parents[0] = "/src".into(),
            1 => cache.names[0] = "sub/main.rs".into(),
            _ => cache.names[0].clear(),
        }
        assert!(matches!(
            CompactIndex::from_cache(cache),
            Err(IndexError::InvalidReference)
        ));
    }
}

#[test]
fn rebase_mount_root_handles_root_entry_subpaths_and_cache_roundtrip() {
    let entries = vec![
        FileEntry {
            name: "Share".into(),
            path: "/Volumes/Share".into(),
            is_dir: true,
            size: 0,
            modified: 10,
            created_at: 1,
            extension: "".into(),
        },
        FileEntry {
            name: "a.txt".into(),
            path: "/Volumes/Share/a.txt".into(),
            is_dir: false,
            size: 5,
            modified: 20,
            created_at: 2,
            extension: "txt".into(),
        },
        FileEntry {
            name: "b.rs".into(),
            path: "/Volumes/Share/sub/b.rs".into(),
            is_dir: false,
            size: 9,
            modified: 30,
            created_at: 3,
            extension: "rs".into(),
        },
    ];
    let mut index = CompactIndex::from_entries(entries).unwrap();
    index.rebase_mount_root("/Volumes/Share", "/Volumes/Share-1").unwrap();
    let encoded = index.encode_cache();
    let cache: CacheIndex = bitcode::decode(&encoded).unwrap();
    let reloaded = CompactIndex::from_cache(cache).unwrap();
    let paths: Vec<String> = (0..reloaded.len())
        .map(|i| reloaded.view(EntryId(i)).unwrap().materialize().path)
        .collect();
    assert!(paths.contains(&"/Volumes/Share-1".to_string()));
    assert!(paths.contains(&"/Volumes/Share-1/a.txt".to_string()));
    assert!(paths.contains(&"/Volumes/Share-1/sub/b.rs".to_string()));
    let hit_paths: Vec<String> = crate::search::path_search::search_index(
        &reloaded,
        &crate::search::path_query::PathQuery::parse_with_case("in:/Volumes/Share-1 b.rs", false).unwrap(),
        &crate::search::CompiledRecordFilter::default(),
        10,
        false,
        false,
    )
    .into_iter()
    .map(|r| r.entry.path)
    .collect();
    assert_eq!(hit_paths, vec!["/Volumes/Share-1/sub/b.rs"]);
}

#[test]
fn rebase_mount_root_reverse_and_boundary_safety() {
    let entries = vec![
        FileEntry {
            name: "Share".into(),
            path: "/Volumes/Share".into(),
            is_dir: true,
            size: 0,
            modified: 10,
            created_at: 1,
            extension: "".into(),
        },
        FileEntry {
            name: "a.txt".into(),
            path: "/Volumes/Share/a.txt".into(),
            is_dir: false,
            size: 5,
            modified: 20,
            created_at: 2,
            extension: "txt".into(),
        },
        FileEntry {
            name: "b.rs".into(),
            path: "/Volumes/Share/sub/b.rs".into(),
            is_dir: false,
            size: 9,
            modified: 30,
            created_at: 3,
            extension: "rs".into(),
        },
        FileEntry {
            name: "other.txt".into(),
            path: "/Volumes/ShareExtra/other.txt".into(),
            is_dir: false,
            size: 3,
            modified: 40,
            created_at: 4,
            extension: "txt".into(),
        },
    ];
    let mut index = CompactIndex::from_entries(entries).unwrap();
    let count = index.rebase_mount_root("/Volumes/Share", "/Volumes/Share-1").unwrap();
    assert_eq!(count, 3);

    // Boundary check: /Volumes/ShareExtra/other.txt must NOT be modified
    let paths: Vec<String> = (0..index.len())
        .map(|i| index.view(EntryId(i)).unwrap().materialize().path)
        .collect();
    assert!(paths.contains(&"/Volumes/ShareExtra/other.txt".to_string()));
    assert!(!paths.contains(&"/Volumes/Share-1Extra/other.txt".to_string()));
    assert!(paths.contains(&"/Volumes/Share-1".to_string()));
    assert!(paths.contains(&"/Volumes/Share-1/a.txt".to_string()));
    assert!(paths.contains(&"/Volumes/Share-1/sub/b.rs".to_string()));

    // Invariants must strictly hold
    index.validate().unwrap();

    // Reverse rebase back to /Volumes/Share
    let reverse_count = index.rebase_mount_root("/Volumes/Share-1", "/Volumes/Share").unwrap();
    assert_eq!(reverse_count, 3);

    let restored_paths: Vec<String> = (0..index.len())
        .map(|i| index.view(EntryId(i)).unwrap().materialize().path)
        .collect();
    assert!(restored_paths.contains(&"/Volumes/Share".to_string()));
    assert!(restored_paths.contains(&"/Volumes/Share/a.txt".to_string()));
    assert!(restored_paths.contains(&"/Volumes/Share/sub/b.rs".to_string()));
    assert!(restored_paths.contains(&"/Volumes/ShareExtra/other.txt".to_string()));

    index.validate().unwrap();
    let encoded = index.encode_cache();
    let cache: CacheIndex = bitcode::decode(&encoded).unwrap();
    let reloaded = CompactIndex::from_cache(cache).unwrap();
    assert_eq!(reloaded.len(), 4);
}

#[test]
fn rebase_fallback_accurate_count_on_rebuilt_records() {
    let entries = vec![
        FileEntry {
            name: "Share".into(),
            path: "/Volumes/Share".into(),
            is_dir: true,
            size: 0,
            modified: 10,
            created_at: 1,
            extension: "".into(),
        },
        FileEntry {
            name: "a.txt".into(),
            path: "/Volumes/Share/a.txt".into(),
            is_dir: false,
            size: 5,
            modified: 20,
            created_at: 2,
            extension: "txt".into(),
        },
        FileEntry {
            name: "other.txt".into(),
            path: "/Volumes/Other/other.txt".into(),
            is_dir: false,
            size: 3,
            modified: 40,
            created_at: 4,
            extension: "txt".into(),
        },
    ];
    let mut index = CompactIndex::from_entries(entries).unwrap();
    let count = index.rebase_fallback("/Volumes/Share", "/Volumes/Share-1").unwrap();
    assert_eq!(count, 2);
    assert_eq!(index.len(), 3);
    index.validate().unwrap();

    let paths: Vec<String> = (0..index.len())
        .map(|i| index.view(EntryId(i)).unwrap().materialize().path)
        .collect();
    assert!(paths.contains(&"/Volumes/Share-1".to_string()));
    assert!(paths.contains(&"/Volumes/Share-1/a.txt".to_string()));
    assert!(paths.contains(&"/Volumes/Other/other.txt".to_string()));
}

#[test]
fn rebase_fallback_handles_multibyte_utf8_at_prefix_length_without_panic() {
    let entries = vec![
        FileEntry {
            name: "a.txt".into(),
            path: "/Volumes/Disk/a.txt".into(),
            is_dir: false,
            size: 5,
            modified: 20,
            created_at: 2,
            extension: "txt".into(),
        },
        FileEntry {
            name: "b.txt".into(),
            // "/Volumes/Disk/" 长度为 14 字节，此处第 14 字节正好落在 '享' 的多字节 UTF-8 编码内部
            path: "/Volumes/共享盘/b.txt".into(),
            is_dir: false,
            size: 8,
            modified: 30,
            created_at: 3,
            extension: "txt".into(),
        },
    ];
    let mut index = CompactIndex::from_entries(entries).unwrap();
    let count = index.rebase_fallback("/Volumes/Disk", "/Volumes/Disk-1").unwrap();
    assert_eq!(count, 1);
    index.validate().unwrap();
    let paths: Vec<String> = (0..index.len())
        .map(|i| index.view(EntryId(i)).unwrap().materialize().path)
        .collect();
    assert!(paths.contains(&"/Volumes/Disk-1/a.txt".to_string()));
    assert!(paths.contains(&"/Volumes/共享盘/b.txt".to_string()));
}

#[test]
fn borrowed_cache_decode_borrows_strings_and_roundtrips_dense_and_sparse() {
    let originals = vec![
        FileEntry {
            name: "main.rs".into(),
            path: "/src/main.rs".into(),
            extension: "rs".into(),
            is_dir: false,
            size: 10,
            modified: 100,
            created_at: 50,
        },
        FileEntry {
            name: "temp.log".into(),
            path: "/tmp/temp.log".into(),
            extension: "log".into(),
            is_dir: false,
            size: 20,
            modified: 200,
            created_at: 60,
        },
        FileEntry {
            name: "中文文档.md".into(),
            path: "/文档/中文文档.md".into(),
            extension: "md".into(),
            is_dir: false,
            size: 30,
            modified: 300,
            created_at: 70,
        },
    ];

    // 1. 紧凑无空洞编码路径（零 records 克隆）+ 零拷贝 BorrowedCacheIndex 解码
    let mut index = CompactIndex::from_entries(originals.clone()).unwrap();
    let dense_encoded = index.encode_cache();
    let dense_reloaded = {
        let borrowed: BorrowedCacheIndex<'_> = bitcode::decode(&dense_encoded).unwrap();
        let start = dense_encoded.as_ptr() as usize;
        let end = start + dense_encoded.len();
        for text in borrowed
            .names
            .iter()
            .chain(&borrowed.parents)
            .chain(&borrowed.extensions)
        {
            if !text.is_empty() {
                let ptr = text.as_ptr() as usize;
                assert!((start..end).contains(&ptr));
                assert!(ptr + text.len() <= end);
            }
        }
        CompactIndex::from_borrowed_cache(borrowed).unwrap()
    };
    dense_reloaded.validate().unwrap();
    assert_eq!(dense_reloaded.len(), originals.len());
    for (i, orig) in originals.iter().enumerate() {
        assert_eq!(&dense_reloaded.materialize(EntryId(i)).unwrap(), orig);
    }

    // 2. 删除中间条目产生池空洞后，稀疏重映射路径编码同样与 CacheIndex 线格式一致
    index.remove_matching(|view| view.name == "temp.log");
    assert!(!index.heap().names.is_dense());
    let sparse_encoded = index.encode_cache();
    let owned: CacheIndex = bitcode::decode(&sparse_encoded).unwrap();
    assert_eq!(bitcode::encode(&owned), sparse_encoded);
    let borrowed: BorrowedCacheIndex<'_> = bitcode::decode(&sparse_encoded).unwrap();
    let sparse_reloaded = CompactIndex::from_borrowed_cache(borrowed).unwrap();
    sparse_reloaded.validate().unwrap();
    assert_eq!(sparse_reloaded.len(), 2);
    assert_eq!(sparse_reloaded.materialize(EntryId(0)).unwrap(), originals[0]);
    assert_eq!(sparse_reloaded.materialize(EntryId(1)).unwrap(), originals[2]);
}

#[test]
fn rebase_mount_root_retains_warmed_query_index_and_updates_parent_meta() {
    let entries = vec![
        FileEntry {
            name: ".HiddenShare".into(),
            path: "/Volumes/.HiddenShare".into(),
            is_dir: true,
            size: 0,
            modified: 10,
            created_at: 1,
            extension: "".into(),
        },
        FileEntry {
            name: "report.pdf".into(),
            path: "/Volumes/.HiddenShare/docs/report.pdf".into(),
            is_dir: false,
            size: 42,
            modified: 20,
            created_at: 2,
            extension: "pdf".into(),
        },
    ];
    let mut index = CompactIndex::from_entries(entries).unwrap();
    index.warm_query_index();
    assert!(index.heap().query_index.get().is_some());

    // 从隐藏 3 层路径重映射到非隐藏 4 层路径，同时改变深度、隐藏标记与挂载根名称
    let count = index
        .rebase_mount_root("/Volumes/.HiddenShare", "/Volumes/Share-1/Nested")
        .unwrap();
    assert_eq!(count, 2);
    assert!(
        index.heap().query_index.get().is_some(),
        "in-place rebase must preserve warmed QueryIndex instead of resetting OnceLock"
    );
    index.validate().unwrap();

    let qi = index.heap().query_index();
    let report_record = index.heap().records()[1];
    let (depth, is_hidden) = index.heap().record_parent_meta(&report_record, qi);
    assert_eq!(depth, 4, "parent /Volumes/Share-1/Nested/docs/ has depth 4");
    assert!(!is_hidden, "rebased parent is no longer hidden");

    // 挂载根记录的新名称应可经 CSR 与签名命中，旧名称已被清理
    let new_root_id = index.heap().names.find("Nested").expect("new root name interned");
    assert_eq!(qi.entries(new_root_id), &[0]);
    assert_eq!(index.heap().names.find(".HiddenShare"), None);
}

#[test]
fn apply_event_batch_exact_sibling_removal_excluded_and_upsert_semantics() {
    let mut entries: Vec<FileEntry> = (0..50)
        .map(|i| FileEntry {
            name: format!("sibling_{i:02}.txt"),
            path: format!("/dir/sibling_{i:02}.txt"),
            is_dir: false,
            size: i as u64,
            modified: 100,
            created_at: 10,
            extension: "txt".into(),
        })
        .collect();
    entries.push(FileEntry {
        name: "drop.rs".into(),
        path: "/excl/drop.rs".into(),
        is_dir: false,
        size: 1,
        modified: 100,
        created_at: 10,
        extension: "rs".into(),
    });
    entries.push(FileEntry {
        name: "raw_alias".into(),
        path: "/dir/raw_target".into(),
        is_dir: false,
        size: 1,
        modified: 100,
        created_at: 10,
        extension: "".into(),
    });

    let mut index = CompactIndex::from_entries(entries).unwrap();
    index.warm_query_index();

    let (added, removed) = index
        .apply_event_batch(
            &[],
            &["/excl".into()],
            &["/dir/sibling_05.txt".into()],
            vec![
                FileEntry {
                    name: "sibling_10.txt".into(),
                    path: "/dir/sibling_10.txt".into(),
                    is_dir: false,
                    size: 999,
                    modified: 200,
                    created_at: 10,
                    extension: "txt".into(),
                },
                FileEntry {
                    name: "raw_target".into(),
                    path: "/dir/raw_target".into(),
                    is_dir: false,
                    size: 777,
                    modified: 200,
                    created_at: 10,
                    extension: "".into(),
                },
                FileEntry {
                    name: "brand_new.rs".into(),
                    path: "/dir/brand_new.rs".into(),
                    is_dir: false,
                    size: 12,
                    modified: 200,
                    created_at: 10,
                    extension: "rs".into(),
                },
            ],
        )
        .unwrap();

    // excluded 剔除 1 条不计入 removed；removes 删 1 条 + upserts 覆写 2 条 = removed 3；creates 3 条
    assert_eq!((added, removed), (3, 3));
    assert_eq!(index.len(), 51);
    index.validate().unwrap();

    // 新增唯一名触发 RankedIndex 惰性失效（不阻塞写锁），待下次 ranked_index() 按需重建
    {
        let qi = index.heap().query_index.get().unwrap();
        assert!(
            qi.ranked.lock().unwrap().is_none(),
            "new unique name should lazily invalidate RankedIndex under write lock"
        );
    }
    let rebuilt = index.heap().ranked_index();
    let new_id = index.heap().names.find("brand_new.rs").unwrap();
    assert!(rebuilt.ranked_names.contains(&new_id));
}

#[test]
fn retain_paths_evicts_pooled_and_raw_records_and_keeps_query_index_valid() {
    let entries = vec![
        FileEntry {
            name: "keep.txt".into(),
            path: "/vol/docs/keep.txt".into(),
            is_dir: false,
            size: 10,
            modified: 100,
            created_at: 10,
            extension: "txt".into(),
        },
        FileEntry {
            name: "drop.txt".into(),
            path: "/vol/secret/drop.txt".into(),
            is_dir: false,
            size: 20,
            modified: 100,
            created_at: 10,
            extension: "txt".into(),
        },
        // Include non-canonical raw_path records (name differs from path basename) on both sides.
        FileEntry {
            name: "raw_keep_alias".into(),
            path: "/vol/docs/raw_keep_target".into(),
            is_dir: true,
            size: 0,
            modified: 100,
            created_at: 10,
            extension: "".into(),
        },
        FileEntry {
            name: "raw_drop_alias".into(),
            path: "/vol/secret/raw_drop_target".into(),
            is_dir: false,
            size: 30,
            modified: 100,
            created_at: 10,
            extension: "".into(),
        },
    ];

    let mut index = CompactIndex::from_entries(entries).unwrap();
    assert_eq!(index.pool_counts(), (4, 2, 2, 2));
    assert_eq!(index.records().iter().filter(|r| r.raw_path).count(), 2);
    index.warm_query_index();

    let removed = index.retain_paths(|path, _| !path.contains("/secret"));
    assert_eq!(removed, 2);
    assert_eq!(index.len(), 2);
    assert_eq!(index.pool_counts(), (2, 1, 2, 1));
    assert_eq!(index.records().iter().filter(|r| r.raw_path).count(), 1);
    index.validate().unwrap();

    assert_eq!(index.heap().names.find("drop.txt"), None);
    assert_eq!(index.heap().names.find("raw_drop_alias"), None);
    let kept_paths: Vec<String> = index.iter().map(|(_, v)| v.materialize().path).collect();
    assert!(kept_paths.contains(&"/vol/docs/keep.txt".to_string()));
    assert!(kept_paths.contains(&"/vol/docs/raw_keep_target".to_string()));

    // Verify warmed query index returns the remaining entries and never hits dropped ones.
    let qi = index.heap().query_index();
    assert_eq!(qi.entries(index.heap().names.find("keep.txt").unwrap()).len(), 1);
    let raw_keep_id = index.heap().names.find("raw_keep_alias").unwrap();
    assert_eq!(qi.entries(raw_keep_id).len(), 1);
    assert!(index.heap().ranked_index().ranked_names.contains(&raw_keep_id));
}

#[test]
fn parent_csr_tracks_sorted_ids_and_all_mutations() {
    let make = |name: &str, path: &str, is_dir: bool| FileEntry {
        name: name.into(),
        path: path.into(),
        is_dir,
        size: 10,
        modified: 100,
        created_at: 10,
        extension: String::new(),
    };
    let mut index = CompactIndex::from_entries(vec![
        make("a.txt", "/Users/Beta/a.txt", false),
        make("b.txt", "/Users/alpha/b.txt", false),
        make("c.txt", "/Users/开发/c.txt", false),
        make("raw_alias", "/Users/alpha/real_target", false),
    ])
    .unwrap();

    let assert_csr_consistent = |idx: &CompactIndex| {
        let pcsr = idx.parent_csr();
        let active_pids: Vec<u32> = (0..idx.parent_slot_len() as u32)
            .filter(|&pid| idx.parent_ref_count(pid) > 0)
            .collect();

        let mut seen_ordinals: Vec<u32> = Vec::new();
        for &pid in &active_pids {
            let (base, overflow) = pcsr.parent_slices(pid);
            for &ord in base.iter().chain(overflow.iter()) {
                let rec = &idx.records()[ord as usize];
                assert!(!rec.raw_path);
                assert_eq!(rec.path, pid);
                seen_ordinals.push(ord);
            }
        }
        for &ord in &pcsr.raw_path_ordinals {
            assert!(idx.records()[ord as usize].raw_path);
            seen_ordinals.push(ord);
        }
        seen_ordinals.sort();
        let all_ordinals: Vec<u32> = (0..idx.len() as u32).collect();
        assert_eq!(seen_ordinals, all_ordinals);

        // 验证目录树 DFS 前序涵盖所有活跃父目录且严格子孙可见
        let dfs = idx.parents_tree().dfs_index();
        for &pid in &active_pids {
            assert_ne!(dfs.dfs_pos[pid as usize], u32::MAX);
        }
    };

    assert_csr_consistent(&index);

    // 1. Append into existing parent (hits overflow delta)
    index.push(make("b2.txt", "/Users/alpha/b2.txt", false)).unwrap();
    assert_csr_consistent(&index);

    // 2. Append into brand new parent (must invalidate & rebuild DirTree DFS)
    index.push(make("z.txt", "/Users/zeta/z.txt", false)).unwrap();
    assert_csr_consistent(&index);

    // 3. Rename prefix changing parent and converting raw_path <-> pooled
    index.rename_prefix("/Users/alpha/real_target", "/Users/zeta/real_target").unwrap();
    assert_csr_consistent(&index);

    // 4. Remove exact path
    let drop_set: HashSet<String> = ["/Users/alpha/b.txt".to_string()].into_iter().collect();
    index.remove_exact_paths(&drop_set);
    assert_csr_consistent(&index);

    // 5. Append again to exercise reused freed hole slot guard
    index.push(make("reused.txt", "/Users/BrandNew/reused.txt", false)).unwrap();
    assert_csr_consistent(&index);

    // 6. Rebase mount root
    index.rebase_mount_root("/Users", "/Volumes/Data/Users").unwrap();
    assert_csr_consistent(&index);
}

#[test]
fn csr_presorted_bucket_and_replace_record_name_no_ghost() {
    let make = |name: &str, path: &str, is_dir: bool| FileEntry {
        name: name.into(),
        path: path.into(),
        is_dir,
        size: 10,
        modified: 100,
        created_at: 10,
        extension: String::new(),
    };
    let mut index = CompactIndex::from_entries(vec![
        make("dup.txt", "/a/b/c/dup.txt", false),         // depth 3, non-hidden
        make("dup.txt", "/.hidden/dup.txt", false),       // depth 1, hidden parent
        make("dup.txt", "/dup.txt", true),                // depth 0, dir (+600), non-hidden
        make("dup.txt", "/a/dup.txt", false),             // depth 1, non-hidden
        make("other.txt", "/a/other.txt", false),
    ])
    .unwrap();

    let dup_id = index.heap().names.find("dup.txt").unwrap();
    let bucket = index.bucket_for_name(dup_id);
    assert!(bucket.is_sorted_base);
    assert_eq!(bucket.non_hidden_len, 3);
    // 段内非隐藏序：ord 2 (dir depth 0, +600) -> ord 3 (depth 1, -320) -> ord 0 (depth 3, -960)；后段隐藏：ord 1
    assert_eq!(bucket.entries, &[2, 3, 0, 1]);

    // rename_prefix 使 ordinal 1 改名为 renamed.txt：依赖线性查找 swap_remove，不能留幽灵
    index.rename_prefix("/.hidden/dup.txt", "/.hidden/renamed.txt").unwrap();
    let dup_after = index.entries_for_name(dup_id);
    assert_eq!(dup_after.len(), 3);
    assert!(!dup_after.contains(&1));
    let renamed_id = index.heap().names.find("renamed.txt").unwrap();
    assert_eq!(index.entries_for_name(renamed_id), &[1]);

    // rename_prefix 仅改父目录（文件名保持 dup.txt）：必须将桶移至 overflow（is_sorted_base == false）
    index.rename_prefix("/a/b/c/dup.txt", "/dup_moved/dup.txt").unwrap();
    assert!(!index.bucket_for_name(dup_id).is_sorted_base);
    assert_eq!(index.entries_for_name(dup_id).len(), 3);
}

#[test]
fn ranked_index_stays_consistent_across_all_write_operations() {
    let make = |name: &str, path: &str, is_dir: bool| FileEntry {
        name: name.into(),
        path: path.into(),
        is_dir,
        size: 10,
        modified: 100,
        created_at: 10,
        extension: name
            .rsplit_once('.')
            .map_or_else(String::new, |(_, e)| e.to_string()),
    };
    let mut index = CompactIndex::from_entries(vec![
        make("target.rs", "/deep/a/b/c/target.rs", false),
        make("alpha.rs", "/x/alpha.rs", false),
        make("beta.rs", "/y/beta.rs", false),
    ])
    .unwrap();
    index.warm_query_index();

    // 1. 向已有 name_id (target.rs) 追加更浅记录：必须失效 RankedIndex 并抬高其 static_exact_key
    index.add_entries(vec![make("target.rs", "/target.rs", false)]).unwrap();
    assert!(index.heap().query_index.get().unwrap().ranked.lock().unwrap().is_none());
    let r1 = index.heap().ranked_index();
    let tid = index.heap().names.find("target.rs").unwrap();
    assert!(r1.ranked_names.contains(&tid));
    let target_pos = r1.ranked_names.iter().position(|&id| id == tid).unwrap();
    let alpha_pos = r1
        .ranked_names
        .iter()
        .position(|&id| id == index.heap().names.find("alpha.rs").unwrap())
        .unwrap();
    assert!(target_pos < alpha_pos, "shallower target.rs must outrank /x/alpha.rs");

    // 2. push / remove_exact_paths / rename_prefix / apply_event_batch / retain_paths / rebase_mount_root
    index.push(make("added.txt", "/z/added.txt", false)).unwrap();
    assert!(index.heap().query_index.get().unwrap().ranked.lock().unwrap().is_none());
    let _ = index.heap().ranked_index();

    let drop_set: HashSet<String> = ["/deep/a/b/c/target.rs".to_string()].into_iter().collect();
    index.remove_exact_paths(&drop_set);
    assert!(index.heap().query_index.get().unwrap().ranked.lock().unwrap().is_none());
    let _ = index.heap().ranked_index();

    index.rename_prefix("/y/beta.rs", "/beta.rs").unwrap();
    assert!(index.heap().query_index.get().unwrap().ranked.lock().unwrap().is_none());
    let _ = index.heap().ranked_index();

    index
        .apply_event_batch(&[], &[], &["/z/added.txt".into()], vec![make("new.md", "/new.md", false)])
        .unwrap();
    assert!(index.heap().query_index.get().unwrap().ranked.lock().unwrap().is_none());
    let _ = index.heap().ranked_index();

    index.retain_paths(|p, _| p != "/x/alpha.rs");
    assert!(index.heap().query_index.get().unwrap().ranked.lock().unwrap().is_none());
    let r2 = index.heap().ranked_index();
    assert_eq!(index.heap().names.find("alpha.rs"), None);
    assert!(!r2.exact_bucket(crate::string_pool::hash_ascii_lower_64(b"alpha")).is_empty() == false);

    index.rebase_mount_root("/beta.rs", "/Volumes/Disk/beta.rs").unwrap();
    assert!(index.heap().query_index.get().unwrap().ranked.lock().unwrap().is_none());
    let r3 = index.heap().ranked_index();
    assert!(r3.ranked_names.contains(&index.heap().names.find("beta.rs").unwrap()));
}

#[test]
fn columnar_signatures_match_row_contains_and_empty_ext_bucket() {
    let make = |name: &str, path: &str, is_dir: bool| FileEntry {
        name: name.into(),
        path: path.into(),
        is_dir,
        size: 10,
        modified: 100,
        created_at: 10,
        extension: if is_dir {
            String::new()
        } else {
            std::path::Path::new(name)
                .extension()
                .map(|e| e.to_string_lossy().into_owned())
                .unwrap_or_default()
        },
    };
    let mut entries = vec![
        make("Makefile", "/Makefile", false),
        make("noext", "/sub/noext", false),
        make(".gitignore", "/.gitignore", false),
        make("foo.", "/foo.", false),
        make("開發文档.md", "/開發文档.md", false),
        make("Cafe\u{0301}.txt", "/Cafe\u{0301}.txt", false),
        make("a_b_c+d(1)[2]{3}@#.rs", "/a_b_c+d(1)[2]{3}@#.rs", false),
    ];
    for i in 0..200 {
        entries.push(make(&format!("file_{i:04}.rs"), &format!("/d{i}/file_{i:04}.rs"), false));
    }
    let index = CompactIndex::from_entries(entries).unwrap();
    let qi = index.heap().query_index();
    let ranked = index.heap().ranked_index();

    // 验证空扩展名桶精确包含无点号/仅前置点/空扩展条目
    let empty_names: HashSet<&str> = ranked
        .empty_ext_names
        .iter()
        .filter_map(|&id| index.name_text(id))
        .collect();
    assert!(empty_names.contains("Makefile"));
    assert!(empty_names.contains("noext"));
    assert!(empty_names.contains(".gitignore"));
    assert!(empty_names.contains("foo."));
    assert!(!empty_names.contains("file_0001.rs"));

    let queries = [
        "", "file", "file_00", "rs", ".rs", "+", "@#", "()", "[]", "{}", "kaifa",
        "文档", "开发", "cafe", "foo", "z_missing", "ab", "0001", "git", "a_b",
    ];
    let words = ranked.col_sigs.words;
    for q in queries {
        let sub_req = crate::string_pool::NameSignature::from_substring_query(q);
        let fuzzy_req = crate::string_pool::NameSignature::from_fuzzy_query(q);
        for req in [sub_req, fuzzy_req] {
            let col_ref = ranked.col_sigs.as_ref();
            let plan = ColumnarQueryPlan::compile(col_ref, req);
            for w in 0..words {
                let valid = if (w + 1) * 64 <= ranked.ranked_names.len() {
                    u64::MAX
                } else {
                    let rem = ranked.ranked_names.len() - w * 64;
                    (1u64 << rem) - 1
                };
                let mask = plan.match_word(col_ref, w, valid);
                for bit in 0..64 {
                    if (valid & (1u64 << bit)) == 0 {
                        continue;
                    }
                    let rank_pos = w * 64 + bit;
                    let name_id = ranked.ranked_names[rank_pos];
                    let expected = qi.signature_at(name_id).contains(req);
                    let actual = ((mask >> bit) & 1) != 0;
                    assert_eq!(
                        actual, expected,
                        "columnar mismatch q={q:?} name={:?} req={:?}",
                        index.name_text(name_id),
                        req
                    );
                }
            }
        }
    }
}

#[test]
fn large_index_tombstones_and_overlay_preserve_ranked_arc_and_roundtrip() {
    let make = |name: &str, path: &str, size: u64, modified: u64, is_dir: bool| FileEntry {
        name: name.into(),
        path: path.into(),
        is_dir,
        size,
        modified,
        created_at: 10,
        extension: if is_dir {
            String::new()
        } else {
            std::path::Path::new(name)
                .extension()
                .and_then(|e| e.to_str())
                .map(str::to_lowercase)
                .unwrap_or_default()
        },
    };

    let count = 10_000usize;
    let mut entries = Vec::with_capacity(count);
    for i in 0..count {
        let dir = format!("/vol/d{:03}", i / 20);
        let name = format!("item_{i:05}.rs");
        entries.push(make(&name, &format!("{dir}/{name}"), 100 + i as u64, 1_000 + i as u64, false));
    }

    let mut index = CompactIndex::from_entries(entries).unwrap();
    index.warm_query_index();
    let ranked_ptr = std::sync::Arc::as_ptr(&index.heap().ranked_index());

    // 1. Single-file create
    index
        .apply_event_batch(
            &[],
            &[],
            &[],
            vec![make("created_overlay.md", "/vol/d000/created_overlay.md", 777, 9_999, false)],
        )
        .unwrap();
    assert_eq!(index.len(), 10_001);
    assert_eq!(index.heap().tombstone_count, 0);
    assert_eq!(std::sync::Arc::as_ptr(&index.heap().ranked_index()), ranked_ptr);

    // 2. Single-file edit (upsert)
    index
        .apply_event_batch(
            &[],
            &[],
            &[],
            vec![make("item_00042.rs", "/vol/d002/item_00042.rs", 9_999, 88_888, false)],
        )
        .unwrap();
    assert_eq!(index.len(), 10_001);
    assert!(index.heap().tombstone_count >= 1);
    assert_eq!(std::sync::Arc::as_ptr(&index.heap().ranked_index()), ranked_ptr);

    // 3. Single-file rename
    index
        .apply_event_batch(
            &[("/vol/d000/item_00001.rs".into(), "/vol/d000/item_00001_renamed.rs".into())],
            &[],
            &[],
            vec![],
        )
        .unwrap();
    assert_eq!(index.len(), 10_001);
    assert_eq!(std::sync::Arc::as_ptr(&index.heap().ranked_index()), ranked_ptr);

    // 4. Single-file delete -> tombstone deferred, RankedIndex Arc preserved
    let (_, removed) = index
        .apply_event_batch(&[], &[], &["/vol/d000/item_00002.rs".into()], vec![])
        .unwrap();
    assert_eq!(removed, 1);
    assert_eq!(index.len(), 10_000);
    assert!(index.heap().tombstone_count >= 2);
    assert_eq!(std::sync::Arc::as_ptr(&index.heap().ranked_index()), ranked_ptr);
    index.validate().unwrap();
    assert!(index.heap().query_index().has_overlay());

    // Verify cache round-trip strips tombstones cleanly
    let encoded = index.encode_cache();
    let decoded: BorrowedCacheIndex<'_> = bitcode::decode(&encoded).unwrap();
    let roundtrip = CompactIndex::from_borrowed_cache(decoded).unwrap();
    roundtrip.validate().unwrap();
    assert_eq!(roundtrip.len(), index.len());
    assert_eq!(roundtrip.heap().tombstone_count, 0);

    // Verify explicit compaction drops tombstones to zero
    index.heap_mut().compact_tombstones();
    assert_eq!(index.heap().tombstone_count, 0);
    assert_eq!(index.len(), 10_000);
    assert_eq!(index.records().len(), 10_000);
    index.validate().unwrap();
}

#[test]
fn direct_children_works_on_heap_and_mmap_v7_including_delta_mutations() {
    let make = |name: &str, path: &str, is_dir: bool, size: u64, modified: u64| FileEntry {
        name: name.into(),
        path: path.into(),
        is_dir,
        size,
        modified,
        created_at: 10,
        extension: String::new(),
    };

    let entries = vec![
        make("top.txt", "/top.txt", false, 5, 50),
        make("NAS", "/Volumes/NAS", true, 0, 100),
        make("a.txt", "/Volumes/NAS/a.txt", false, 111, 200),
        make("sub", "/Volumes/NAS/sub", true, 0, 300),
        make("deep.txt", "/Volumes/NAS/sub/deep.txt", false, 999, 400),
        make("nested", "/Volumes/NAS/sub/nested", true, 0, 500),
        make("leaf.txt", "/Volumes/NAS/sub/nested/leaf.txt", false, 7, 600),
    ];

    let sort_children = |mut v: Vec<DirectChildSnapshot>| {
        v.sort_by(|a, b| a.name.cmp(&b.name));
        v
    };

    let mut heap = CompactIndex::from_entries(entries).unwrap();
    let expected_nas = vec![
        DirectChildSnapshot {
            name: "a.txt".into(),
            is_dir: false,
            size: 111,
            modified: 200,
        },
        DirectChildSnapshot {
            name: "sub".into(),
            is_dir: true,
            size: 0,
            modified: 300,
        },
    ];
    assert_eq!(sort_children(heap.direct_children("/Volumes/NAS")), expected_nas);
    assert_eq!(sort_children(heap.direct_children("/Volumes/NAS/")), expected_nas);
    assert!(heap.direct_children("/Volumes/Missing").is_empty());
    assert!(heap.direct_children("").is_empty());
    assert_eq!(
        heap.direct_children("/"),
        vec![DirectChildSnapshot {
            name: "top.txt".into(),
            is_dir: false,
            size: 5,
            modified: 50,
        }]
    );

    let dir = tempfile::TempDir::new().unwrap();
    let cache_path = dir.path().join("direct_children.v7.cache");
    crate::cache::save_compact(&heap, None, &cache_path).unwrap();
    let (mut mmap, _) = crate::cache::load_compact(&cache_path).unwrap();
    assert!(mmap.is_mmap_v7());

    assert_eq!(sort_children(mmap.direct_children("/Volumes/NAS")), expected_nas);
    assert_eq!(sort_children(mmap.direct_children("/Volumes/NAS/")), expected_nas);
    assert_eq!(
        sort_children(mmap.direct_children("/Volumes/NAS/sub")),
        vec![
            DirectChildSnapshot {
                name: "deep.txt".into(),
                is_dir: false,
                size: 999,
                modified: 400,
            },
            DirectChildSnapshot {
                name: "nested".into(),
                is_dir: true,
                size: 0,
                modified: 500,
            },
        ]
    );
    assert_eq!(
        mmap.direct_children("/"),
        vec![DirectChildSnapshot {
            name: "top.txt".into(),
            is_dir: false,
            size: 5,
            modified: 50,
        }]
    );
    assert!(mmap.direct_children("/Volumes/Missing").is_empty());

    // Exercise delta additions, metadata overwrite, and tombstone on both Heap and MmapV7
    let delta_adds = vec![
        make("a.txt", "/Volumes/NAS/a.txt", false, 222, 250),
        make("b.txt", "/Volumes/NAS/b.txt", false, 333, 260),
        make("fresh_dir", "/Volumes/NAS/fresh_dir", true, 0, 270),
        make("in_fresh.txt", "/Volumes/NAS/fresh_dir/in_fresh.txt", false, 1, 271),
    ];
    heap.apply_event_batch(&[], &[], &["/Volumes/NAS/sub".into()], delta_adds.clone())
        .unwrap();
    mmap.apply_event_batch(&[], &[], &["/Volumes/NAS/sub".into()], delta_adds)
        .unwrap();

    let expected_after = vec![
        DirectChildSnapshot {
            name: "a.txt".into(),
            is_dir: false,
            size: 222,
            modified: 250,
        },
        DirectChildSnapshot {
            name: "b.txt".into(),
            is_dir: false,
            size: 333,
            modified: 260,
        },
        DirectChildSnapshot {
            name: "fresh_dir".into(),
            is_dir: true,
            size: 0,
            modified: 270,
        },
    ];
    assert_eq!(sort_children(heap.direct_children("/Volumes/NAS")), expected_after);
    assert_eq!(sort_children(mmap.direct_children("/Volumes/NAS")), expected_after);
    assert!(heap.direct_children("/Volumes/NAS/sub").is_empty());
    assert!(mmap.direct_children("/Volumes/NAS/sub").is_empty());
}

#[test]
fn resolve_dir_path_ci_handles_exact_folded_delta_and_ambiguous_casings() {
    let make = |name: &str, path: &str, is_dir: bool| FileEntry {
        name: name.into(),
        path: path.into(),
        is_dir,
        size: if is_dir { 0 } else { 10 },
        modified: 100,
        created_at: 10,
        extension: String::new(),
    };

    let entries = vec![
        make("nas", "/Volumes/nas", true),
        make("Music", "/Volumes/nas/Music", true),
        make("track.flac", "/Volumes/nas/Music/track.flac", false),
        make("Sub", "/Volumes/nas/Sub", true),
        make("a.txt", "/Volumes/nas/Sub/a.txt", false),
        make("CaseA", "/Volumes/nas/Dup", true),
        make("x.txt", "/Volumes/nas/Dup/x.txt", false),
        make("CaseB", "/Volumes/nas/dup", true),
        make("y.txt", "/Volumes/nas/dup/y.txt", false),
    ];

    let mut heap = CompactIndex::from_entries(entries).unwrap();
    assert_eq!(
        heap.resolve_dir_path_ci("/Volumes/nas/Music"),
        Some("/Volumes/nas/Music".to_string())
    );
    assert_eq!(
        heap.resolve_dir_path_ci("/volumes/NAS/music/"),
        Some("/Volumes/nas/Music".to_string())
    );
    assert_eq!(
        heap.resolve_dir_path_ci("/volumes/nas/SUB"),
        Some("/Volumes/nas/Sub".to_string())
    );
    assert_eq!(heap.resolve_dir_path_ci("/volumes/nas/dup"), None);
    assert_eq!(heap.resolve_dir_path_ci("/volumes/nas/Missing"), None);

    let dir = tempfile::TempDir::new().unwrap();
    let cache_path = dir.path().join("resolve_ci.v7.cache");
    crate::cache::save_compact(&heap, None, &cache_path).unwrap();
    let (mut mmap, _) = crate::cache::load_compact(&cache_path).unwrap();

    let delta_entries = vec![
        make("b.txt", "/Volumes/nas/Sub/b.txt", false),
        make("Delta", "/Volumes/nas/DeltaDir", true),
        make("d.txt", "/Volumes/nas/DeltaDir/d.txt", false),
    ];
    heap.apply_event_batch(&[], &[], &[], delta_entries.clone()).unwrap();
    mmap.apply_event_batch(&[], &[], &[], delta_entries).unwrap();

    for idx in [&heap, &mmap] {
        assert_eq!(
            idx.resolve_dir_path_ci("/VOLUMES/NAS/sub"),
            Some("/Volumes/nas/Sub".to_string())
        );
        assert_eq!(
            idx.resolve_dir_path_ci("/volumes/nas/deltadir"),
            Some("/Volumes/nas/DeltaDir".to_string())
        );
        assert_eq!(idx.resolve_dir_path_ci("/volumes/nas/DUP"), None);
    }
}

#[test]
fn materialize_to_heap_preserves_base_delta_and_raw_paths_with_dir_map() {
    let make = |name: &str, path: &str, is_dir: bool, size: u64| FileEntry {
        name: name.to_string(),
        path: path.to_string(),
        is_dir,
        size,
        modified: 100 + size,
        created_at: 200 + size,
        extension: if is_dir {
            String::new()
        } else {
            name.rsplit_once('.').map_or(String::new(), |(_, e)| e.to_lowercase())
        },
    };
    let mut entries = vec![
        make("a.rs", "/proj/src/a.rs", false, 10),
        make("b.rs", "/proj/src/b.rs", false, 20),
        make("c.rs", "/proj/src/c.rs", false, 30),
        make("README.md", "/proj/README.md", false, 40),
        make("drop.rs", "/proj/src/drop.rs", false, 50),
    ];
    // 插入非规范原始路径记录，覆盖 materialize_filtered 的 raw_path 回退分支
    entries.push(FileEntry {
        name: "bad".into(),
        path: "relative/bad".into(),
        is_dir: false,
        size: 60,
        modified: 160,
        created_at: 260,
        extension: String::new(),
    });

    let heap = CompactIndex::from_entries(entries).unwrap();
    let dir = tempfile::TempDir::new().unwrap();
    let cache_path = dir.path().join("mat_dir_map.v7.cache");
    crate::cache::save_compact(&heap, None, &cache_path).unwrap();
    let (mut mmap, _) = crate::cache::load_compact(&cache_path).unwrap();

    // 在只读基线上叠加增量删除与新增，再验证物化结果完全等价且引用计数合法
    mmap.apply_event_batch(
        &[],
        &[],
        &["/proj/src/drop.rs".to_string()],
        vec![
            make("d.rs", "/proj/src/d.rs", false, 70),
            make("e.txt", "/proj/docs/e.txt", false, 80),
        ],
    )
    .unwrap();

    let materialized = match &mmap.backing {
        IndexBacking::MmapV7(state) => CompactIndex {
            backing: IndexBacking::Heap(Box::new(state.materialize_to_heap().unwrap())),
        },
        IndexBacking::Heap(_) => panic!("expected MmapV7 backing"),
    };
    materialized.validate().unwrap();
    let mut got: Vec<(String, u64)> = materialized
        .iter()
        .map(|(_, v)| {
            let m = v.materialize();
            (m.path, m.size)
        })
        .collect();
    got.sort();
    assert_eq!(
        got,
        vec![
            ("/proj/README.md".to_string(), 40),
            ("/proj/docs/e.txt".to_string(), 80),
            ("/proj/src/a.rs".to_string(), 10),
            ("/proj/src/b.rs".to_string(), 20),
            ("/proj/src/c.rs".to_string(), 30),
            ("/proj/src/d.rs".to_string(), 70),
            ("relative/bad".to_string(), 60),
        ]
    );
}

#[test]
fn mmap_v7_retain_paths_uses_tombstones_for_small_prunes_and_materializes_for_large_prunes() {
    let dir = tempfile::tempdir().unwrap();
    let cache_path = dir.path().join("prune.cache");

    // 1. 小规模剔除：保持 MmapV7 零拷贝形态，隐藏墓碑条目，并在落盘重写后恢复干净基线。
    let small_entries: Vec<FileEntry> = (0..12)
        .map(|i| FileEntry {
            name: format!("item_{i}.txt"),
            path: format!("/small/item_{i}.txt"),
            is_dir: false,
            size: i as u64 + 1,
            modified: 1_700_000_000,
            created_at: 0,
            extension: "txt".into(),
        })
        .collect();
    let small_heap = CompactIndex::from_entries(small_entries).unwrap();
    crate::cache::save_compact_with_snapshot(
        &small_heap,
        crate::cache::Checkpoint {
            event_id: 1,
            fingerprint: 1,
        },
        &crate::scope_diff::PrimaryScopeSnapshot::from_inputs(
            &crate::config::AppConfig::default(),
            &[],
            &[],
            true,
        ),
        &cache_path,
    )
    .unwrap();
    let (mut mmap_small, _, _) = crate::cache::load_compact_with_snapshot(&cache_path).unwrap();
    assert!(mmap_small.is_mmap_v7());
    let removed = mmap_small.retain_paths(|path, _| !path.ends_with("item_2.txt") && !path.ends_with("item_9.txt"));
    assert_eq!(removed, 2);
    assert!(mmap_small.is_mmap_v7());
    assert!(mmap_small.should_remmap_after_persist());
    assert_eq!(mmap_small.len(), 10);
    assert!(mmap_small.iter().all(|(_, v)| v.name != "item_2.txt" && v.name != "item_9.txt"));

    let compacted_path = dir.path().join("prune_compacted.cache");
    crate::cache::save_compact_with_snapshot(
        &mmap_small,
        crate::cache::Checkpoint {
            event_id: 2,
            fingerprint: 1,
        },
        &crate::scope_diff::PrimaryScopeSnapshot::from_inputs(
            &crate::config::AppConfig::default(),
            &[],
            &[],
            true,
        ),
        &compacted_path,
    )
    .unwrap();
    let (reloaded, _, _) = crate::cache::load_compact_with_snapshot(&compacted_path).unwrap();
    assert!(reloaded.is_mmap_v7());
    assert!(!reloaded.should_remmap_after_persist());
    assert_eq!(reloaded.len(), 10);

    // 1b. 高频同名文件在 base 与已有 overlay 桶内批量打墓碑，仅隐藏被删兄弟条目。
    let shared_entries: Vec<FileEntry> = (0..8)
        .map(|i| FileEntry {
            name: "shared.txt".into(),
            path: format!("/shared/dir_{i}/shared.txt"),
            is_dir: false,
            size: i as u64 + 1,
            modified: 1_700_000_000,
            created_at: 0,
            extension: "txt".into(),
        })
        .collect();
    let shared_heap = CompactIndex::from_entries(shared_entries).unwrap();
    let shared_path = dir.path().join("shared_prune.cache");
    crate::cache::save_compact_with_snapshot(
        &shared_heap,
        crate::cache::Checkpoint {
            event_id: 1,
            fingerprint: 1,
        },
        &crate::scope_diff::PrimaryScopeSnapshot::from_inputs(
            &crate::config::AppConfig::default(),
            &[],
            &[],
            true,
        ),
        &shared_path,
    )
    .unwrap();
    let (mut mmap_shared, _, _) = crate::cache::load_compact_with_snapshot(&shared_path).unwrap();
    assert!(mmap_shared.is_mmap_v7());
    // 先删 1 个触发 overlay 构建，再批量删 4 个验证已有 overlay 桶单遍 retain，同时覆盖 delta 记录。
    assert_eq!(
        mmap_shared.retain_paths(|path, _| !path.contains("/dir_0/")),
        1
    );
    mmap_shared
        .add_entries(vec![FileEntry {
            name: "shared.txt".into(),
            path: "/shared/dir_delta/shared.txt".into(),
            is_dir: false,
            size: 99,
            modified: 1_700_000_000,
            created_at: 0,
            extension: "txt".into(),
        }])
        .unwrap();
    let removed_shared = mmap_shared.retain_paths(|path, _| {
        !path.contains("/dir_1/")
            && !path.contains("/dir_3/")
            && !path.contains("/dir_5/")
            && !path.contains("/dir_delta/")
    });
    assert_eq!(removed_shared, 4);
    assert!(mmap_shared.is_mmap_v7());
    let mut kept_shared: Vec<String> = mmap_shared
        .iter()
        .map(|(_, v)| v.materialize().path)
        .collect();
    kept_shared.sort();
    assert_eq!(
        kept_shared,
        vec![
            "/shared/dir_2/shared.txt",
            "/shared/dir_4/shared.txt",
            "/shared/dir_6/shared.txt",
            "/shared/dir_7/shared.txt",
        ]
    );

    // 2. 超出 overlay 名字桶预算的大规模剔除：自动回退为物化堆索引。
    let big_count = super::mmap_v7::MMAP_DELTA_MAX_OVERLAY_NAMES + 32;
    let big_entries: Vec<FileEntry> = (0..big_count)
        .map(|i| FileEntry {
            name: format!("uniq_name_{i}.bin"),
            path: format!("/big/uniq_name_{i}.bin"),
            is_dir: false,
            size: i as u64,
            modified: 1_700_000_000,
            created_at: 0,
            extension: "bin".into(),
        })
        .collect();
    let big_heap = CompactIndex::from_entries(big_entries).unwrap();
    let big_path = dir.path().join("big_prune.cache");
    crate::cache::save_compact_with_snapshot(
        &big_heap,
        crate::cache::Checkpoint {
            event_id: 3,
            fingerprint: 1,
        },
        &crate::scope_diff::PrimaryScopeSnapshot::from_inputs(
            &crate::config::AppConfig::default(),
            &[],
            &[],
            true,
        ),
        &big_path,
    )
    .unwrap();
    let (mut mmap_big, _, _) = crate::cache::load_compact_with_snapshot(&big_path).unwrap();
    assert!(mmap_big.is_mmap_v7());
    let removed_big = mmap_big.retain_paths(|path, _| path.ends_with("uniq_name_0.bin"));
    assert_eq!(removed_big, big_count - 1);
    assert!(!mmap_big.is_mmap_v7());
    assert_eq!(mmap_big.len(), 1);
}
