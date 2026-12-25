use super::*;
use std::collections::HashMap;

use crate::string_pool::StringPool;

impl HeapIndex {
    /// 编码为缓存负载，读取侧用 [`BorrowedCacheIndex`] 或 [`CacheIndex`] 解码。
    pub(crate) fn encode_cache(&self) -> Vec<u8> {
        let (names, name_ids) = self.names.cache_strings();
        let (parents_owned, parent_ids) = self.parents.cache_strings();
        let parents: Vec<&str> = parents_owned.iter().map(String::as_str).collect();
        let (extensions, extension_ids) = self.extensions.cache_strings();
        let (raw_paths, raw_ids) = self.raw_paths.cache_strings();
        let records: Vec<CompactRecord> = self
            .records
            .iter()
            .filter(|record| !record.is_tombstone())
            .map(|record| CompactRecord {
                name: name_ids[record.name as usize],
                extension: extension_ids[record.extension as usize],
                path: if record.raw_path {
                    raw_ids[record.path as usize]
                } else {
                    parent_ids[record.path as usize]
                },
                ..*record
            })
            .collect();
        bitcode::encode(&CacheIndexRef {
            names,
            parents,
            extensions,
            raw_paths,
            records,
        })
    }

    #[allow(dead_code)]
    pub(crate) fn from_cache(cache: CacheIndex) -> Result<Self, IndexError> {
        Self::from_cache_parts(
            cache.names,
            cache.parents,
            cache.extensions,
            cache.raw_paths,
            cache.records,
        )
    }

    pub(crate) fn from_borrowed_cache(cache: BorrowedCacheIndex<'_>) -> Result<Self, IndexError> {
        Self::from_cache_parts(
            cache.names,
            cache.parents,
            cache.extensions,
            cache.raw_paths,
            cache.records,
        )
    }

    pub(super) fn from_cache_parts<S>(
        cache_names: Vec<S>,
        cache_parents: Vec<S>,
        cache_extensions: Vec<S>,
        cache_raw_paths: Vec<S>,
        mut records: Vec<CompactRecord>,
    ) -> Result<Self, IndexError>
    where
        S: AsRef<str> + Into<Box<str>>,
    {
        for record in &records {
            if !record.raw_path {
                let name = cache_names
                    .get(record.name as usize)
                    .ok_or(IndexError::InvalidReference)?
                    .as_ref();
                let parent = cache_parents
                    .get(record.path as usize)
                    .ok_or(IndexError::InvalidReference)?
                    .as_ref();
                if name.is_empty()
                    || name.contains('/')
                    || (!parent.is_empty() && !parent.ends_with('/'))
                {
                    return Err(IndexError::InvalidReference);
                }
            }
        }
        let mut names = vec![0u32; cache_names.len()];
        let mut parents_refs = vec![0u32; cache_parents.len()];
        let mut extensions = vec![0u32; cache_extensions.len()];
        let mut raw_paths = vec![0u32; cache_raw_paths.len()];
        for record in &records {
            let n = names
                .get_mut(record.name as usize)
                .ok_or(IndexError::InvalidReference)?;
            *n = n.checked_add(1).ok_or(IndexError::ReferenceOverflow)?;
            let e = extensions
                .get_mut(record.extension as usize)
                .ok_or(IndexError::InvalidReference)?;
            *e = e.checked_add(1).ok_or(IndexError::ReferenceOverflow)?;
            let paths = if record.raw_path {
                &mut raw_paths
            } else {
                &mut parents_refs
            };
            let p = paths
                .get_mut(record.path as usize)
                .ok_or(IndexError::InvalidReference)?;
            *p = p.checked_add(1).ok_or(IndexError::ReferenceOverflow)?;
        }
        let mut dir_tree = DirTree::default();
        dir_tree.reserve_lookup(cache_parents.len());
        let mut parent_id_map = Vec::with_capacity(cache_parents.len());
        for (parent, &refs) in cache_parents.iter().zip(&parents_refs) {
            parent_id_map.push(dir_tree.intern_with_refs(parent.as_ref(), refs)?);
        }
        for record in &mut records {
            if !record.raw_path {
                record.path = parent_id_map[record.path as usize];
            }
        }
        Ok(Self {
            records,
            tombstone_count: 0,
            names: StringPool::from_cache(cache_names, names)?,
            parents: dir_tree,
            extensions: StringPool::from_cache(cache_extensions, extensions)?,
            raw_paths: StringPool::from_cache(cache_raw_paths, raw_paths)?,
            query_index: std::sync::OnceLock::new(),
        })
    }

