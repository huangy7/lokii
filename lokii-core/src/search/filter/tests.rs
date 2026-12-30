use super::*;
use super::compile::*;
use super::parse::*;
use super::tokenize::*;
use crate::indexer::FileEntry;

#[test]
fn test_file_type_matching() {
    assert!(FileType::Document.matches(false, "pdf"));
    assert!(FileType::Document.matches(false, "docx"));
    assert!(!FileType::Document.matches(true, "pdf"));
    assert!(!FileType::Document.matches(false, "rs"));

    assert!(FileType::Code.matches(false, "rs"));
    assert!(FileType::Code.matches(false, "swift"));
    assert!(FileType::Code.matches(false, "vue"));
    assert!(FileType::Code.matches(false, "svelte"));
    assert!(FileType::Code.matches(false, "lua"));
    assert!(FileType::Code.matches(false, "zig"));
    assert!(FileType::Code.matches(false, "dart"));
    assert!(FileType::Code.matches(false, "proto"));
    assert!(FileType::Code.matches(false, "graphql"));

    assert!(FileType::Image.matches(false, "png"));
    assert!(FileType::Image.matches(false, "heic"));
    assert!(!FileType::Image.matches(false, "mp4"));

    assert!(FileType::Media.matches(false, "mp4"));
    assert!(FileType::Media.matches(false, "mp3"));
    assert!(FileType::Media.matches(false, "flac"));
    assert!(!FileType::Media.matches(false, "png"));
    assert!(!FileType::Media.matches(true, "mp4"));

    assert!(FileType::Archive.matches(false, "zip"));
    assert!(FileType::Archive.matches(false, "tar"));
    assert!(FileType::Archive.matches(false, "zst"));
    assert!(FileType::Archive.matches(false, "dmg"));
    assert!(!FileType::Archive.matches(false, "txt"));
    assert!(!FileType::Archive.matches(true, "zip"));

    assert!(FileType::Folder.matches(true, ""));
    assert!(!FileType::Folder.matches(false, "rs"));

    assert!(FileType::All.matches(false, "rs"));
    assert!(FileType::All.matches(true, ""));
    assert_eq!(FileType::default(), FileType::All);
}

#[test]
fn test_is_code_special_filename() {
    assert!(is_code_special_filename("Makefile"));
    assert!(is_code_special_filename("makefile"));
    assert!(is_code_special_filename("Dockerfile"));
    assert!(is_code_special_filename("dockerfile"));
    assert!(is_code_special_filename("Containerfile"));
    assert!(is_code_special_filename("containerfile"));
    assert!(is_code_special_filename("Justfile"));
    assert!(is_code_special_filename("justfile"));
    assert!(is_code_special_filename("LICENSE"));
    assert!(is_code_special_filename("Gemfile"));
    assert!(is_code_special_filename("Rakefile"));
    assert!(!is_code_special_filename("normal.txt"));
}

fn create_test_index() -> CompactIndex {
    let entries = vec![
        FileEntry {
            name: "src".to_string(),
            path: "/workspace/src".to_string(),
            is_dir: true,
            size: 0,
            modified: 0,
            created_at: 0,
            extension: "".to_string(),
        },
        FileEntry {
            name: "main.rs".to_string(),
            path: "/workspace/src/main.rs".to_string(),
            is_dir: false,
            size: 100,
            modified: 0,
            created_at: 0,
            extension: "rs".to_string(),
        },
        FileEntry {
            name: "Makefile".to_string(),
            path: "/workspace/Makefile".to_string(),
            is_dir: false,
            size: 200,
            modified: 0,
            created_at: 0,
            extension: "".to_string(),
        },
        FileEntry {
            name: "unknown".to_string(),
            path: "/workspace/unknown".to_string(),
            is_dir: false,
            size: 50,
            modified: 0,
            created_at: 0,
            extension: "".to_string(),
        },
        FileEntry {
            name: "doc.pdf".to_string(),
            path: "/workspace/doc.pdf".to_string(),
            is_dir: false,
            size: 300,
            modified: 0,
            created_at: 0,
            extension: "pdf".to_string(),
        },
        FileEntry {
            name: "photo.jpg".to_string(),
            path: "/workspace/photo.jpg".to_string(),
            is_dir: false,
            size: 400,
            modified: 0,
            created_at: 0,
            extension: "jpg".to_string(),
        },
        FileEntry {
            name: "icon.png".to_string(),
            path: "/workspace/icon.png".to_string(),
            is_dir: false,
            size: 500,
            modified: 0,
            created_at: 0,
            extension: "png".to_string(),
        },
        FileEntry {
            name: "clip.mp4".to_string(),
            path: "/workspace/clip.mp4".to_string(),
            is_dir: false,
            size: 1000,
            modified: 0,
            created_at: 0,
            extension: "mp4".to_string(),
        },
        FileEntry {
            name: "track.mp3".to_string(),
            path: "/workspace/track.mp3".to_string(),
            is_dir: false,
            size: 2000,
            modified: 0,
            created_at: 0,
            extension: "mp3".to_string(),
        },
        FileEntry {
            name: "bundle.zip".to_string(),
            path: "/workspace/bundle.zip".to_string(),
            is_dir: false,
            size: 3000,
            modified: 0,
            created_at: 0,
            extension: "zip".to_string(),
        },
        FileEntry {
            name: "backup.tar".to_string(),
            path: "/workspace/backup.tar".to_string(),
            is_dir: false,
            size: 4000,
            modified: 0,
            created_at: 0,
            extension: "tar".to_string(),
        },
    ];
    CompactIndex::from_entries(entries).unwrap()
}

#[test]
fn test_compiled_filter_all_matches_all_entries() {
    let index = create_test_index();
    let query_filter = QueryFilter::default();
    let compiled = CompiledRecordFilter::compile(&index, &query_filter);

    for (id, view) in index.iter() {
        assert!(compiled.matches_view(&view), "view {:?} should match All", view.name);
        let record = &index.records()[id.0];
        assert!(
            compiled.matches_record(record, || Some(index.record_name(record))),
            "record {:?} should match All",
            index.record_name(record)
        );
    }
}

#[test]
fn test_compiled_filter_folder_only_matches_directories() {
    let index = create_test_index();
    let query_filter = QueryFilter {
        file_type: FileType::Folder,
        custom_ext: None,
        ..Default::default()
    };
    let compiled = CompiledRecordFilter::compile(&index, &query_filter);

    for (id, view) in index.iter() {
        let expected = view.is_dir;
        assert_eq!(
            compiled.matches_view(&view),
            expected,
            "view {:?} (is_dir: {}) folder match mismatch",
            view.name,
            view.is_dir
        );
        let record = &index.records()[id.0];
        assert_eq!(
            compiled.matches_record(record, || Some(index.record_name(record))),
            expected,
            "record {:?} folder match mismatch",
            index.record_name(record)
        );
    }
}

#[test]
fn test_compiled_filter_code_matches_rs_and_makefile() {
    let index = create_test_index();
    let query_filter = QueryFilter {
        file_type: FileType::Code,
        custom_ext: None,
        ..Default::default()
    };
    let compiled = CompiledRecordFilter::compile(&index, &query_filter);

    for (id, view) in index.iter() {
        let expected = matches!(view.name, "main.rs" | "Makefile");
        assert_eq!(
            compiled.matches_view(&view),
            expected,
            "view {:?} code match mismatch",
            view.name
        );
        let record = &index.records()[id.0];
        assert_eq!(
            compiled.matches_record(record, || Some(index.record_name(record))),
            expected,
            "record {:?} code match mismatch",
            index.record_name(record)
        );
    }
}

#[test]
fn test_compiled_filter_document_matches_pdf_not_rs() {
    let index = create_test_index();
    let query_filter = QueryFilter {
        file_type: FileType::Document,
        custom_ext: None,
        ..Default::default()
    };
    let compiled = CompiledRecordFilter::compile(&index, &query_filter);

    for (id, view) in index.iter() {
        let expected = view.name == "doc.pdf";
        assert_eq!(
            compiled.matches_view(&view),
            expected,
            "view {:?} document match mismatch",
            view.name
        );
        let record = &index.records()[id.0];
        assert_eq!(
            compiled.matches_record(record, || Some(index.record_name(record))),
            expected,
            "record {:?} document match mismatch",
            index.record_name(record)
        );
    }
}

