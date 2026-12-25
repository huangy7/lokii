use super::*;

impl MmapV7Base {
    #[inline]
    pub(crate) fn checkpoint(&self) -> Option<(u64, u64)> {
        self.checkpoint
    }

    #[inline]
    pub(crate) fn scope_snapshot_bytes(&self) -> Option<&[u8]> {
        let span = self.snapshot_span?;
        self.mmap.slice_bytes(span.offset, span.len)
    }

    #[inline]
    pub(crate) fn record_count(&self) -> usize {
        self.record_count
    }

    #[inline]
    pub(crate) fn name_count(&self) -> usize {
        self.name_count
    }

    #[inline]
    pub(crate) fn dir_count(&self) -> usize {
        self.dir_count
    }

    #[inline]
    pub(crate) fn ext_count(&self) -> usize {
        self.ext_count
    }

    #[inline]
    pub(crate) fn raw_path_count(&self) -> usize {
        self.raw_path_count
    }

    #[inline(always)]
    pub(crate) fn hot_record(&self, ordinal: usize) -> Option<HotRecord> {
        if ordinal >= self.record_count {
            return None;
        }
        if !self.hot_is_wide {
            let packed = unsafe {
                self.mmap
                    .slice_pod_unchecked::<u64>(self.hot_span.offset, self.record_count)
            };
            let w = packed[ordinal];
            Some(HotRecord {
                name: (w & 0x00FF_FFFF) as u32,
                path: ((w >> 24) & 0x00FF_FFFF) as u32,
                extension: ((w >> 48) & 0x3FFF) as u32,
                is_dir: ((w >> 62) & 1) != 0,
                raw_path: ((w >> 63) & 1) != 0,
            })
        } else {
            let names = unsafe {
                self.mmap
                    .slice_pod_unchecked::<u32>(self.hot_span.offset, self.record_count)
            };
            let paths = unsafe {
                self.mmap.slice_pod_unchecked::<u32>(
                    self.hot_span.offset + self.hot_path_off,
                    self.record_count,
                )
            };
            let ef = unsafe {
                self.mmap.slice_pod_unchecked::<u32>(
                    self.hot_span.offset + self.hot_ext_flags_off,
                    self.record_count,
                )
            };
            let bits = ef[ordinal];
            Some(HotRecord {
                name: names[ordinal],
                path: paths[ordinal],
                extension: bits & EXT_FLAGS_EXT_MASK,
                is_dir: (bits & EXT_FLAGS_IS_DIR) != 0,
                raw_path: (bits & EXT_FLAGS_RAW_PATH) != 0,
            })
        }
    }

    pub(crate) fn section_sizes(&self) -> Vec<(&'static str, usize)> {
        let mut out = Vec::with_capacity(self.data_sections.len() + 1);
        if let Some(span) = self.snapshot_span {
            out.push(("scope_snapshot", span.len));
        }
        for &(tag, span) in &self.data_sections {
            let label = match tag {
                SEC_HOT_RECORDS => "hot_records",
                SEC_REC_SIZE => "rec_size",
                SEC_REC_MODIFIED => "rec_modified",
                SEC_REC_CREATED => "rec_created",
                SEC_NAMES => "names",
                SEC_FOLDED_NAMES => "folded_names",
                SEC_DIR_TREE => "dir_tree",
                SEC_EXTENSIONS => "extensions",
                SEC_RAW_PATHS => "raw_paths",
                SEC_NAME_CSR => "name_csr",
                SEC_NAME_META => "name_meta",
                SEC_COL_SIGS => "col_sigs",
                SEC_RANKED_AUX => "ranked_aux",
                _ => "unknown",
            };
            out.push((label, span.len));
        }
        out
    }

    #[inline]
    pub(crate) fn size(&self, ordinal: usize) -> u64 {
        if ordinal >= self.record_count {
            return 0;
        }
        self.col_size.get(&self.mmap, ordinal)
    }

    #[inline]
    pub(crate) fn modified(&self, ordinal: usize) -> u64 {
        if ordinal >= self.record_count {
            return 0;
        }
        self.col_modified.get(&self.mmap, ordinal)
    }

    #[inline]
    pub(crate) fn created_at(&self, ordinal: usize) -> u64 {
        if ordinal >= self.record_count {
            return 0;
        }
        self.col_created.get(&self.mmap, ordinal)
    }

    #[inline]
    pub(crate) fn name_text(&self, name_id: u32) -> Option<&str> {
        self.names.get(&self.mmap, name_id as usize)
    }