    pub(super) fn clone_live_compacted(&self) -> Result<Self, IndexError> {
        let mut out = Self::default();
        let live = self.len();
        out.records.reserve(live);
        out.names.reserve_lookup(self.names.len());
        out.parents.reserve_lookup(self.parents.active_len());
        out.extensions.reserve_lookup(self.extensions.len());
        out.raw_paths.reserve_lookup(self.raw_paths.len());
        let mut hints = InternHints::default();
        for record in &self.records {
            if record.is_tombstone() {
                continue;
            }
            let Some(view) = self.record_view(record) else {
                continue;
            };
            let mut full_path = String::new();
            view.path_into(&mut full_path);
            let entry = BorrowedFileEntry {
                name: view.name,
                path: &full_path,
                is_dir: view.is_dir,
                size: view.size,
                modified: view.modified,
                created_at: view.created_at,
                extension: view.extension,
            };
            let rec = out.acquire_borrowed_with_hints(&entry, &mut hints)?;
            out.records.push(rec);
        }
        Ok(out)
    }

    pub(super) fn write_v7<W: std::io::Write>(
        &self,
        writer: &mut W,
        checkpoint: Option<(u64, u64)>,
        scope_snapshot_json: Option<&[u8]>,
    ) -> Result<(), crate::v7_format::V7Error> {
        let qi = self.ensure_query_index();
        let csr = qi.ensure_csr(
            &self.records,
            self.names.slot_len(),
            &self.names,
            &self.parents,
            &self.extensions,
            &self.raw_paths,
        );
        if self.tombstone_count > 0
            || qi.has_overlay()
            || csr.has_base_mutations
            || !csr.overflow_entries.is_empty()
            || csr.base_records_len != self.records.len()
        {
            let compacted = self.clone_live_compacted()?;
            return compacted.write_v7_clean(writer, checkpoint, scope_snapshot_json);
        }
        self.write_v7_clean(writer, checkpoint, scope_snapshot_json)
    }