#[test]
fn test_compiled_filter_custom_ext_matching() {
    let index = create_test_index();
    let query_filter = QueryFilter {
        file_type: FileType::All,
        custom_ext: Some("jpg".to_string()),
        ..Default::default()
    };
    let compiled = CompiledRecordFilter::compile(&index, &query_filter);

    for (id, view) in index.iter() {
        let expected = view.name == "photo.jpg";
        assert_eq!(
            compiled.matches_view(&view),
            expected,
            "view {:?} custom ext match mismatch",
            view.name
        );
        let record = &index.records()[id.0];
        assert_eq!(
            compiled.matches_record(record, || Some(index.record_name(record))),
            expected,
            "record {:?} custom ext match mismatch",
            index.record_name(record)
        );
    }

    // 大小写与带点前缀容错测试
    let dot_upper_filter = QueryFilter {
        file_type: FileType::All,
        custom_ext: Some(".JPG".to_string()),
        ..Default::default()
    };
    let compiled_dot_upper = CompiledRecordFilter::compile(&index, &dot_upper_filter);
    for (id, view) in index.iter() {
        let expected = view.name == "photo.jpg";
        assert_eq!(compiled_dot_upper.matches_view(&view), expected);
        let record = &index.records()[id.0];
        assert_eq!(
            compiled_dot_upper.matches_record(record, || Some(index.record_name(record))),
            expected
        );
    }
}

#[test]
fn test_compiled_filter_custom_ext_empty_fallback() {
    let index = create_test_index();
    for empty_or_dot in ["", "   ", ".", "...", "  .  "] {
        let query_filter = QueryFilter {
            file_type: FileType::Code,
            custom_ext: Some(empty_or_dot.to_string()),
            ..Default::default()
        };
        let compiled = CompiledRecordFilter::compile(&index, &query_filter);
        assert!(!compiled.has_custom_ext);

        for (id, view) in index.iter() {
            let expected = matches!(view.name, "main.rs" | "Makefile");
            assert_eq!(compiled.matches_view(&view), expected);
            let record = &index.records()[id.0];
            assert_eq!(
                compiled.matches_record(record, || Some(index.record_name(record))),
                expected
            );
        }
    }
}

#[test]
fn test_compiled_filter_image_matches_jpg_and_png() {
    let index = create_test_index();
    let query_filter = QueryFilter {
        file_type: FileType::Image,
        custom_ext: None,
        ..Default::default()
    };
    let compiled = CompiledRecordFilter::compile(&index, &query_filter);

    for (id, view) in index.iter() {
        let expected = matches!(view.name, "photo.jpg" | "icon.png");
        assert_eq!(
            compiled.matches_view(&view),
            expected,
            "view {:?} image match mismatch",
            view.name
        );
        let record = &index.records()[id.0];
        assert_eq!(
            compiled.matches_record(record, || Some(index.record_name(record))),
            expected,
            "record {:?} image match mismatch",
            index.record_name(record)
        );
    }
}

#[test]
fn test_compiled_filter_media_matches_mp4_and_mp3() {
    let index = create_test_index();
    let query_filter = QueryFilter {
        file_type: FileType::Media,
        custom_ext: None,
        ..Default::default()
    };
    let compiled = CompiledRecordFilter::compile(&index, &query_filter);

    for (id, view) in index.iter() {
        let expected = matches!(view.name, "clip.mp4" | "track.mp3");
        assert_eq!(
            compiled.matches_view(&view),
            expected,
            "view {:?} media match mismatch",
            view.name
        );
        let record = &index.records()[id.0];
        assert_eq!(
            compiled.matches_record(record, || Some(index.record_name(record))),
            expected,
            "record {:?} media match mismatch",
            index.record_name(record)
        );
    }
}

#[test]
fn test_compiled_filter_archive_matches_zip_and_tar() {
    let index = create_test_index();
    let query_filter = QueryFilter {
        file_type: FileType::Archive,
        custom_ext: None,
        ..Default::default()
    };
    let compiled = CompiledRecordFilter::compile(&index, &query_filter);

    for (id, view) in index.iter() {
        let expected = matches!(view.name, "bundle.zip" | "backup.tar");
        assert_eq!(
            compiled.matches_view(&view),
            expected,
            "view {:?} archive match mismatch",
            view.name
        );
        let record = &index.records()[id.0];
        assert_eq!(
            compiled.matches_record(record, || Some(index.record_name(record))),
            expected,
            "record {:?} archive match mismatch",
            index.record_name(record)
        );
    }
}

#[test]
fn test_compiled_filter_custom_ext_overrides_folder_filter() {
    let index = create_test_index();
    let query_filter = QueryFilter {
        file_type: FileType::Folder,
        custom_ext: Some("jpg".to_string()),
        ..Default::default()
    };
    let compiled = CompiledRecordFilter::compile(&index, &query_filter);

    for (id, view) in index.iter() {
        let expected = view.name == "photo.jpg";
        assert_eq!(
            compiled.matches_view(&view),
            expected,
            "view {:?} custom ext override folder mismatch",
            view.name
        );
        let record = &index.records()[id.0];
        assert_eq!(
            compiled.matches_record(record, || Some(index.record_name(record))),
            expected,
            "record {:?} custom ext override folder mismatch",
            index.record_name(record)
        );
    }
}

#[test]
fn test_empty_ext_id_when_slot_zero_is_not_empty_ext() {
    // 构造首个条目非空扩展名的紧凑索引，使得 slot 0 映射为 "txt" 而非空扩展名 ""
    let entries = vec![
        FileEntry {
            name: "Makefile".to_string(), // 名字虽然叫 Makefile，但扩展名为 txt
            path: "/workspace/Makefile.txt".to_string(),
            is_dir: false,
            size: 100,
            modified: 0,
            created_at: 0,
            extension: "txt".to_string(),
        },
        FileEntry {
            name: "Makefile".to_string(), // 真实的无后缀特殊代码文件
            path: "/workspace/Makefile".to_string(),
            is_dir: false,
            size: 200,
            modified: 0,
            created_at: 0,
            extension: "".to_string(),
        },
        FileEntry {
            name: "main.rs".to_string(),
            path: "/workspace/main.rs".to_string(),
            is_dir: false,
            size: 300,
            modified: 0,
            created_at: 0,
            extension: "rs".to_string(),
        },
    ];
    let index = CompactIndex::from_entries(entries).unwrap();

    // 验证 slot 0 确实是 "txt"，slot 1 是 ""
    assert_eq!(index.extension_id("txt"), Some(0));
    assert_eq!(index.extension_id(""), Some(1));

    let query_filter = QueryFilter {
        file_type: FileType::Code,
        custom_ext: None,
        ..Default::default()
    };
    let compiled = CompiledRecordFilter::compile(&index, &query_filter);

    // Record 0 (Makefile.txt): 扩展名为 txt，既不匹配 Code 掩码，也不是真正的空扩展名，不能因 slot == 0 误判为代码文件
    let record_txt = &index.records()[0];
    let view_txt = index.view(crate::compact_index::EntryId(0)).unwrap();
    assert!(!compiled.matches_view(&view_txt));
    assert!(!compiled.matches_record(record_txt, || Some("Makefile")));

    // Record 1 (Makefile): 真正的无扩展名工程文件，应正确匹配
    let record_makefile = &index.records()[1];
    let view_makefile = index.view(crate::compact_index::EntryId(1)).unwrap();
    assert!(compiled.matches_view(&view_makefile));
    assert!(compiled.matches_record(record_makefile, || Some("Makefile")));

    // Record 2 (main.rs): 扩展名为 rs，应正确匹配
    let record_rs = &index.records()[2];
    let view_rs = index.view(crate::compact_index::EntryId(2)).unwrap();
    assert!(compiled.matches_view(&view_rs));
    assert!(compiled.matches_record(record_rs, || Some("main.rs")));
}

#[test]
fn test_empty_ext_id_none_when_no_empty_extension_in_index() {
    let entries = vec![FileEntry {
        name: "Makefile".to_string(),
        path: "/workspace/Makefile.txt".to_string(),
        is_dir: false,
        size: 100,
        modified: 0,
        created_at: 0,
        extension: "txt".to_string(),
    }];
    let index = CompactIndex::from_entries(entries).unwrap();
    assert_eq!(index.extension_id(""), None);

    let query_filter = QueryFilter {
        file_type: FileType::Code,
        custom_ext: None,
        ..Default::default()
    };
    let compiled = CompiledRecordFilter::compile(&index, &query_filter);
    let record = &index.records()[0];
    assert!(!compiled.matches_record(record, || Some("Makefile")));
}

#[test]
fn test_compiled_filter_out_of_bounds_protection() {
    let index = create_test_index();
    let query_filter = QueryFilter {
        file_type: FileType::Document,
        custom_ext: None,
        ..Default::default()
    };
    let compiled = CompiledRecordFilter::compile(&index, &query_filter);

    let out_of_bounds_record = CompactRecord::from_raw_parts(false, 9999);
    assert!(
        !compiled.matches_record(&out_of_bounds_record, || None),
        "out of bounds slot must safely return false"
    );

    let max_record = CompactRecord::from_raw_parts(false, u32::MAX);
    assert!(
        !compiled.matches_record(&max_record, || None),
        "u32::MAX slot must safely return false"
    );
}