    #[inline]
    pub(crate) fn folded_name(&self, name_id: u32) -> Option<&str> {
        if self.folded.count == 0 {
            return None;
        }
        let ids = unsafe {
            self.mmap
                .slice_pod_unchecked::<u32>(self.folded.name_ids_off, self.folded.count)
        };
        let pos = ids.binary_search(&name_id).ok()?;
        self.folded.strings.get(&self.mmap, pos)
    }

    #[inline]
    pub(crate) fn ext_text(&self, ext_id: u32) -> Option<&str> {
        self.extensions.get(&self.mmap, ext_id as usize)
    }

    #[inline]
    pub(crate) fn raw_path_text(&self, raw_id: u32) -> Option<&str> {
        self.raw_paths.get(&self.mmap, raw_id as usize)
    }

    #[inline]
    pub(crate) fn lookup_extension(&self, ext: &str) -> Option<u32> {
        if self.ext_count == 0 {
            return None;
        }
        let mut lo = 0usize;
        let mut hi = self.ext_count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let s = self.extensions.get(&self.mmap, mid)?;
            match s.cmp(ext) {
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
                Ordering::Equal => return Some(mid as u32),
            }
        }
        None
    }

    #[inline]
    pub(crate) fn lookup_name_exact(&self, name: &str) -> Option<u32> {
        let hash = if name.is_ascii() {
            hash_ascii_lower_64(name.as_bytes())
        } else {
            let folded = crate::cjk::fold_cow(name);
            hash_str_64(folded.as_ref())
        };
        for &id in self.exact_bucket(hash) {
            if self.name_text(id) == Some(name) {
                return Some(id);
            }
        }
        None
    }

    #[inline(always)]
    pub(crate) fn name_meta(&self, name_id: u32) -> NameStaticMeta {
        self.name_meta_slice()[name_id as usize]
    }

    #[inline(always)]
    pub(crate) fn name_meta_slice(&self) -> &[NameStaticMeta] {
        unsafe {
            self.mmap
                .slice_pod_unchecked::<NameStaticMeta>(self.name_meta_span.offset, self.name_count)
        }
    }

    #[inline(always)]
    pub(crate) fn col_popcounts(&self) -> &[u32; 128] {
        let slice = unsafe { self.mmap.slice_pod_unchecked::<u32>(self.col_sigs_span.offset, 128) };
        slice.try_into().expect("validated col_sigs popcounts")
    }

    #[inline(always)]
    pub(crate) fn col_plane_slots(&self) -> &[u16; 128] {
        let slice = unsafe {
            self.mmap
                .slice_pod_unchecked::<u16>(self.col_sigs_span.offset + 512, 128)
        };
        slice.try_into().expect("validated col_sigs plane_slots")
    }

    #[inline(always)]
    pub(crate) fn col_planes(&self) -> &[u64] {
        unsafe {
            self.mmap.slice_pod_unchecked::<u64>(
                self.col_sigs_span.offset + self.col_sigs_planes_off,
                self.col_sigs_active_planes * self.col_words,
            )
        }
    }

    #[inline(always)]
    pub(crate) fn col_words(&self) -> usize {
        self.col_words
    }

    #[inline]
    pub(crate) fn reconstruct_sig_at(&self, name_id: u32) -> NameSignature {
        let pos = name_id as usize;
        if pos >= self.name_count || self.col_words == 0 {
            return NameSignature::default();
        }
        let w = pos >> 6;
        let bit_mask = 1u64 << (pos & 63);
        let planes = self.col_planes();
        let slots = self.col_plane_slots();
        let words = self.col_words;
        let mut lo = 0u64;
        let mut hi = 0u64;
        for b in 0..64usize {
            let s = slots[b];
            if s != u16::MAX && (planes[(s as usize) * words + w] & bit_mask) != 0 {
                lo |= 1u64 << b;
            }
        }
        for b in 0..64usize {
            let s = slots[64 + b];
            if s != u16::MAX && (planes[(s as usize) * words + w] & bit_mask) != 0 {
                hi |= 1u64 << b;
            }
        }
        NameSignature::from_raw_words(lo, hi)
    }

    #[inline]
    pub(crate) fn csr_bucket_parts(&self, name_id: u32) -> (&[u32], usize) {
        let slot = name_id as usize;
        if slot >= self.csr.name_count {
            return (&[], 0);
        }
        let slots = unsafe {
            self.mmap.slice_pod_unchecked::<u32>(
                self.csr.span.offset + self.csr.slots_off,
                self.csr.name_count,
            )
        };
        let val = slots[slot];
        let entries = if (val & 0x8000_0000) == 0 {
            &slots[slot..slot + 1]
        } else {
            let off = (val & 0x7FFF_FFFF) as usize;
            let pool = unsafe {
                self.mmap.slice_pod_unchecked::<u32>(
                    self.csr.span.offset + self.csr.multi_pool_off,
                    self.csr.multi_pool_len,
                )
            };
            let Some(&len) = pool.get(off) else {
                return (&[], 0);
            };
            pool.get(off + 1..off + 1 + len as usize).unwrap_or(&[])
        };
        let meta = self.name_meta_slice()[slot];
        let non_hidden_len = if meta.max_non_hidden_adj == i16::MIN {
            0
        } else if (meta.flags & FLAG_CSR_MIXED_HIDDEN) == 0 {
            entries.len()
        } else {
            let mixed_ids = unsafe {
                self.mmap.slice_pod_unchecked::<u32>(
                    self.csr.span.offset + self.csr.mixed_ids_off,
                    self.csr.mixed_count,
                )
            };
            match mixed_ids.binary_search(&name_id) {
                Ok(pos) => {
                    let mixed_lens = unsafe {
                        self.mmap.slice_pod_unchecked::<u32>(
                            self.csr.span.offset + self.csr.mixed_lens_off,
                            self.csr.mixed_count,
                        )
                    };
                    mixed_lens[pos] as usize
                }
                Err(_) => entries.len(),
            }
        };
        (entries, non_hidden_len.min(entries.len()))
    }

    #[inline]
    pub(crate) fn head_bucket(&self, head: u8) -> &[u32] {
        let offs = unsafe {
            self.mmap.slice_pod_unchecked::<u32>(
                self.ranked_aux.span.offset + self.ranked_aux.head_off_off,
                257,
            )
        };
        let start = offs[head as usize] as usize;
        let end = offs[head as usize + 1] as usize;
        let names = unsafe {
            self.mmap.slice_pod_unchecked::<u32>(
                self.ranked_aux.span.offset + self.ranked_aux.head_names_off,
                self.ranked_aux.name_count,
            )
        };
        names.get(start..end).unwrap_or(&[])
    }

    #[inline]
    pub(crate) fn empty_ext_names(&self) -> &[u32] {
        unsafe {
            self.mmap.slice_pod_unchecked::<u32>(
                self.ranked_aux.span.offset + self.ranked_aux.empty_ext_off,
                self.ranked_aux.empty_ext_count,
            )
        }
    }

    #[inline]
    pub(crate) fn ext_bucket(&self, ext_hash: u64) -> &[u32] {
        if self.ranked_aux.ext_key_count == 0 {
            return &[];
        }
        let keys = unsafe {
            self.mmap.slice_pod_unchecked::<u64>(
                self.ranked_aux.span.offset + self.ranked_aux.ext_keys_off,
                self.ranked_aux.ext_key_count,
            )
        };
        let Ok(pos) = keys.binary_search(&ext_hash) else {
            return &[];
        };
        let offs = unsafe {
            self.mmap.slice_pod_unchecked::<u32>(
                self.ranked_aux.span.offset + self.ranked_aux.ext_off_off,
                self.ranked_aux.ext_key_count + 1,
            )
        };
        let start = offs[pos] as usize;
        let end = offs[pos + 1] as usize;
        let ids = unsafe {
            self.mmap.slice_pod_unchecked::<u32>(
                self.ranked_aux.span.offset + self.ranked_aux.ext_ids_off,
                self.ranked_aux.ext_ids_count,
            )
        };
        ids.get(start..end).unwrap_or(&[])
    }

    #[inline]
    pub(crate) fn exact_bucket(&self, hash64: u64) -> &[u32] {
        if self.ranked_aux.exact_count == 0 {
            return &[];
        }
        let hash32 = fold_hash_32(hash64);
        let hashes = unsafe {
            self.mmap.slice_pod_unchecked::<u32>(
                self.ranked_aux.span.offset + self.ranked_aux.exact_hashes_off,
                self.ranked_aux.exact_count,
            )
        };
        let start = hashes.partition_point(|&h| h < hash32);
        if start >= hashes.len() || hashes[start] != hash32 {
            return &[];
        }
        let mut end = start + 1;
        while end < hashes.len() && hashes[end] == hash32 {
            end += 1;
        }
        let ids = unsafe {
            self.mmap.slice_pod_unchecked::<u32>(
                self.ranked_aux.span.offset + self.ranked_aux.exact_name_ids_off,
                self.ranked_aux.exact_count,
            )
        };
        ids.get(start..end).unwrap_or(&[])
    }

    #[inline]
    pub(crate) fn case_sensitive_head_anomalies(&self) -> &[u32] {
        unsafe {
            self.mmap.slice_pod_unchecked::<u32>(
                self.ranked_aux.span.offset + self.ranked_aux.anomalies_off,
                self.ranked_aux.anomaly_count,
            )
        }
    }

}