    pub(super) fn write_v7_clean<W: std::io::Write>(
        &self,
        writer: &mut W,
        checkpoint: Option<(u64, u64)>,
        scope_snapshot_json: Option<&[u8]>,
    ) -> Result<(), crate::v7_format::V7Error> {
        let qi = self.ensure_query_index();
        let ranked = self.ranked_index();
        let csr = qi.ensure_csr(
            &self.records,
            self.names.slot_len(),
            &self.names,
            &self.parents,
            &self.extensions,
            &self.raw_paths,
        );

        let rec_count = u32::try_from(self.records.len())
            .map_err(|_| crate::v7_format::V7Error::InvalidIndex(IndexError::IdOverflow))?;
        let name_count = u32::try_from(ranked.ranked_names.len())
            .map_err(|_| crate::v7_format::V7Error::InvalidIndex(IndexError::IdOverflow))?;

        // 1. Remap active extensions in strict lexicographical order for O(log E) mmap lookup
        let ext_slots = self.extensions.slot_len();
        let mut ext_pairs: Vec<(u32, &str)> = Vec::with_capacity(self.extensions.len());
        for old_ext in 0..ext_slots as u32 {
            if self.extensions.ref_count(old_ext) > 0 {
                if let Some(s) = self.extensions.get(old_ext) {
                    ext_pairs.push((old_ext, s));
                }
            }
        }
        ext_pairs.sort_unstable_by(|a, b| a.1.cmp(b.1));
        if ext_pairs.len() >= (1 << 30) {
            return Err(crate::v7_format::V7Error::InvalidIndex(
                IndexError::IdOverflow,
            ));
        }
        let mut old_to_new_ext = vec![u32::MAX; ext_slots];
        let mut exts_strs: Vec<&str> = Vec::with_capacity(ext_pairs.len());
        for (new_id, (old_id, s)) in ext_pairs.into_iter().enumerate() {
            old_to_new_ext[old_id as usize] = new_id as u32;
            exts_strs.push(s);
        }
        let ext_count = exts_strs.len() as u32;

        // 2. Remap active raw_paths
        let raw_slots = self.raw_paths.slot_len();
        let mut old_to_new_raw = vec![u32::MAX; raw_slots];
        let mut raw_strs: Vec<&str> = Vec::with_capacity(self.raw_paths.len());
        for old_raw in 0..raw_slots as u32 {
            if self.raw_paths.ref_count(old_raw) > 0 {
                if let Some(s) = self.raw_paths.get(old_raw) {
                    old_to_new_raw[old_raw as usize] = raw_strs.len() as u32;
                    raw_strs.push(s);
                }
            }
        }
        let raw_path_count = u32::try_from(raw_strs.len())
            .map_err(|_| crate::v7_format::V7Error::InvalidIndex(IndexError::IdOverflow))?;

        // 3. Remap names in ranked_names order (`new_name_id == rank_pos`) + compact SEC_NAME_CSR
        let name_slots = self.names.slot_len();
        let mut old_to_new_name = vec![u32::MAX; name_slots];
        let mut names_strs: Vec<&str> = Vec::with_capacity(ranked.ranked_names.len());
        let mut name_meta: Vec<NameStaticMeta> = Vec::with_capacity(ranked.ranked_names.len());
        let mut folded_ids: Vec<u32> = Vec::new();
        let mut folded_strs: Vec<&str> = Vec::new();
        let mut csr_slots: Vec<u32> = Vec::with_capacity(ranked.ranked_names.len());
        let mut csr_multi_pool: Vec<u32> = Vec::new();
        let mut csr_mixed_ids: Vec<u32> = Vec::new();
        let mut csr_mixed_lens: Vec<u32> = Vec::new();

        for (new_id_usize, &old_id) in ranked.ranked_names.iter().enumerate() {
            let new_id = new_id_usize as u32;
            old_to_new_name[old_id as usize] = new_id;
            let name_str = self.names.get(old_id).unwrap_or("");
            names_strs.push(name_str);
            let mut meta = ranked.name_meta[old_id as usize];
            if !meta.is_ascii() {
                if let Some(f) = qi.folded(old_id) {
                    folded_ids.push(new_id);
                    folded_strs.push(f);
                }
            }
            let bucket = csr.bucket(old_id);
            if bucket.non_hidden_len > 0 && bucket.non_hidden_len < bucket.entries.len() {
                meta.flags |= FLAG_CSR_MIXED_HIDDEN;
                csr_mixed_ids.push(new_id);
                csr_mixed_lens.push(bucket.non_hidden_len as u32);
            }
            name_meta.push(meta);

            if bucket.entries.len() == 1 && bucket.entries[0] < 0x8000_0000 {
                csr_slots.push(bucket.entries[0]);
            } else {
                if csr_multi_pool.len() >= 0x8000_0000 {
                    return Err(crate::v7_format::V7Error::InvalidIndex(
                        IndexError::IdOverflow,
                    ));
                }
                csr_slots.push(0x8000_0000 | (csr_multi_pool.len() as u32));
                csr_multi_pool.push(bucket.entries.len() as u32);
                csr_multi_pool.extend_from_slice(bucket.entries);
            }
        }

        // 4. DirTree in DFS preorder (`new_dir_id == dfs_pos`)
        let dfs = self.parents.dfs_index();
        let dir_count = u32::try_from(dfs.len())
            .map_err(|_| crate::v7_format::V7Error::InvalidIndex(IndexError::IdOverflow))?;
        let mut dir_parent = Vec::with_capacity(dfs.len());
        let mut dir_seg_id = Vec::with_capacity(dfs.len());
        let mut dir_direct_refs = Vec::with_capacity(dfs.len());
        let mut dir_depth = Vec::with_capacity(dfs.len());
        let mut dir_flags = Vec::with_capacity(dfs.len());
        let mut old_to_new_seg: HashMap<u32, u32> = HashMap::new();
        let mut dir_segs: Vec<&str> = Vec::new();
        for &old_dir in &dfs.dfs_order {
            let (old_parent, old_seg, direct_refs, depth, flags) = self
                .parents
                .node_raw(old_dir)
                .ok_or(crate::v7_format::V7Error::BadFormat("missing dir node"))?;
            let new_parent = if old_parent == crate::dir_tree::DIR_NONE {
                crate::dir_tree::DIR_NONE
            } else {
                dfs.dfs_pos[old_parent as usize]
            };
            let new_seg = if old_seg == crate::dir_tree::DIR_NONE {
                crate::dir_tree::DIR_NONE
            } else if let Some(&mapped) = old_to_new_seg.get(&old_seg) {
                mapped
            } else {
                let sid = dir_segs.len() as u32;
                let s = self
                    .parents
                    .seg_text(old_seg)
                    .ok_or(crate::v7_format::V7Error::BadFormat("missing dir segment"))?;
                dir_segs.push(s);
                old_to_new_seg.insert(old_seg, sid);
                sid
            };
            dir_parent.push(new_parent);
            dir_seg_id.push(new_seg);
            dir_direct_refs.push(direct_refs);
            dir_depth.push(depth);
            dir_flags.push(flags);
        }
        let dir_root_empty = self
            .parents
            .root_empty_id()
            .map(|id| dfs.dfs_pos[id as usize])
            .filter(|&p| p != crate::dir_tree::DIR_NONE);
        let dir_root_slash = self
            .parents
            .root_slash_id()
            .map(|id| dfs.dfs_pos[id as usize])
            .filter(|&p| p != crate::dir_tree::DIR_NONE);

        // 5. Split hot & cold record columns
        let r_len = self.records.len();
        let use_packed_hot = name_count < (1 << 24)
            && dir_count < (1 << 24)
            && raw_path_count < (1 << 24)
            && ext_count < (1 << 14);
        let mut hot_packed = if use_packed_hot {
            Vec::with_capacity(r_len)
        } else {
            Vec::new()
        };
        let mut hot_name = if use_packed_hot {
            Vec::new()
        } else {
            Vec::with_capacity(r_len)
        };
        let mut hot_path = if use_packed_hot {
            Vec::new()
        } else {
            Vec::with_capacity(r_len)
        };
        let mut hot_ext_flags = if use_packed_hot {
            Vec::new()
        } else {
            Vec::with_capacity(r_len)
        };
        let mut size_lo = Vec::with_capacity(r_len);
        let mut size_ov_ords = Vec::new();
        let mut size_ov_vals = Vec::new();
        let mut modified_lo = Vec::with_capacity(r_len);
        let mut modified_ov_ords = Vec::new();
        let mut modified_ov_vals = Vec::new();
        let mut created_lo = Vec::with_capacity(r_len);
        let mut created_ov_ords = Vec::new();
        let mut created_ov_vals = Vec::new();

        for (ord, rec) in self.records.iter().enumerate() {
            let new_name = old_to_new_name[rec.name as usize];
            debug_assert_ne!(new_name, u32::MAX);

            let new_path = if rec.raw_path {
                old_to_new_raw[rec.path as usize]
            } else {
                dfs.dfs_pos[rec.path as usize]
            };
            debug_assert_ne!(new_path, u32::MAX);

            let new_ext = old_to_new_ext[rec.extension as usize];
            debug_assert_ne!(new_ext, u32::MAX);

            if use_packed_hot {
                let w = (new_name as u64)
                    | ((new_path as u64) << 24)
                    | ((new_ext as u64) << 48)
                    | ((rec.is_dir as u64) << 62)
                    | ((rec.raw_path as u64) << 63);
                hot_packed.push(w);
            } else {
                hot_name.push(new_name);
                hot_path.push(new_path);
                let mut ef = new_ext;
                if rec.is_dir {
                    ef |= crate::v7_format::EXT_FLAGS_IS_DIR;
                }
                if rec.raw_path {
                    ef |= crate::v7_format::EXT_FLAGS_RAW_PATH;
                }
                hot_ext_flags.push(ef);
            }

            let ord_u32 = ord as u32;
            if rec.size >= u32::MAX as u64 {
                size_lo.push(u32::MAX);
                size_ov_ords.push(ord_u32);
                size_ov_vals.push(rec.size);
            } else {
                size_lo.push(rec.size as u32);
            }
            if rec.modified >= u32::MAX as u64 {
                modified_lo.push(u32::MAX);
                modified_ov_ords.push(ord_u32);
                modified_ov_vals.push(rec.modified);
            } else {
                modified_lo.push(rec.modified as u32);
            }
            if rec.created_at >= u32::MAX as u64 {
                created_lo.push(u32::MAX);
                created_ov_ords.push(ord_u32);
                created_ov_vals.push(rec.created_at);
            } else {
                created_lo.push(rec.created_at as u32);
            }
        }

        // 6. Remap RankedAux
        let head_names: Vec<u32> = ranked
            .head_names
            .iter()
            .map(|&id| old_to_new_name[id as usize])
            .collect();
        let empty_ext_names: Vec<u32> = ranked
            .empty_ext_names
            .iter()
            .map(|&id| old_to_new_name[id as usize])
            .collect();
        let ext_ids: Vec<u32> = ranked
            .ext_ids
            .iter()
            .map(|&id| old_to_new_name[id as usize])
            .collect();
        let anomalies: Vec<u32> = ranked
            .case_sensitive_head_anomalies
            .iter()
            .map(|&id| old_to_new_name[id as usize])
            .collect();
        #[repr(C)]
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
        struct Hash32IdPair {
            hash: u32,
            id: u32,
        }
        let mut exact_pairs =
            crate::memory::TempPodBuf::<Hash32IdPair>::with_capacity(ranked.exact_hashes.len());
        for (&h, &id) in ranked.exact_hashes.iter().zip(&ranked.exact_name_ids) {
            exact_pairs.push(Hash32IdPair {
                hash: crate::v7_format::fold_hash_32(h),
                id: old_to_new_name[id as usize],
            });
        }
        exact_pairs.sort_unstable();
        exact_pairs.dedup();
        let mut exact_hashes = Vec::with_capacity(exact_pairs.len());
        let mut exact_name_ids = Vec::with_capacity(exact_pairs.len());
        for pair in exact_pairs.as_slice() {
            exact_hashes.push(pair.hash);
            exact_name_ids.push(pair.id);
        }
        drop(exact_pairs);

        let mut col_plane_slots = [u16::MAX; 128];
        let mut active_planes = 0usize;
        for (b, &pop) in ranked.col_sigs.popcounts.iter().enumerate() {
            if pop > 0 {
                col_plane_slots[b] = active_planes as u16;
                active_planes += 1;
            }
        }
        let col_words = ranked.col_sigs.words;
        let mut col_planes_packed = Vec::with_capacity(active_planes * col_words);
        if col_words > 0 {
            for (b, &slot) in col_plane_slots.iter().enumerate() {
                if slot != u16::MAX {
                    let start = b * col_words;
                    col_planes_packed
                        .extend_from_slice(&ranked.col_sigs.planes[start..start + col_words]);
                }
            }
        }

        let dir_children_off: &[u32] = if dfs.children_off.is_empty() {
            &[0]
        } else {
            &dfs.children_off
        };
        debug_assert_eq!(dir_children_off.len(), dir_count as usize + 1);

        let payload = crate::v7_format::V7WritePayload {
            checkpoint,
            scope_snapshot_json,
            record_count: rec_count,
            name_count,
            dir_count,
            ext_count,
            raw_path_count,
            col_words: col_words as u32,
            hot_packed: use_packed_hot.then_some(hot_packed.as_slice()),
            hot_name: &hot_name,
            hot_path: &hot_path,
            hot_ext_flags: &hot_ext_flags,
            size_lo: &size_lo,
            size_ov_ords: &size_ov_ords,
            size_ov_vals: &size_ov_vals,
            modified_lo: &modified_lo,
            modified_ov_ords: &modified_ov_ords,
            modified_ov_vals: &modified_ov_vals,
            created_lo: &created_lo,
            created_ov_ords: &created_ov_ords,
            created_ov_vals: &created_ov_vals,
            names: &names_strs,
            folded_ids: &folded_ids,
            folded_strs: &folded_strs,
            dir_root_empty,
            dir_root_slash,
            dir_parent: &dir_parent,
            dir_seg_id: &dir_seg_id,
            dir_subtree_end: &dfs.subtree_end,
            dir_direct_refs: &dir_direct_refs,
            dir_depth: &dir_depth,
            dir_flags: &dir_flags,
            dir_children_off,
            dir_children_ids: &dfs.children_dfs,
            dir_segs: &dir_segs,
            exts: &exts_strs,
            raw_paths: &raw_strs,
            csr_slots: &csr_slots,
            csr_multi_pool: &csr_multi_pool,
            csr_mixed_ids: &csr_mixed_ids,
            csr_mixed_lens: &csr_mixed_lens,
            name_meta: &name_meta,
            col_popcounts: &ranked.col_sigs.popcounts,
            col_plane_slots: &col_plane_slots,
            col_planes: &col_planes_packed,
            head_off: &ranked.head_off,
            head_names: &head_names,
            empty_ext_names: &empty_ext_names,
            ext_keys: &ranked.ext_keys,
            ext_off: &ranked.ext_off,
            ext_ids: &ext_ids,
            exact_hashes: &exact_hashes,
            exact_name_ids: &exact_name_ids,
            anomalies: &anomalies,
        };
        crate::v7_format::stream_v7_payload(writer, &payload)
    }
}