#[test]
fn test_parse_query_filter() {
    let (clean, filter) = parse_query_filter("lokii type:code");
    assert_eq!(clean, "lokii");
    assert_eq!(filter.file_type, FileType::Code);
    assert_eq!(filter.custom_ext, None);

    let (clean2, filter2) = parse_query_filter("type:doc report 2026");
    assert_eq!(clean2, "report 2026");
    assert_eq!(filter2.file_type, FileType::Document);

    let (clean3, filter3) = parse_query_filter("avatar ext:png");
    assert_eq!(clean3, "avatar");
    assert_eq!(filter3.custom_ext.as_deref(), Some("png"));

    let (clean4, filter4) = parse_query_filter("config .json");
    assert_eq!(clean4, "config");
    assert_eq!(filter4.custom_ext.as_deref(), Some("json"));

    // 隐藏文件不应被误判为扩展名
    let (clean5, filter5) = parse_query_filter(".gitignore");
    assert_eq!(clean5, ".gitignore");
    assert_eq!(filter5.custom_ext, None);

    let (clean_idea, filter_idea) = parse_query_filter(".idea");
    assert_eq!(clean_idea, ".idea");
    assert_eq!(filter_idea.custom_ext, None);

    let (clean_cargo, filter_cargo) = parse_query_filter(".cargo");
    assert_eq!(clean_cargo, ".cargo");
    assert_eq!(filter_cargo.custom_ext, None);

    let (clean_cache, filter_cache) = parse_query_filter(".cache");
    assert_eq!(clean_cache, ".cache");
    assert_eq!(filter_cache.custom_ext, None);

    // 边界守卫：.. 与 ... 不应被误识别为扩展名过滤
    let (clean_dots, filter_dots) = parse_query_filter("lokii ..");
    assert_eq!(clean_dots, "lokii ..");
    assert_eq!(filter_dots.custom_ext, None);
    assert_eq!(filter_dots.file_type, FileType::All);

    let (clean_dots3, filter_dots3) = parse_query_filter("lokii ...");
    assert_eq!(clean_dots3, "lokii ...");
    assert_eq!(filter_dots3.custom_ext, None);

    // 独立类型指令测试
    let (clean_type, filter_type) = parse_query_filter("type:code");
    assert_eq!(clean_type, "");
    assert_eq!(filter_type.file_type, FileType::Code);
    assert_eq!(filter_type.custom_ext, None);

    // 复合测试：空格与大小写容错
    let (clean6, filter6) = parse_query_filter("  APP  TYPE:IMG  ext:.PNG  ");
    assert_eq!(clean6, "APP");
    assert_eq!(filter6.file_type, FileType::Image);
    assert_eq!(filter6.custom_ext.as_deref(), Some("png"));
}

#[test]
fn test_parse_multi_file_type() {
    let (clean, filter) = parse_query_filter("main type:code,doc");
    assert_eq!(clean, "main");
    assert_eq!(filter.file_types, vec![FileType::Code, FileType::Document]);
}

#[test]
fn test_parse_multi_extension() {
    let (clean, filter) = parse_query_filter("test ext:rs,swift,ts");
    assert_eq!(clean, "test");
    assert_eq!(filter.custom_exts, vec!["rs", "swift", "ts"]);
}

#[test]
fn test_compiled_filter_multi_type_code_and_doc() {
    let index = create_test_index();
    let (clean, query_filter) = parse_query_filter("lokii type:code,doc");
    assert_eq!(clean, "lokii");
    let compiled = CompiledRecordFilter::compile(&index, &query_filter);

    assert!(!compiled.is_passthrough());
    assert!(!compiled.allow_dirs());
    assert!(!compiled.dirs_only());

    for (id, view) in index.iter() {
        let expected = matches!(view.name, "main.rs" | "Makefile" | "doc.pdf");
        assert_eq!(
            compiled.matches_view(&view),
            expected,
            "view {:?} multi-type match mismatch",
            view.name
        );
        let record = &index.records()[id.0];
        assert_eq!(
            compiled.matches_record(record, || Some(index.record_name(record))),
            expected,
            "record {:?} multi-type match mismatch",
            index.record_name(record)
        );
    }
}

#[test]
fn test_compiled_filter_multi_type_with_folder() {
    let index = create_test_index();
    let (clean, query_filter) = parse_query_filter("lokii type:folder,code");
    assert_eq!(clean, "lokii");
    let compiled = CompiledRecordFilter::compile(&index, &query_filter);

    assert!(!compiled.is_passthrough());
    assert!(compiled.allow_dirs());
    assert!(!compiled.dirs_only());

    for (id, view) in index.iter() {
        let expected = view.is_dir || matches!(view.name, "main.rs" | "Makefile");
        assert_eq!(
            compiled.matches_view(&view),
            expected,
            "view {:?} folder+code match mismatch",
            view.name
        );
        let record = &index.records()[id.0];
        assert_eq!(
            compiled.matches_record(record, || Some(index.record_name(record))),
            expected,
            "record {:?} folder+code match mismatch",
            index.record_name(record)
        );
    }
}

#[test]
fn test_compiled_filter_multi_extension() {
    let index = create_test_index();
    let (clean, query_filter) = parse_query_filter("test ext:rs,png");
    assert_eq!(clean, "test");
    let compiled = CompiledRecordFilter::compile(&index, &query_filter);

    assert!(!compiled.is_passthrough());
    assert!(compiled.has_custom_ext());

    for (id, view) in index.iter() {
        let expected = matches!(view.name, "main.rs" | "icon.png");
        assert_eq!(
            compiled.matches_view(&view),
            expected,
            "view {:?} multi-ext match mismatch",
            view.name
        );
        let record = &index.records()[id.0];
        assert_eq!(
            compiled.matches_record(record, || Some(index.record_name(record))),
            expected,
            "record {:?} multi-ext match mismatch",
            index.record_name(record)
        );
    }
}

#[test]
fn test_compiled_filter_empty_all_passthrough() {
    let index = create_test_index();
    let (clean, query_filter) = parse_query_filter("test type:all");
    assert_eq!(clean, "test");
    let compiled = CompiledRecordFilter::compile(&index, &query_filter);

    assert!(compiled.is_passthrough());
    for (id, view) in index.iter() {
        assert!(compiled.matches_view(&view));
        let record = &index.records()[id.0];
        assert!(compiled.matches_record(record, || Some(index.record_name(record))));
    }
}

#[test]
fn test_parse_size_filters() {
    let (c1, f1) = parse_query_filter("test size:>10m");
    assert_eq!(c1, "test");
    assert_eq!(f1.size_filter.min_bytes, Some(10_000_001));
    assert_eq!(f1.size_filter.max_bytes, None);

    let (c2, f2) = parse_query_filter("test size:<500k");
    assert_eq!(c2, "test");
    assert_eq!(f2.size_filter.min_bytes, None);
    assert_eq!(f2.size_filter.max_bytes, Some(499_999));

    let (c3, f3) = parse_query_filter("test size:1.5m..100m");
    assert_eq!(c3, "test");
    assert_eq!(f3.size_filter.min_bytes, Some(1_500_000));
    assert_eq!(f3.size_filter.max_bytes, Some(100_000_000));

    let (_, f_ge) = parse_query_filter("test size:>=10m size:<=500k");
    assert_eq!(f_ge.size_filter.min_bytes, Some(10_000_000));
    assert_eq!(f_ge.size_filter.max_bytes, Some(500_000));

    let (_, f_gt0) = parse_query_filter("test size:>0");
    assert_eq!(f_gt0.size_filter.min_bytes, Some(1));
    assert_eq!(f_gt0.size_filter.max_bytes, None);

    let (_, f_lt0) = parse_query_filter("test size:<0");
    assert_eq!(f_lt0.size_filter.min_bytes, Some(1));
    assert_eq!(f_lt0.size_filter.max_bytes, Some(0));
}

#[test]
fn test_compiled_filter_matches_size() {
    let store = crate::indexer::IndexStore::new();
    store.replace(vec![
        crate::indexer::FileEntry {
            name: "small.txt".to_string(),
            path: "/small.txt".to_string(),
            is_dir: false,
            size: 1_000,
            modified: 0,
            created_at: 0,
            extension: "txt".to_string(),
        },
        crate::indexer::FileEntry {
            name: "large.txt".to_string(),
            path: "/large.txt".to_string(),
            is_dir: false,
            size: 20_000_000,
            modified: 0,
            created_at: 0,
            extension: "txt".to_string(),
        },
        crate::indexer::FileEntry {
            name: "folder".to_string(),
            path: "/folder".to_string(),
            is_dir: true,
            size: 0,
            modified: 0,
            created_at: 0,
            extension: "".to_string(),
        },
    ]);

    let (results, _) =
        crate::search::dispatch(&store, "txt size:>10m", crate::search::SearchMode::Auto, 10);
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].entry.name, "large.txt");

    // 目录不匹配大小过滤
    let (results_dir, _) =
        crate::search::dispatch(&store, "folder size:>0", crate::search::SearchMode::Auto, 10);
    assert!(results_dir.is_empty());
}

#[test]
fn test_parse_size_filters_compound_and_inverted() {
    // 多条件收敛交集（严格不等号）
    let (clean1, f1) = parse_query_filter("test size:>10m size:<50m");
    assert_eq!(clean1, "test");
    assert_eq!(f1.size_filter.min_bytes, Some(10_000_001));
    assert_eq!(f1.size_filter.max_bytes, Some(49_999_999));

    // 倒置区间
    let (clean2, f2) = parse_query_filter("test size:>100m size:<10m");
    assert_eq!(clean2, "test");
    assert_eq!(f2.size_filter.min_bytes, Some(100_000_001));
    assert_eq!(f2.size_filter.max_bytes, Some(9_999_999));

    // 单点等值
    let (clean3, f3) = parse_query_filter("report size:10m");
    assert_eq!(clean3, "report");
    assert_eq!(f3.size_filter.min_bytes, Some(10_000_000));
    assert_eq!(f3.size_filter.max_bytes, Some(10_000_000));

    // 开区间语法
    let (clean4, f4) = parse_query_filter("data size:10m..");
    assert_eq!(clean4, "data");
    assert_eq!(f4.size_filter.min_bytes, Some(10_000_000));
    assert_eq!(f4.size_filter.max_bytes, None);

    let (clean5, f5) = parse_query_filter("data size:..50m");
    assert_eq!(clean5, "data");
    assert_eq!(f5.size_filter.min_bytes, None);
    assert_eq!(f5.size_filter.max_bytes, Some(50_000_000));

    // 大小写与复合单位
    let (clean6, f6) = parse_query_filter("doc size:>1.5M size:<2GB");
    assert_eq!(clean6, "doc");
    assert_eq!(f6.size_filter.min_bytes, Some(1_500_001));
    assert_eq!(f6.size_filter.max_bytes, Some(1_999_999_999));

    // 无效大小语法回退为检索词
    let (clean7, f7) = parse_query_filter("doc size:unknown");
    assert_eq!(clean7, "doc size:unknown");
    assert_eq!(f7.size_filter, SizeFilter::default());
}

#[test]
fn test_compiled_filter_inverted_size_matches_zero_records() {
    let store = crate::indexer::IndexStore::new();
    store.replace(vec![
        crate::indexer::FileEntry {
            name: "file.txt".to_string(),
            path: "/file.txt".to_string(),
            is_dir: false,
            size: 20_000_000,
            modified: 0,
            created_at: 0,
            extension: "txt".to_string(),
        },
    ]);

    let (results, _) = crate::search::dispatch(
        &store,
        "file size:>100m size:<10m",
        crate::search::SearchMode::Auto,
        10,
    );
    assert!(results.is_empty(), "inverted size range must yield zero hits");
}

#[test]
fn test_compiled_filter_combined_type_and_size() {
    let store = crate::indexer::IndexStore::new();
    store.replace(vec![
        crate::indexer::FileEntry {
            name: "small.rs".to_string(),
            path: "/small.rs".to_string(),
            is_dir: false,
            size: 1_000,
            modified: 0,
            created_at: 0,
            extension: "rs".to_string(),
        },
        crate::indexer::FileEntry {
            name: "large.rs".to_string(),
            path: "/large.rs".to_string(),
            is_dir: false,
            size: 20_000_000,
            modified: 0,
            created_at: 0,
            extension: "rs".to_string(),
        },
        crate::indexer::FileEntry {
            name: "large.txt".to_string(),
            path: "/large.txt".to_string(),
            is_dir: false,
            size: 20_000_000,
            modified: 0,
            created_at: 0,
            extension: "txt".to_string(),
        },
    ]);

    let (results, _) = crate::search::dispatch(
        &store,
        "large type:code size:>10m",
        crate::search::SearchMode::Auto,
        10,
    );
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].entry.name, "large.rs");
}

#[test]
fn test_is_dotfile_query_rules() {
    // 典型点文件与配置项应当识别为 dotfile 而非扩展名
    assert!(is_dotfile_query(".env"));
    assert!(is_dotfile_query(".env.local"));
    assert!(is_dotfile_query(".gitignore"));
    assert!(is_dotfile_query(".dockerignore"));
    assert!(is_dotfile_query(".npmignore"));
    assert!(is_dotfile_query(".zshrc"));
    assert!(is_dotfile_query(".bashrc"));
    assert!(is_dotfile_query(".npmrc"));
    assert!(is_dotfile_query(".vimrc"));
    assert!(is_dotfile_query(".editorconfig"));
    assert!(is_dotfile_query(".clang-format"));
    assert!(is_dotfile_query(".bash_profile"));
    assert!(is_dotfile_query(".ds_store"));
    assert!(is_dotfile_query(".git"));
    assert!(is_dotfile_query(".idea"));
    assert!(is_dotfile_query(".vscode"));

    // 点文件家族常见前缀（键入过程与派生词元）亦应当识别为 dotfile
    assert!(is_dotfile_query(".giti"));
    assert!(is_dotfile_query(".gitig"));
    assert!(is_dotfile_query(".gitign"));
    assert!(is_dotfile_query(".docker"));
    assert!(is_dotfile_query(".zsh"));
    assert!(is_dotfile_query(".bash"));
    assert!(is_dotfile_query(".npm"));
    assert!(is_dotfile_query(".cargo"));

    // 普通扩展名与裸点号不应误判为 dotfile
    assert!(!is_dotfile_query(".rs"));
    assert!(!is_dotfile_query(".pdf"));
    assert!(!is_dotfile_query(".png"));
    assert!(!is_dotfile_query(".swift"));
    assert!(!is_dotfile_query(".c"));
    assert!(!is_dotfile_query(".rc"));
    assert!(!is_dotfile_query("."));
    assert!(!is_dotfile_query(""));
}

#[test]
fn test_parse_query_filter_dotfiles_and_explicit_type_all() {
    let (clean, filter) = parse_query_filter(".env");
    assert_eq!(clean, ".env");
    assert!(filter.custom_exts.is_empty());
    assert!(!filter.has_explicit_type_all);

    let (clean2, filter2) = parse_query_filter(".gitignore");
    assert_eq!(clean2, ".gitignore");
    assert!(filter2.custom_exts.is_empty());

    // 点文件前缀在单词元输入下保留为检索词，不被误吞为扩展名
    let (clean_giti, filter_giti) = parse_query_filter(".giti");
    assert_eq!(clean_giti, ".giti");
    assert!(filter_giti.custom_exts.is_empty());

    // 单词元纯扩展名格式保留在 clean 中由底层索引做扩展名匹配或子串回退
    let (clean_rs, filter_rs) = parse_query_filter(".rs");
    assert_eq!(clean_rs, ".rs");
    assert!(filter_rs.custom_exts.is_empty());

    // 多词元输入下，后置独立扩展名正常识别为过滤条件
    let (clean_multi, filter_multi) = parse_query_filter("main .rs");
    assert_eq!(clean_multi, "main");
    assert_eq!(filter_multi.custom_ext.as_deref(), Some("rs"));

    let (clean3, filter3) = parse_query_filter("type:all");
    assert_eq!(clean3, "");
    assert!(filter3.has_explicit_type_all);

    let (clean4, filter4) = parse_query_filter("type:all foo");
    assert_eq!(clean4, "foo");
    assert!(filter4.has_explicit_type_all);
}

#[test]
fn test_compiled_filter_folder_with_size_unlocks_deadlock() {
    let store = crate::indexer::IndexStore::new();
    store.replace(vec![
        crate::indexer::FileEntry {
            name: "dir_small".to_string(),
            path: "/dir_small".to_string(),
            is_dir: true,
            size: 64,
            modified: 0,
            created_at: 0,
            extension: "".to_string(),
        },
        crate::indexer::FileEntry {
            name: "dir_large".to_string(),
            path: "/dir_large".to_string(),
            is_dir: true,
            size: 20_000_000,
            modified: 0,
            created_at: 0,
            extension: "".to_string(),
        },
        crate::indexer::FileEntry {
            name: "file_small.txt".to_string(),
            path: "/file_small.txt".to_string(),
            is_dir: false,
            size: 64,
            modified: 0,
            created_at: 0,
            extension: "txt".to_string(),
        },
    ]);

    // 纯文件夹检索 + 大小约束：目录参与大小比较，普通文件被拒绝，解除历史恒空死锁
    let (results, _) = crate::search::dispatch(
        &store,
        "type:folder size:<10m",
        crate::search::SearchMode::Auto,
        10,
    );
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].entry.name, "dir_small");

    // 仅匹配超大目录
    let (results_large, _) = crate::search::dispatch(
        &store,
        "type:folder size:>10m",
        crate::search::SearchMode::Auto,
        10,
    );
    assert_eq!(results_large.len(), 1);
    assert_eq!(results_large[0].entry.name, "dir_large");
}

#[test]
fn test_root_dotfiles_matched_by_custom_ext() {
    let store = crate::indexer::IndexStore::new();
    store.replace(vec![
        crate::indexer::FileEntry {
            name: ".gitignore".to_string(),
            path: "/project/.gitignore".to_string(),
            is_dir: false,
            size: 100,
            modified: 0,
            created_at: 0,
            extension: "".to_string(),
        },
        crate::indexer::FileEntry {
            name: "test.gitignore".to_string(),
            path: "/project/test.gitignore".to_string(),
            is_dir: false,
            size: 200,
            modified: 0,
            created_at: 0,
            extension: "gitignore".to_string(),
        },
        crate::indexer::FileEntry {
            name: ".zshrc".to_string(),
            path: "/Users/me/.zshrc".to_string(),
            is_dir: false,
            size: 300,
            modified: 0,
            created_at: 0,
            extension: "".to_string(),
        },
    ]);

    let (results_git, _) = crate::search::dispatch(
        &store,
        "ext:gitignore",
        crate::search::SearchMode::Auto,
        10,
    );
    let names_git: Vec<_> = results_git.iter().map(|r| r.entry.name.as_str()).collect();
    assert!(names_git.contains(&".gitignore"));
    assert!(names_git.contains(&"test.gitignore"));

    let (results_zsh, _) = crate::search::dispatch(
        &store,
        "ext:zshrc",
        crate::search::SearchMode::Auto,
        10,
    );
    assert_eq!(results_zsh.len(), 1);
    assert_eq!(results_zsh[0].entry.name, ".zshrc");
}

#[test]
fn test_type_code_matches_engineering_dotfiles() {
    let store = crate::indexer::IndexStore::new();
    store.replace(vec![
        crate::indexer::FileEntry {
            name: ".gitignore".to_string(),
            path: "/project/.gitignore".to_string(),
            is_dir: false,
            size: 100,
            modified: 0,
            created_at: 0,
            extension: "".to_string(),
        },
        crate::indexer::FileEntry {
            name: ".editorconfig".to_string(),
            path: "/project/.editorconfig".to_string(),
            is_dir: false,
            size: 150,
            modified: 0,
            created_at: 0,
            extension: "".to_string(),
        },
        crate::indexer::FileEntry {
            name: ".Trash".to_string(),
            path: "/Users/me/.Trash".to_string(),
            is_dir: true,
            size: 0,
            modified: 0,
            created_at: 0,
            extension: "".to_string(),
        },
        crate::indexer::FileEntry {
            name: "normal.txt".to_string(),
            path: "/project/normal.txt".to_string(),
            is_dir: false,
            size: 500,
            modified: 0,
            created_at: 0,
            extension: "txt".to_string(),
        },
        crate::indexer::FileEntry {
            name: ".localized".to_string(),
            path: "/Users/me/.localized".to_string(),
            is_dir: false,
            size: 0,
            modified: 0,
            created_at: 0,
            extension: "".to_string(),
        },
        crate::indexer::FileEntry {
            name: ".DS_Store".to_string(),
            path: "/project/.DS_Store".to_string(),
            is_dir: false,
            size: 6148,
            modified: 0,
            created_at: 0,
            extension: "".to_string(),
        },
        crate::indexer::FileEntry {
            name: ".zsh_history".to_string(),
            path: "/Users/me/.zsh_history".to_string(),
            is_dir: false,
            size: 1024,
            modified: 0,
            created_at: 0,
            extension: "".to_string(),
        },
        crate::indexer::FileEntry {
            name: "Makefile".to_string(),
            path: "/project/Makefile".to_string(),
            is_dir: false,
            size: 1000,
            modified: 0,
            created_at: 0,
            extension: "".to_string(),
        },
    ]);

    let (results, _) = crate::search::dispatch(
        &store,
        "type:code",
        crate::search::SearchMode::Auto,
        10,
    );
    let names: Vec<_> = results.iter().map(|r| r.entry.name.as_str()).collect();
    assert!(names.contains(&".gitignore"));
    assert!(names.contains(&".editorconfig"));
    assert!(names.contains(&"Makefile"));
    assert!(!names.contains(&".Trash"));
    assert!(!names.contains(&".localized"));
    assert!(!names.contains(&".DS_Store"));
    assert!(!names.contains(&".zsh_history"));
    assert!(!names.contains(&"normal.txt"));
}

#[test]
fn test_tokenize_query_quotes_escapes_and_negations() {
    let tokens = tokenize_query(
        r#""hello world" John's \"lit\" \!bang foo\|bar "" !"" ! !test !.pdf !.gitignore !".pdf" !node_modules/ !src/test !"my dir/""#,
    );
    let summary: Vec<(&str, bool, bool)> = tokens
        .iter()
        .map(|t| (t.text.as_str(), t.quoted, t.negated))
        .collect();
    assert_eq!(
        summary,
        vec![
            ("hello world", true, false),
            ("John's", false, false),
            ("\"lit\"", false, false),
            ("!bang", false, false),
            ("foo|bar", false, false),
            ("test", false, true),
            (".pdf", false, true),
            (".gitignore", false, true),
            (".pdf", true, true),
            ("node_modules/", false, true),
            ("src/test", false, true),
            ("my dir/", true, true),
        ]
    );

    // Unclosed quote falls back to literal '"'
    let unclosed = tokenize_query(r#""hello world"#);
    assert_eq!(unclosed.len(), 2);
    assert_eq!(unclosed[0].text, "\"hello");
    assert!(!unclosed[0].quoted);
    assert_eq!(unclosed[1].text, "world");

    // regex: payload preserves backslash escapes verbatim
    let regex_tokens = tokenize_query(r"regex:^main\.\d+\|\D+ !tmp");
    assert_eq!(regex_tokens[0].text, r"regex:^main\.\d+\|\D+");
    assert!(!regex_tokens[0].quoted);
    assert!(!regex_tokens[0].negated);
    assert_eq!(regex_tokens[1].text, "tmp");
    assert!(regex_tokens[1].negated);

    // Negation classification inside parse_query_filter
    let (clean, qf) = parse_query_filter(
        r#"main !.pdf !.gitignore !".pdf" !node_modules/ !src/test !"my dir/" !draft"#,
    );
    assert_eq!(clean, "main");
    assert_eq!(qf.exclude_exts, vec!["pdf"]);
    assert_eq!(qf.exclude_paths, vec!["node_modules", "src/test", "my dir"]);
    assert_eq!(qf.exclude_terms, vec![".gitignore", ".pdf", "draft"]);
}

#[test]
fn test_compiled_filter_negative_masks_and_passthrough() {
    let index = CompactIndex::from_entries(vec![
        FileEntry {
            name: "keep.rs".to_string(),
            path: "/proj/src/keep.rs".to_string(),
            is_dir: false,
            size: 100,
            modified: 0,
            created_at: 0,
            extension: "rs".to_string(),
        },
        FileEntry {
            name: "skip_test.rs".to_string(),
            path: "/proj/src/skip_test.rs".to_string(),
            is_dir: false,
            size: 100,
            modified: 0,
            created_at: 0,
            extension: "rs".to_string(),
        },
        FileEntry {
            name: "index.js".to_string(),
            path: "/proj/node_modules/pkg/index.js".to_string(),
            is_dir: false,
            size: 100,
            modified: 0,
            created_at: 0,
            extension: "js".to_string(),
        },
        FileEntry {
            name: "report.pdf".to_string(),
            path: "/proj/docs/report.pdf".to_string(),
            is_dir: false,
            size: 100,
            modified: 0,
            created_at: 0,
            extension: "pdf".to_string(),
        },
    ])
    .unwrap();

    let (_clean, neg_only) = parse_query_filter("!test !node_modules/ !.pdf");
    let compiled = CompiledRecordFilter::compile(&index, &neg_only);
    assert!(!compiled.is_passthrough());
    assert!(compiled.has_negative_filter());
    assert!(!compiled.has_positive_filter());

    let records = index.records();
    assert!(compiled.matches_record_in(&index, &records[0], Some("keep.rs")));
    assert!(!compiled.matches_record_in(&index, &records[1], Some("skip_test.rs")));
    assert!(!compiled.matches_record_in(&index, &records[2], Some("index.js")));
    assert!(!compiled.matches_record_in(&index, &records[3], Some("report.pdf")));
}

#[test]
fn test_path_matches_excluded_subpath_multibyte_utf8_no_panic() {
    // Multi-byte UTF-8 partial component miss must step by full char UTF-8 byte length, not +1.
    assert!(!path_matches_excluded_subpath("/a中文/file.txt", "中文"));
    assert!(!path_matches_excluded_subpath("/prefix中文suffix/file.txt", "中文"));
    assert!(!path_matches_excluded_subpath("/a中文", "中文"));
    assert!(!path_matches_excluded_subpath("/ba/中文/file.txt", "a/中文"));
    assert!(!path_matches_excluded_subpath("/a/中文suffix/file.txt", "a/中文"));

    // Partial component miss followed by a real component match later in the path.
    assert!(path_matches_excluded_subpath("/a中文/中文/file.txt", "中文"));
    assert!(path_matches_excluded_subpath("/ba/中文/a/中文/file.txt", "a/中文"));

    // Exact multi-byte UTF-8 path component hits.
    assert!(path_matches_excluded_subpath("/a/中文/file.txt", "中文"));
    assert!(path_matches_excluded_subpath("/a/中文/file.txt", "a/中文"));
    assert!(path_matches_excluded_subpath("/中文/file.txt", "/中文"));
}

#[test]
fn test_excluded_slash_path_self_and_root_child_matching() {
    // Direct unit coverage for trailing-slash parent normalization in CompactIndex.
    assert!(full_path_matches_excluded_subpath("/proj/src/", "test", "src/test"));
    assert!(full_path_matches_excluded_subpath("src/", "test", "src/test"));
    assert!(full_path_matches_excluded_subpath("/proj/src/", "test", "/proj/src/test"));
    assert!(full_path_matches_excluded_subpath("/", "test", "/test"));
    assert!(!full_path_matches_excluded_subpath("/proj/other/", "test", "src/test"));
    assert!(!full_path_matches_excluded_subpath("/proj/subsrc/", "test", "src/test"));
    assert!(!full_path_matches_excluded_subpath("/proj/src/", "test", "/test"));
    assert!(!full_path_matches_excluded_subpath("", "test", "/test"));

    let index = CompactIndex::from_entries(vec![
        FileEntry {
            name: "test".to_string(),
            path: "/proj/src/test".to_string(),
            is_dir: false,
            size: 100,
            modified: 0,
            created_at: 0,
            extension: "".to_string(),
        },
        FileEntry {
            name: "test".to_string(),
            path: "/proj/src/test".to_string(),
            is_dir: true,
            size: 0,
            modified: 0,
            created_at: 0,
            extension: "".to_string(),
        },
        FileEntry {
            name: "sub.rs".to_string(),
            path: "/proj/src/test/sub.rs".to_string(),
            is_dir: false,
            size: 100,
            modified: 0,
            created_at: 0,
            extension: "rs".to_string(),
        },
        FileEntry {
            name: "test".to_string(),
            path: "/proj/other/test".to_string(),
            is_dir: false,
            size: 100,
            modified: 0,
            created_at: 0,
            extension: "".to_string(),
        },
        FileEntry {
            name: "test".to_string(),
            path: "/proj/subsrc/test".to_string(),
            is_dir: false,
            size: 100,
            modified: 0,
            created_at: 0,
            extension: "".to_string(),
        },
        FileEntry {
            name: "test".to_string(),
            path: "/test".to_string(),
            is_dir: true,
            size: 0,
            modified: 0,
            created_at: 0,
            extension: "".to_string(),
        },
        FileEntry {
            name: "sub.rs".to_string(),
            path: "/test/sub.rs".to_string(),
            is_dir: false,
            size: 100,
            modified: 0,
            created_at: 0,
            extension: "rs".to_string(),
        },
        // raw_path records (name differs from path suffix)
        FileEntry {
            name: "alias_src".to_string(),
            path: "/proj/src/test".to_string(),
            is_dir: false,
            size: 100,
            modified: 0,
            created_at: 0,
            extension: "".to_string(),
        },
        FileEntry {
            name: "alias_root".to_string(),
            path: "/test".to_string(),
            is_dir: false,
            size: 100,
            modified: 0,
            created_at: 0,
            extension: "".to_string(),
        },
        FileEntry {
            name: "alias_test".to_string(),
            path: "/actual/item".to_string(),
            is_dir: false,
            size: 100,
            modified: 0,
            created_at: 0,
            extension: "".to_string(),
        },
    ])
    .unwrap();

    let records = index.records();

    // 1. Relative multi-segment exclusion !src/test
    let (_c1, f_rel) = parse_query_filter("!src/test");
    let c_rel = CompiledRecordFilter::compile(&index, &f_rel);
    assert!(!c_rel.matches_record_in(&index, &records[0], Some("test")));
    assert!(!c_rel.matches_record_in(&index, &records[1], Some("test")));
    assert!(!c_rel.matches_record_in(&index, &records[2], Some("sub.rs")));
    assert!(c_rel.matches_record_in(&index, &records[3], Some("test")));
    assert!(c_rel.matches_record_in(&index, &records[4], Some("test")));
    assert!(c_rel.matches_record_in(&index, &records[5], Some("test")));
    assert!(c_rel.matches_record_in(&index, &records[6], Some("sub.rs")));
    assert!(!c_rel.matches_record_in(&index, &records[7], Some("alias_src")));
    assert!(c_rel.matches_record_in(&index, &records[8], Some("alias_root")));
    assert!(c_rel.matches_record_in(&index, &records[9], Some("alias_test")));

    for (i, record) in records.iter().enumerate() {
        let view = index.view(crate::compact_index::EntryId(i)).unwrap();
        assert_eq!(
            c_rel.matches_view(&view),
            c_rel.matches_record_in(&index, record, None),
            "matches_view vs matches_record_in mismatch at index {i} for !src/test"
        );
    }

    // 1b. Term exclusion !test also excludes raw_path record whose entry name contains "test"
    let (_c_term, f_term) = parse_query_filter("!test");
    let c_term = CompiledRecordFilter::compile(&index, &f_term);
    assert!(!c_term.matches_record_in(&index, &records[9], Some("alias_test")));
    let view9 = index.view(crate::compact_index::EntryId(9)).unwrap();
    assert!(!c_term.matches_view(&view9));

    // 2. Absolute multi-segment exclusion !/proj/src/test
    let (_c2, f_abs) = parse_query_filter("!/proj/src/test");
    let c_abs = CompiledRecordFilter::compile(&index, &f_abs);
    assert!(!c_abs.matches_record_in(&index, &records[0], Some("test")));
    assert!(!c_abs.matches_record_in(&index, &records[1], Some("test")));
    assert!(!c_abs.matches_record_in(&index, &records[2], Some("sub.rs")));
    assert!(c_abs.matches_record_in(&index, &records[3], Some("test")));
    assert!(c_abs.matches_record_in(&index, &records[5], Some("test")));
    assert!(!c_abs.matches_record_in(&index, &records[7], Some("alias_src")));

    // 3. Root child exclusion !/test
    let (_c3, f_root) = parse_query_filter("!/test");
    let c_root = CompiledRecordFilter::compile(&index, &f_root);
    assert!(c_root.matches_record_in(&index, &records[0], Some("test")));
    assert!(c_root.matches_record_in(&index, &records[1], Some("test")));
    assert!(c_root.matches_record_in(&index, &records[2], Some("sub.rs")));
    assert!(c_root.matches_record_in(&index, &records[3], Some("test")));
    assert!(!c_root.matches_record_in(&index, &records[5], Some("test")));
    assert!(!c_root.matches_record_in(&index, &records[6], Some("sub.rs")));
    assert!(c_root.matches_record_in(&index, &records[7], Some("alias_src")));
    assert!(!c_root.matches_record_in(&index, &records[8], Some("alias_root")));
}

#[test]
fn test_tokenize_query_pasted_paths_and_regex_protection() {
    let quoted_abs = tokenize_query(r#""/Users/alice/My Docs/spec.md""#);
    assert_eq!(quoted_abs.len(), 1);
    assert!(!quoted_abs[0].quoted);
    assert_eq!(quoted_abs[0].text, "/Users/alice/My Docs/spec.md");

    let single_quoted_uri = tokenize_query("'file:///Users/alice/My%20Docs/spec.md'");
    assert_eq!(single_quoted_uri.len(), 1);
    assert!(!single_quoted_uri[0].quoted);
    assert_eq!(single_quoted_uri[0].text, "/Users/alice/My Docs/spec.md");

    let shell_escaped = tokenize_query(r"/Users/alice/My\ Docs/a\ \(1\)\&b\'c.txt");
    assert_eq!(shell_escaped.len(), 1);
    assert_eq!(shell_escaped[0].text, "/Users/alice/My Docs/a (1)&b'c.txt");

    // 非路径引号词元与引号正则保持原样
    let literal_slash = tokenize_query(r#""foo/bar""#);
    assert_eq!(literal_slash.len(), 1);
    assert!(literal_slash[0].quoted);
    assert_eq!(literal_slash[0].text, "foo/bar");

    let quoted_regex = tokenize_query(r#""/a\s+b/""#);
    assert_eq!(quoted_regex.len(), 1);
    assert!(quoted_regex[0].quoted);
    assert_eq!(quoted_regex[0].text, r"/a\s+b/");

    let inline_regex = tokenize_query(r"/^foo\s+bar/");
    assert_eq!(inline_regex.len(), 1);
    assert_eq!(inline_regex[0].text, r"/^foo\s+bar/");

    // Windows 路径不再做特殊处理，按普通字面量保留
    let win = tokenize_query(r"C:\(1)\foo.txt");
    assert_eq!(win.len(), 1);
    assert!(!win[0].was_sanitized_pasted_path);

    assert!(quoted_abs[0].was_sanitized_pasted_path);
    assert!(single_quoted_uri[0].was_sanitized_pasted_path);
    assert!(shell_escaped[0].was_sanitized_pasted_path);
    assert!(!literal_slash[0].was_sanitized_pasted_path);
    assert!(!quoted_regex[0].was_sanitized_pasted_path);
    assert!(!inline_regex[0].was_sanitized_pasted_path);
}

#[test]
fn test_sanitize_path_fragment_and_input_variants() {
    assert_eq!(
        sanitize_path_fragment(r#"  "file:///Users/a/My%20Doc/spec.md"  "#),
        "/Users/a/My Doc/spec.md"
    );
    assert_eq!(
        sanitize_path_fragment("FILE://LOCALHOST/Users/a/My%20Doc/spec.md"),
        "/Users/a/My Doc/spec.md"
    );
    assert_eq!(
        sanitize_path_fragment("file:///Users/a/%ZZ/trunc%/%FF/spec.md"),
        "/Users/a/%ZZ/trunc%/%FF/spec.md"
    );
    assert_eq!(sanitize_path_fragment(r#""100% done""#), r#""100% done""#);
    assert_eq!(sanitize_path_fragment(r#""foo/bar""#), r#""foo/bar""#);

    assert_eq!(
        sanitize_path_input(r#""/Users/alice/My Docs/spec.md""#),
        "/Users/alice/My Docs/spec.md"
    );
    assert_eq!(sanitize_path_input(r#""100% done""#), r#""100% done""#);
    assert_eq!(sanitize_path_input("regex:^main_\\d+"), "regex:^main_\\d+");
}

#[test]
fn test_strict_size_inequalities_and_long_inferred_extensions() {
    let store = crate::indexer::IndexStore::new();
    let make = |name: &str, path: &str, size: u64, ext: &str| FileEntry {
        name: name.to_string(),
        path: path.to_string(),
        is_dir: false,
        size,
        modified: 0,
        created_at: 0,
        extension: ext.to_string(),
    };
    store.replace(vec![
        make("empty.txt", "/empty.txt", 0, "txt"),
        make("one.txt", "/one.txt", 1, "txt"),
        make("exact100.txt", "/exact100.txt", 100, "txt"),
        make("notes.markdown", "/notes.markdown", 50, "markdown"),
        make("notes.md", "/notes.md", 50, "md"),
        make("budget.numbers", "/budget.numbers", 50, "numbers"),
        make("Demo.xcodeproj", "/Demo.xcodeproj", 50, "xcodeproj"),
        make(".hidden_notes.md", "/.hidden_notes.md", 50, "md"),
    ]);

    // 严格大于 0：排除 0 字节空文件
    let (gt0, _) = crate::search::dispatch(&store, ".txt size:>0", crate::search::SearchMode::Auto, 10);
    let gt0_names: Vec<_> = gt0.iter().map(|r| r.entry.name.as_str()).collect();
    assert!(!gt0_names.contains(&"empty.txt"));
    assert!(gt0_names.contains(&"one.txt"));
    assert!(gt0_names.contains(&"exact100.txt"));

    // 严格小于 100：排除恰好 100 字节文件；<=100 则包含
    let (lt100, _) = crate::search::dispatch(&store, ".txt size:<100", crate::search::SearchMode::Auto, 10);
    let lt100_names: Vec<_> = lt100.iter().map(|r| r.entry.name.as_str()).collect();
    assert!(lt100_names.contains(&"empty.txt"));
    assert!(lt100_names.contains(&"one.txt"));
    assert!(!lt100_names.contains(&"exact100.txt"));

    let (le100, _) = crate::search::dispatch(&store, ".txt size:<=100", crate::search::SearchMode::Auto, 10);
    assert!(le100.iter().any(|r| r.entry.name == "exact100.txt"));

    // size:<0 返回空结果
    let (lt0, _) = crate::search::dispatch(&store, ".txt size:<0", crate::search::SearchMode::Auto, 10);
    assert!(lt0.is_empty());

    // 多词长扩展名推断（.markdown / .numbers / .xcodeproj）
    let (md_res, _) = crate::search::dispatch(&store, "notes .markdown", crate::search::SearchMode::Auto, 10);
    assert_eq!(md_res.iter().map(|r| r.entry.name.as_str()).collect::<Vec<_>>(), vec!["notes.markdown"]);

    let (num_res, _) = crate::search::dispatch(&store, "budget .numbers", crate::search::SearchMode::Auto, 10);
    assert_eq!(num_res.iter().map(|r| r.entry.name.as_str()).collect::<Vec<_>>(), vec!["budget.numbers"]);

    let (xc_res, _) = crate::search::dispatch(&store, "demo .xcodeproj", crate::search::SearchMode::Auto, 10);
    assert_eq!(xc_res.iter().map(|r| r.entry.name.as_str()).collect::<Vec<_>>(), vec!["Demo.xcodeproj"]);

    // 否定长扩展名 !.markdown 精准排除扩展名；而索引中不存在扩展名 .hidden 时自动回退排除点文件名
    let (no_md, _) = crate::search::dispatch(&store, "notes !.markdown", crate::search::SearchMode::Auto, 10);
    assert!(!no_md.iter().any(|r| r.entry.name == "notes.markdown"));
    assert!(no_md.iter().any(|r| r.entry.name == "notes.md"));

    let (no_hidden, _) = crate::search::dispatch(&store, "notes !.hidden", crate::search::SearchMode::Auto, 10);
    assert!(!no_hidden.iter().any(|r| r.entry.name == ".hidden_notes.md"));
    assert!(no_hidden.iter().any(|r| r.entry.name == "notes.md"));
}

#[test]
fn test_modified_time_filter_parsing_and_matching() {
    let now_secs: u64 = 1_750_000_000;

    let less_7d = parse_query_structured_at("mtime:<7d", now_secs);
    assert_eq!(
        less_7d.filter.modified_filter,
        ModifiedFilter {
            min_secs: Some(now_secs - 7 * 86_400),
            max_secs: None,
        }
    );
    assert!(less_7d.clean_query.is_empty());

    let le_24h = parse_query_structured_at("mtime:<=24h", now_secs);
    assert_eq!(
        le_24h.filter.modified_filter,
        ModifiedFilter {
            min_secs: Some(now_secs - 24 * 3_600),
            max_secs: None,
        }
    );

    let ge_2w = parse_query_structured_at("mtime:>=2w", now_secs);
    assert_eq!(
        ge_2w.filter.modified_filter,
        ModifiedFilter {
            min_secs: None,
            max_secs: Some(now_secs - 14 * 86_400),
        }
    );

    let gt_6m = parse_query_structured_at("mtime:>6m", now_secs);
    assert_eq!(
        gt_6m.filter.modified_filter,
        ModifiedFilter {
            min_secs: None,
            max_secs: Some(now_secs - 6 * 30 * 86_400),
        }
    );

    let gt_1y = parse_query_structured_at("modified:>1y", now_secs);
    assert_eq!(
        gt_1y.filter.modified_filter,
        ModifiedFilter {
            min_secs: None,
            max_secs: Some(now_secs - 365 * 86_400),
        }
    );

    // 无比较符时默认语义为「最近 N 单位内」
    let bare_30d = parse_query_structured_at("mtime:30d", now_secs);
    assert_eq!(
        bare_30d.filter.modified_filter,
        ModifiedFilter {
            min_secs: Some(now_secs - 30 * 86_400),
            max_secs: None,
        }
    );

    // today / yesterday 日界无缝衔接
    let today = parse_modified_token("today", now_secs).unwrap();
    let yesterday = parse_modified_token("yesterday", now_secs).unwrap();
    assert_eq!(yesterday.max_secs.unwrap() + 1, today.min_secs.unwrap());
    assert!(today.min_secs.unwrap() <= now_secs);
    assert!(today.max_secs.unwrap() >= now_secs);

    // 日历单日与日期区间
    let single_day = parse_modified_token("2025-01-15", now_secs).unwrap();
    assert!(single_day.max_secs.unwrap() > single_day.min_secs.unwrap());
    let after_day = parse_modified_token(">2025-06-01", now_secs).unwrap();
    assert!(after_day.min_secs.is_some() && after_day.max_secs.is_none());
    let range = parse_modified_token("2025-01-01..2025-03-31", now_secs).unwrap();
    assert!(range.min_secs.unwrap() < range.max_secs.unwrap());
    let open_left = parse_modified_token("..2024-12-31", now_secs).unwrap();
    assert!(open_left.min_secs.is_none() && open_left.max_secs.is_some());

    // 非法日期不崩溃且不生效；反序日期区间返回不相交上下限；带引号视为字面关键词；大写前缀不触发 Smart Case
    assert!(parse_modified_token("2025-02-30", now_secs).is_none());
    assert!(parse_modified_token("notadate", now_secs).is_none());
    let inverted = parse_modified_token("2025-05-01..2025-04-01", now_secs).unwrap();
    assert!(inverted.min_secs.unwrap() > inverted.max_secs.unwrap());
    let quoted = parse_query_structured_at("\"mtime:<7d\"", now_secs);
    assert!(quoted.filter.modified_filter.is_unconstrained());
    assert_eq!(quoted.clean_query, "mtime:<7d");

    let upper_prefix = parse_query_structured_at("MTIME:>180D", now_secs);
    assert!(!upper_prefix.filter.modified_filter.is_unconstrained());
    assert!(upper_prefix.clean_query.is_empty());

    // CompactIndex 过滤验证（包括拒绝 modified == 0 与组合过滤）
    let store = crate::indexer::IndexStore::new();
    let make = |name: &str, path: &str, size: u64, modified: u64, ext: &str| FileEntry {
        name: name.to_string(),
        path: path.to_string(),
        is_dir: false,
        size,
        modified,
        created_at: modified,
        extension: ext.to_string(),
    };
    let real_now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    store.replace(vec![
        make("zero_ts.mp4", "/zero_ts.mp4", 2_000_000_000, 0, "mp4"),
        make("recent.mp4", "/recent.mp4", 2_000_000_000, real_now.saturating_sub(2 * 86_400), "mp4"),
        make("stale.mp4", "/stale.mp4", 2_000_000_000, real_now.saturating_sub(200 * 86_400), "mp4"),
        make("archive_old.txt", "/archive_old.txt", 50, real_now.saturating_sub(400 * 86_400), "txt"),
    ]);

    let (stale_res, _) = crate::search::dispatch(
        &store,
        "size:>1gb mtime:>180d type:video",
        crate::search::SearchMode::Auto,
        20,
    );
    assert_eq!(
        stale_res.iter().map(|r| r.entry.name.as_str()).collect::<Vec<_>>(),
        vec!["stale.mp4"]
    );

    let (upper_hits, upper_cs, _, _) = crate::search::dispatch_with_filter(
        &store,
        "MTIME:>180D",
        crate::search::SearchMode::Auto,
        QueryFilter::default(),
        crate::search::CaseSensitivity::Auto,
        20,
    );
    assert!(!upper_cs);
    assert!(upper_hits.iter().any(|r| r.entry.name == "stale.mp4"));

    let (older_res, _) = crate::search::dispatch(
        &store,
        "mtime:>180d",
        crate::search::SearchMode::Auto,
        20,
    );
    let older_names: Vec<_> = older_res.iter().map(|r| r.entry.name.as_str()).collect();
    assert!(older_names.contains(&"stale.mp4"));
    assert!(older_names.contains(&"archive_old.txt"));
    assert!(!older_names.contains(&"recent.mp4"));
    assert!(!older_names.contains(&"zero_ts.mp4"));
}

#[test]
fn sanitize_diagnostic_input_unwraps_quotes_and_normalizes_file_uri() {
    assert_eq!(sanitize_diagnostic_input("\"node_modules\""), "node_modules");
    assert_eq!(sanitize_diagnostic_input("\"\""), "");
    assert_eq!(sanitize_diagnostic_input("\"   \""), "");
    assert_eq!(sanitize_diagnostic_input("\"~\""), "~");
    assert_eq!(sanitize_diagnostic_input("\"/\""), "/");
    assert_eq!(sanitize_diagnostic_input("\"foo/bar\""), "foo/bar");
    assert_eq!(sanitize_diagnostic_input("my\\ file.txt"), "my file.txt");
    assert_eq!(
        sanitize_diagnostic_input("file://Users/alice/doc.pdf"),
        "/Users/alice/doc.pdf"
    );
    assert_eq!(
        sanitize_diagnostic_input("file:///Users/alice/My%20Doc.pdf"),
        "/Users/alice/My Doc.pdf"
    );
    assert_eq!(
        sanitize_diagnostic_input("file://localhost/Users/alice/doc.pdf"),
        "/Users/alice/doc.pdf"
    );
    assert_eq!(sanitize_diagnostic_input("file://"), "");
    assert_eq!(sanitize_diagnostic_input("\"file://\""), "");
    assert_eq!(sanitize_diagnostic_input("file://localhost"), "");
}

#[test]
fn scope_dir_intersects_inline_in_scope_disjunctions_and_hidden_directories() {
    let store = crate::indexer::IndexStore::new();
    let file = |name: &str, path: &str, ext: &str| FileEntry {
        name: name.to_string(),
        path: path.to_string(),
        is_dir: false,
        size: 64,
        modified: 1_700_000_000,
        created_at: 1_700_000_000,
        extension: ext.to_string(),
    };
    store.replace(vec![
        file("a.rs", "/ws/proj/src/a.rs", "rs"),
        file("b.toml", "/ws/proj/Cargo.toml", "toml"),
        file("c.rs", "/ws/other/src/c.rs", "rs"),
        file("d.rs", "/ws/proj/tests/d.rs", "rs"),
        file("config", "/ws/proj/.git/config", ""),
    ]);

    // 1. `--in /ws/proj` 与行内 `in:src` 严格取交集，排除 `/ws/other/src/c.rs` 与 `/ws/proj/tests/d.rs`
    let req_intersect = crate::search::SearchRequest {
        query: "in:src ext:rs",
        mode: crate::search::SearchMode::Auto,
        filter: QueryFilter {
            scope_dir: Some("/ws/proj".to_string()),
            ..Default::default()
        },
        case_sensitivity: crate::search::CaseSensitivity::Auto,
        max_results: 20,
        sort: crate::search::SearchSort::Relevance,
        match_path: false,
    };
    let paths_intersect: Vec<_> = crate::search::search_store(&store, &req_intersect)
        .results
        .into_iter()
        .map(|r| r.entry.path)
        .collect();
    assert_eq!(paths_intersect, vec!["/ws/proj/src/a.rs"]);

    // 2. `--in /ws/proj` 同时约束 `|` 并集两端，不越界命中 `/ws/other/src/c.rs`
    let req_union = crate::search::SearchRequest {
        query: "*.rs | *.toml",
        mode: crate::search::SearchMode::Auto,
        filter: QueryFilter {
            scope_dir: Some("/ws/proj".to_string()),
            ..Default::default()
        },
        case_sensitivity: crate::search::CaseSensitivity::Auto,
        max_results: 20,
        sort: crate::search::SearchSort::Relevance,
        match_path: true,
    };
    let paths_union: Vec<_> = crate::search::search_store(&store, &req_union)
        .results
        .into_iter()
        .map(|r| r.entry.path)
        .collect();
    assert!(paths_union.contains(&"/ws/proj/src/a.rs".to_string()));
    assert!(paths_union.contains(&"/ws/proj/Cargo.toml".to_string()));
    assert!(!paths_union.contains(&"/ws/other/src/c.rs".to_string()));

    // 3. 显式指向隐藏目录 `--in /ws/proj/.git` 可穿透隐藏目录限制
    let read = store.read();
    let hidden_filter = CompiledRecordFilter::compile_with_case_and_scope(
        &read,
        &QueryFilter {
            scope_dir: Some("/ws/proj/.git".to_string()),
            ..Default::default()
        },
        false,
        &[],
    );
    assert!(hidden_filter.targets_hidden_scope());
    assert!(hidden_filter.has_positive_filter());
}

#[test]
fn analyze_query_for_ui_matches_tokenize_query_backslash_parity_quotes() {
    let query = r#""foo\\" type:code"#;
    let tokens = tokenize_query(query);
    let analysis = analyze_query_for_ui(query, crate::search::SearchMode::Auto, 1_700_000_000);
    assert_eq!(tokens.len(), 2);
    assert_eq!(analysis.selected_types, vec![FileType::Code]);
    assert_eq!(analysis.highlight_spans.len(), 1);
    assert_eq!(
        analysis.highlight_spans[0].key_start_utf16 as usize,
        query.find("type:code").unwrap()
    );
}

#[test]
fn canonical_file_category_taxonomy_has_no_ts_or_media_drift() {
    assert_eq!(ConcreteFileCategory::from_extension("ts"), ConcreteFileCategory::Code);
    assert_eq!(ConcreteFileCategory::from_extension("TS"), ConcreteFileCategory::Code);
    assert!(FileType::Code.matches(false, "ts"));
    assert!(!FileType::Media.matches(false, "ts"));
    assert!(!is_video_extension_lower("ts"));

    for ext in ["m4v", "flv", "wmv"] {
        assert_eq!(ConcreteFileCategory::from_extension(ext), ConcreteFileCategory::Video);
        assert!(FileType::Media.matches(false, ext));
    }
    for ext in ["aiff", "wma"] {
        assert_eq!(ConcreteFileCategory::from_extension(ext), ConcreteFileCategory::Audio);
        assert!(FileType::Media.matches(false, ext));
    }
}
