use super::*;

/// 分段只读 mmap v7 基线索引：持有内核映射及经过严格边界/对齐校验的各段视图。
pub struct MmapV7Base {
    pub(super) mmap: MmapFile,
    pub(super) checkpoint: Option<(u64, u64)>,
    pub(super) snapshot_span: Option<SectionSpan>,
    pub(super) data_sections: [(u32, SectionSpan); 13],
    pub(super) record_count: usize,
    pub(super) name_count: usize,
    pub(super) dir_count: usize,
    pub(super) ext_count: usize,
    pub(super) raw_path_count: usize,
    pub(super) col_words: usize,
    // Hot records
    pub(super) hot_span: SectionSpan,
    pub(super) hot_is_wide: bool,
    pub(super) hot_path_off: usize,
    pub(super) hot_ext_flags_off: usize,
    // Cold columns
    pub(super) col_size: ColdColSpans,
    pub(super) col_modified: ColdColSpans,
    pub(super) col_created: ColdColSpans,
    // String & tree sections
    pub(super) names: StringTableSpans,
    pub(super) folded: FoldedSpans,
    pub(super) dir_tree: DirTreeSpans,
    pub(super) extensions: StringTableSpans,
    pub(super) raw_paths: StringTableSpans,
    // Query indexes
    pub(super) csr: CsrSpans,
    pub(super) name_meta_span: SectionSpan,
    pub(super) col_sigs_span: SectionSpan,
    pub(super) col_sigs_planes_off: usize,
    pub(super) col_sigs_active_planes: usize,
    pub(super) ranked_aux: RankedAuxSpans,
}

impl MmapV7Base {
    pub(crate) fn open(mmap: MmapFile) -> Result<Self, V7Error> {
        let file_len = mmap.len();
        if file_len < HEADER_SIZE + FOOTER_SIZE {
            return Err(V7Error::BadFormat("v7 file smaller than header + footer"));
        }
        let header = mmap
            .slice_bytes(0, HEADER_SIZE)
            .ok_or(V7Error::BadFormat("header OOB"))?;
        if &header[0..4] != CACHE_MAGIC {
            return Err(V7Error::BadFormat("invalid magic bytes"));
        }
        let version = read_u32_le(header, 4);
        if version != CACHE_VERSION_MMAP_V7 {
            return Err(V7Error::BadFormat("unexpected version"));
        }
        let cp_event_id = read_u64_le(header, 8);
        let cp_fingerprint = read_u64_le(header, 16);
        let section_count = read_u32_le(header, 24) as usize;
        let flags = read_u32_le(header, 28);
        let record_count = read_u32_le(header, 32) as usize;
        let name_count = read_u32_le(header, 36) as usize;
        let dir_count = read_u32_le(header, 40) as usize;
        let ext_count = read_u32_le(header, 44) as usize;
        let raw_path_count = read_u32_le(header, 48) as usize;
        let col_words = read_u32_le(header, 52) as usize;
        let total_file_size = read_u64_le(header, 56) as usize;

        if total_file_size != file_len {
            return Err(V7Error::BadFormat("v7 total_file_size mismatch"));
        }
        if section_count == 0 || section_count > 32 {
            return Err(V7Error::BadFormat("invalid v7 section count"));
        }
        if col_words != name_count.div_ceil(64) {
            return Err(V7Error::BadFormat("col_words mismatch with name_count"));
        }

        let toc_bytes_len = section_count
            .checked_mul(TOC_ENTRY_SIZE)
            .ok_or(V7Error::BadFormat("toc length overflow"))?;
        let toc_end = HEADER_SIZE
            .checked_add(toc_bytes_len)
            .ok_or(V7Error::BadFormat("toc end overflow"))?;
        let data_end = file_len - FOOTER_SIZE;
        if toc_end > data_end {
            return Err(V7Error::BadFormat("toc overlaps footer"));
        }

        let footer = mmap
            .slice_bytes(data_end, FOOTER_SIZE)
            .ok_or(V7Error::BadFormat("footer OOB"))?;
        if &footer[0..4] != FOOTER_MAGIC {
            return Err(V7Error::BadFormat("invalid footer magic"));
        }
        let expected_hash = read_u32_le(footer, 4);
        let toc_slice = mmap
            .slice_bytes(HEADER_SIZE, toc_bytes_len)
            .ok_or(V7Error::BadFormat("toc bytes OOB"))?;
        let actual_hash = fnv1a_32_header_toc(header, toc_slice);
        if expected_hash != actual_hash {
            return Err(V7Error::BadFormat("v7 header/toc checksum mismatch"));
        }

        let mut sections: [Option<SectionSpan>; 16] = [None; 16];
        let mut prev_end = toc_end;
        for idx in 0..section_count {
            let entry = &toc_slice[idx * TOC_ENTRY_SIZE..(idx + 1) * TOC_ENTRY_SIZE];
            let tag = read_u32_le(entry, 0) as usize;
            let offset_u64 = read_u64_le(entry, 8);
            let len_u64 = read_u64_le(entry, 16);
            let offset = usize::try_from(offset_u64)
                .map_err(|_| V7Error::BadFormat("section offset overflow"))?;
            let len = usize::try_from(len_u64)
                .map_err(|_| V7Error::BadFormat("section len overflow"))?;
            if offset % 8 != 0 || offset < prev_end {
                return Err(V7Error::BadFormat("unaligned or overlapping section"));
            }
            let end = offset
                .checked_add(len)
                .ok_or(V7Error::BadFormat("section end overflow"))?;
            if end > data_end {
                return Err(V7Error::BadFormat("section extends past footer"));
            }
            prev_end = end;
            if tag == 0 || tag >= sections.len() {
                return Err(V7Error::BadFormat("unknown section tag"));
            }
            if sections[tag].is_some() {
                return Err(V7Error::BadFormat("duplicate section tag"));
            }
            sections[tag] = Some(SectionSpan { offset, len });
        }

        let req_sec = |tag: u32, msg: &'static str| -> Result<SectionSpan, V7Error> {
            sections[tag as usize].ok_or(V7Error::BadFormat(msg))
        };

        let snapshot_span = if (flags & HEADER_FLAG_HAS_SNAPSHOT) != 0 {
            Some(req_sec(SEC_SCOPE_SNAPSHOT, "missing snapshot section")?)
        } else {
            sections[SEC_SCOPE_SNAPSHOT as usize]
        };

        // SEC_HOT_RECORDS
        let hot_span = req_sec(SEC_HOT_RECORDS, "missing SEC_HOT_RECORDS")?;
        let hot_is_wide = (flags & HEADER_FLAG_WIDE_HOT_RECORDS) != 0;
        let (hot_path_off, hot_ext_flags_off) = if hot_is_wide {
            let hot_col_bytes = record_count
                .checked_mul(4)
                .ok_or(V7Error::BadFormat("hot col bytes overflow"))?;
            let p_off = hot_col_bytes;
            let ef_off = p_off
                .checked_add(hot_col_bytes)
                .ok_or(V7Error::BadFormat("hot path off overflow"))?;
            let hot_needed = ef_off
                .checked_add(hot_col_bytes)
                .ok_or(V7Error::BadFormat("hot ext off overflow"))?;
            if hot_needed > hot_span.len {
                return Err(V7Error::BadFormat("SEC_HOT_RECORDS too small"));
            }
            mmap.slice_pod::<u32>(hot_span.offset, record_count)
                .ok_or(V7Error::BadFormat("hot_name misaligned"))?;
            mmap.slice_pod::<u32>(hot_span.offset + p_off, record_count)
                .ok_or(V7Error::BadFormat("hot_path misaligned"))?;
            mmap.slice_pod::<u32>(hot_span.offset + ef_off, record_count)
                .ok_or(V7Error::BadFormat("hot_ext_flags misaligned"))?;
            (p_off, ef_off)
        } else {
            let packed_bytes = record_count
                .checked_mul(8)
                .ok_or(V7Error::BadFormat("hot packed bytes overflow"))?;
            if packed_bytes > hot_span.len {
                return Err(V7Error::BadFormat("SEC_HOT_RECORDS packed too small"));
            }
            mmap.slice_pod::<u64>(hot_span.offset, record_count)
                .ok_or(V7Error::BadFormat("hot packed misaligned"))?;
            (0, 0)
        };

        // Cold columns
        let col_size = ColdColSpans::parse(
            &mmap,
            req_sec(SEC_REC_SIZE, "missing SEC_REC_SIZE")?,
            record_count,
        )?;
        let col_modified = ColdColSpans::parse(
            &mmap,
            req_sec(SEC_REC_MODIFIED, "missing SEC_REC_MODIFIED")?,
            record_count,
        )?;
        let col_created = ColdColSpans::parse(
            &mmap,
            req_sec(SEC_REC_CREATED, "missing SEC_REC_CREATED")?,
            record_count,
        )?;

        // String tables
        let sec_names = req_sec(SEC_NAMES, "missing SEC_NAMES")?;
        let names = StringTableSpans::parse(&mmap, sec_names.offset, sec_names.len, name_count)?;

        let sec_folded = req_sec(SEC_FOLDED_NAMES, "missing SEC_FOLDED_NAMES")?;
        if sec_folded.len < 8 {
            return Err(V7Error::BadFormat("SEC_FOLDED_NAMES too small"));
        }
        let folded_count = read_u32_le(
            mmap.slice_bytes(sec_folded.offset, 4)
                .ok_or(V7Error::BadFormat("folded count OOB"))?,
            0,
        ) as usize;
        let folded_ids_off = 8usize;
        let folded_ids_bytes = folded_count
            .checked_mul(4)
            .ok_or(V7Error::BadFormat("folded ids overflow"))?;
        let folded_strs_off = folded_ids_off
            .checked_add(folded_ids_bytes)
            .ok_or(V7Error::BadFormat("folded strs off overflow"))?;
        if folded_strs_off > sec_folded.len {
            return Err(V7Error::BadFormat("SEC_FOLDED_NAMES truncated"));
        }
        mmap.slice_pod::<u32>(sec_folded.offset + folded_ids_off, folded_count)
            .ok_or(V7Error::BadFormat("folded ids misaligned"))?;
        let folded_strings = StringTableSpans::parse(
            &mmap,
            sec_folded.offset + folded_strs_off,
            sec_folded.len - folded_strs_off,
            folded_count,
        )?;
        let folded = FoldedSpans {
            count: folded_count,
            name_ids_off: sec_folded.offset + folded_ids_off,
            strings: folded_strings,
        };

        // SEC_DIR_TREE
        let sec_dir = req_sec(SEC_DIR_TREE, "missing SEC_DIR_TREE")?;
        if sec_dir.len < 16 {
            return Err(V7Error::BadFormat("SEC_DIR_TREE too small"));
        }
        let dir_hdr = mmap
            .slice_bytes(sec_dir.offset, 16)
            .ok_or(V7Error::BadFormat("dir header OOB"))?;
        let root_empty_raw = read_u32_le(dir_hdr, 0);
        let root_slash_raw = read_u32_le(dir_hdr, 4);
        let children_len = read_u32_le(dir_hdr, 8) as usize;
        let seg_count = read_u32_le(dir_hdr, 12) as usize;
        let root_empty = (root_empty_raw != DIR_NONE).then_some(root_empty_raw);
        let root_slash = (root_slash_raw != DIR_NONE).then_some(root_slash_raw);
        if root_empty.is_some_and(|r| r as usize >= dir_count)
            || root_slash.is_some_and(|r| r as usize >= dir_count)
        {
            return Err(V7Error::BadFormat("dir tree root OOB"));
        }
        let d_u32 = dir_count
            .checked_mul(4)
            .ok_or(V7Error::BadFormat("dir_count u32 overflow"))?;
        let parent_off = sec_dir.offset + 16;
        let seg_id_off = parent_off + d_u32;
        let subtree_end_off = seg_id_off + d_u32;
        let direct_refs_off = subtree_end_off + d_u32;
        let depth_off = direct_refs_off + d_u32;
        let flags_off = depth_off + dir_count;
        let meta_pad_end = depth_off
            + (dir_count * 2)
                .checked_next_multiple_of(4)
                .ok_or(V7Error::BadFormat("dir meta pad overflow"))?;
        let children_off_off = meta_pad_end;
        let children_off_bytes = (dir_count + 1)
            .checked_mul(4)
            .ok_or(V7Error::BadFormat("children_off overflow"))?;
        let children_ids_off = children_off_off + children_off_bytes;
        let children_ids_bytes = children_len
            .checked_mul(4)
            .ok_or(V7Error::BadFormat("children_ids overflow"))?;
        let segs_off = children_ids_off + children_ids_bytes;
        let sec_dir_end = sec_dir.offset + sec_dir.len;
        if segs_off > sec_dir_end {
            return Err(V7Error::BadFormat("SEC_DIR_TREE truncated"));
        }
        mmap.slice_pod::<u32>(parent_off, dir_count)
            .ok_or(V7Error::BadFormat("dir parent misaligned"))?;
        mmap.slice_pod::<u32>(seg_id_off, dir_count)
            .ok_or(V7Error::BadFormat("dir seg_id misaligned"))?;
        mmap.slice_pod::<u32>(subtree_end_off, dir_count)
            .ok_or(V7Error::BadFormat("dir subtree_end misaligned"))?;
        mmap.slice_pod::<u32>(direct_refs_off, dir_count)
            .ok_or(V7Error::BadFormat("dir direct_refs misaligned"))?;
        let children_offs = mmap
            .slice_pod::<u32>(children_off_off, dir_count + 1)
            .ok_or(V7Error::BadFormat("dir children_off misaligned"))?;
        if children_offs[0] != 0 || children_offs[dir_count] as usize != children_len {
            return Err(V7Error::BadFormat("dir children_off boundary mismatch"));
        }
        mmap.slice_pod::<u32>(children_ids_off, children_len)
            .ok_or(V7Error::BadFormat("dir children_ids misaligned"))?;
        let dir_segs = StringTableSpans::parse(&mmap, segs_off, sec_dir_end - segs_off, seg_count)?;
        let dir_tree = DirTreeSpans {
            dir_count,
            root_empty,
            root_slash,
            children_len,
            parent_off,
            seg_id_off,
            subtree_end_off,
            direct_refs_off,
            depth_off,
            flags_off,
            children_off_off,
            children_ids_off,
            segs: dir_segs,
        };

        let sec_ext = req_sec(SEC_EXTENSIONS, "missing SEC_EXTENSIONS")?;
        let extensions = StringTableSpans::parse(&mmap, sec_ext.offset, sec_ext.len, ext_count)?;

        let sec_raw = req_sec(SEC_RAW_PATHS, "missing SEC_RAW_PATHS")?;
        let raw_paths = StringTableSpans::parse(&mmap, sec_raw.offset, sec_raw.len, raw_path_count)?;

        // SEC_NAME_CSR
        let csr_span = req_sec(SEC_NAME_CSR, "missing SEC_NAME_CSR")?;
        if csr_span.len < 12 {
            return Err(V7Error::BadFormat("SEC_NAME_CSR too small"));
        }
        let csr_hdr = mmap
            .slice_bytes(csr_span.offset, 12)
            .ok_or(V7Error::BadFormat("csr hdr OOB"))?;
        let multi_pool_len = read_u32_le(csr_hdr, 0) as usize;
        let mixed_count = read_u32_le(csr_hdr, 4) as usize;
        let slots_off = 12usize;
        let slots_bytes = name_count
            .checked_mul(4)
            .ok_or(V7Error::BadFormat("csr slots overflow"))?;
        let multi_pool_off = slots_off
            .checked_add(slots_bytes)
            .ok_or(V7Error::BadFormat("csr multi_pool off overflow"))?;
        let multi_pool_bytes = multi_pool_len
            .checked_mul(4)
            .ok_or(V7Error::BadFormat("csr multi_pool len overflow"))?;
        let mixed_ids_off = multi_pool_off
            .checked_add(multi_pool_bytes)
            .ok_or(V7Error::BadFormat("csr mixed_ids off overflow"))?;
        let mixed_bytes = mixed_count
            .checked_mul(4)
            .ok_or(V7Error::BadFormat("csr mixed_count overflow"))?;
        let mixed_lens_off = mixed_ids_off
            .checked_add(mixed_bytes)
            .ok_or(V7Error::BadFormat("csr mixed_lens off overflow"))?;
        let csr_end = mixed_lens_off
            .checked_add(mixed_bytes)
            .ok_or(V7Error::BadFormat("csr end overflow"))?;
        if csr_end > csr_span.len {
            return Err(V7Error::BadFormat("SEC_NAME_CSR truncated"));
        }
        mmap.slice_pod::<u32>(csr_span.offset + slots_off, name_count)
            .ok_or(V7Error::BadFormat("csr slots misaligned"))?;
        mmap.slice_pod::<u32>(csr_span.offset + multi_pool_off, multi_pool_len)
            .ok_or(V7Error::BadFormat("csr multi_pool misaligned"))?;
        mmap.slice_pod::<u32>(csr_span.offset + mixed_ids_off, mixed_count)
            .ok_or(V7Error::BadFormat("csr mixed_ids misaligned"))?;
        mmap.slice_pod::<u32>(csr_span.offset + mixed_lens_off, mixed_count)
            .ok_or(V7Error::BadFormat("csr mixed_lens misaligned"))?;
        let csr = CsrSpans {
            span: csr_span,
            name_count,
            multi_pool_len,
            mixed_count,
            slots_off,
            multi_pool_off,
            mixed_ids_off,
            mixed_lens_off,
        };

        // SEC_NAME_META
        let name_meta_span = req_sec(SEC_NAME_META, "missing SEC_NAME_META")?;
        if name_meta_span.len < name_count * std::mem::size_of::<NameStaticMeta>() {
            return Err(V7Error::BadFormat("SEC_NAME_META truncated"));
        }
        mmap.slice_pod::<NameStaticMeta>(name_meta_span.offset, name_count)
            .ok_or(V7Error::BadFormat("SEC_NAME_META misaligned"))?;

        // SEC_COL_SIGS: [u32; 128] popcounts + [u16; 128] plane_slots + active planes
        let col_sigs_span = req_sec(SEC_COL_SIGS, "missing SEC_COL_SIGS")?;
        let col_sigs_planes_off = 512usize + 256usize;
        if col_sigs_span.len < col_sigs_planes_off {
            return Err(V7Error::BadFormat("SEC_COL_SIGS too small"));
        }
        mmap.slice_pod::<u32>(col_sigs_span.offset, 128)
            .ok_or(V7Error::BadFormat("col_sigs popcounts misaligned"))?;
        let plane_slots = mmap
            .slice_pod::<u16>(col_sigs_span.offset + 512, 128)
            .ok_or(V7Error::BadFormat("col_sigs plane_slots misaligned"))?;
        let mut active_planes = 0usize;
        for &slot in plane_slots {
            if slot != u16::MAX {
                if (slot as usize) >= 128 {
                    return Err(V7Error::BadFormat("col_sigs plane_slot OOB"));
                }
                active_planes = active_planes.max(slot as usize + 1);
            }
        }
        let planes_u64_count = active_planes
            .checked_mul(col_words)
            .ok_or(V7Error::BadFormat("col_sigs planes count overflow"))?;
        let planes_bytes = planes_u64_count
            .checked_mul(8)
            .ok_or(V7Error::BadFormat("col_sigs planes bytes overflow"))?;
        if col_sigs_planes_off + planes_bytes > col_sigs_span.len {
            return Err(V7Error::BadFormat("SEC_COL_SIGS truncated"));
        }
        mmap.slice_pod::<u64>(col_sigs_span.offset + col_sigs_planes_off, planes_u64_count)
            .ok_or(V7Error::BadFormat("col_sigs planes misaligned"))?;

        // SEC_RANKED_AUX
        let aux_span = req_sec(SEC_RANKED_AUX, "missing SEC_RANKED_AUX")?;
        if aux_span.len < 24 {
            return Err(V7Error::BadFormat("SEC_RANKED_AUX too small"));
        }
        let aux_hdr = mmap
            .slice_bytes(aux_span.offset, 24)
            .ok_or(V7Error::BadFormat("aux hdr OOB"))?;
        let empty_ext_count = read_u32_le(aux_hdr, 0) as usize;
        let ext_key_count = read_u32_le(aux_hdr, 4) as usize;
        let ext_ids_count = read_u32_le(aux_hdr, 8) as usize;
        let exact_count = read_u32_le(aux_hdr, 12) as usize;
        let anomaly_count = read_u32_le(aux_hdr, 16) as usize;
        let ext_keys_off = 24usize;
        let exact_hashes_off = ext_keys_off + ext_key_count * 8;
        let head_off_off = exact_hashes_off + exact_count * 4;
        let head_names_off = head_off_off + 257 * 4;
        let empty_ext_off = head_names_off + name_count * 4;
        let ext_off_count = ext_key_count + 1;
        let ext_off_off = empty_ext_off + empty_ext_count * 4;
        let ext_ids_off = ext_off_off + ext_off_count * 4;
        let exact_name_ids_off = ext_ids_off + ext_ids_count * 4;
        let anomalies_off = exact_name_ids_off + exact_count * 4;
        let aux_end = anomalies_off + anomaly_count * 4;
        if aux_end > aux_span.len {
            return Err(V7Error::BadFormat("SEC_RANKED_AUX truncated"));
        }
        mmap.slice_pod::<u64>(aux_span.offset + ext_keys_off, ext_key_count)
            .ok_or(V7Error::BadFormat("ext_keys misaligned"))?;
        mmap.slice_pod::<u32>(aux_span.offset + exact_hashes_off, exact_count)
            .ok_or(V7Error::BadFormat("exact_hashes misaligned"))?;
        let head_offs = mmap
            .slice_pod::<u32>(aux_span.offset + head_off_off, 257)
            .ok_or(V7Error::BadFormat("head_off misaligned"))?;
        if head_offs[0] != 0 || head_offs[256] as usize != name_count {
            return Err(V7Error::BadFormat("head_off boundary mismatch"));
        }
        mmap.slice_pod::<u32>(aux_span.offset + head_names_off, name_count)
            .ok_or(V7Error::BadFormat("head_names misaligned"))?;
        mmap.slice_pod::<u32>(aux_span.offset + empty_ext_off, empty_ext_count)
            .ok_or(V7Error::BadFormat("empty_ext misaligned"))?;
        let ext_offs = mmap
            .slice_pod::<u32>(aux_span.offset + ext_off_off, ext_off_count)
            .ok_or(V7Error::BadFormat("ext_off misaligned"))?;
        if ext_offs[0] != 0 || ext_offs[ext_key_count] as usize != ext_ids_count {
            return Err(V7Error::BadFormat("ext_off boundary mismatch"));
        }
        mmap.slice_pod::<u32>(aux_span.offset + ext_ids_off, ext_ids_count)
            .ok_or(V7Error::BadFormat("ext_ids misaligned"))?;
        mmap.slice_pod::<u32>(aux_span.offset + exact_name_ids_off, exact_count)
            .ok_or(V7Error::BadFormat("exact_name_ids misaligned"))?;
        mmap.slice_pod::<u32>(aux_span.offset + anomalies_off, anomaly_count)
            .ok_or(V7Error::BadFormat("anomalies misaligned"))?;

        let ranked_aux = RankedAuxSpans {
            span: aux_span,
            name_count,
            empty_ext_count,
            ext_key_count,
            ext_ids_count,
            exact_count,
            anomaly_count,
            ext_keys_off,
            exact_hashes_off,
            head_off_off,
            head_names_off,
            empty_ext_off,
            ext_off_off,
            ext_ids_off,
            exact_name_ids_off,
            anomalies_off,
        };

        let checkpoint = if cp_event_id != 0 {
            Some((cp_event_id, cp_fingerprint))
        } else {
            None
        };

        Ok(Self {
            mmap,
            checkpoint,
            snapshot_span,
            data_sections: [
                (SEC_HOT_RECORDS, hot_span),
                (SEC_REC_SIZE, col_size.span),
                (SEC_REC_MODIFIED, col_modified.span),
                (SEC_REC_CREATED, col_created.span),
                (SEC_NAMES, sec_names),
                (SEC_FOLDED_NAMES, sec_folded),
                (SEC_DIR_TREE, sec_dir),
                (SEC_EXTENSIONS, sec_ext),
                (SEC_RAW_PATHS, sec_raw),
                (SEC_NAME_CSR, csr_span),
                (SEC_NAME_META, name_meta_span),
                (SEC_COL_SIGS, col_sigs_span),
                (SEC_RANKED_AUX, aux_span),
            ],
            record_count,
            name_count,
            dir_count,
            ext_count,
            raw_path_count,
            col_words,
            hot_span,
            hot_is_wide,
            hot_path_off,
            hot_ext_flags_off,
            col_size,
            col_modified,
            col_created,
            names,
            folded,
            dir_tree,
            extensions,
            raw_paths,
            csr,
            name_meta_span,
            col_sigs_span,
            col_sigs_planes_off,
            col_sigs_active_planes: active_planes,
            ranked_aux,
        })
    }

    #[inline]
    pub(crate) fn mmap_bytes_len(&self) -> usize {
        self.mmap.len()
    }

    /// 当运行期增量层为空时直接流式复用已对齐的不可变数据段，仅重写头/目录表/快照/尾校验。
    pub(crate) fn write_clean_copy<W: Write>(
        &self,
        writer: &mut W,
        checkpoint: Option<(u64, u64)>,
        scope_snapshot_json: Option<&[u8]>,
    ) -> Result<(), V7Error> {
        let has_snapshot = scope_snapshot_json.is_some();
        let section_count = if has_snapshot { 14 } else { 13 };
        let mut cursor = align8_len(HEADER_SIZE + section_count * TOC_ENTRY_SIZE);
        let mut toc: [(u32, usize, usize); 14] = [(0, 0, 0); 14];
        let mut toc_len = 0usize;

        if let Some(snap) = scope_snapshot_json {
            toc[toc_len] = (SEC_SCOPE_SNAPSHOT, cursor, snap.len());
            toc_len += 1;
            cursor += align8_len(snap.len());
        }
        for &(tag, span) in &self.data_sections {
            toc[toc_len] = (tag, cursor, span.len);
            toc_len += 1;
            cursor += align8_len(span.len);
        }

        let total_file_size = (cursor + FOOTER_SIZE) as u64;
        let (cp_event_id, cp_fp) = checkpoint.unwrap_or((0, 0));
        let flags = (if has_snapshot { HEADER_FLAG_HAS_SNAPSHOT } else { 0 })
            | (if self.hot_is_wide {
                HEADER_FLAG_WIDE_HOT_RECORDS
            } else {
                0
            });
        let mut hdr = [0u8; HEADER_SIZE];
        hdr[0..4].copy_from_slice(CACHE_MAGIC);
        hdr[4..8].copy_from_slice(&CACHE_VERSION_MMAP_V7.to_le_bytes());
        hdr[8..16].copy_from_slice(&cp_event_id.to_le_bytes());
        hdr[16..24].copy_from_slice(&cp_fp.to_le_bytes());
        hdr[24..28].copy_from_slice(&(toc_len as u32).to_le_bytes());
        hdr[28..32].copy_from_slice(&flags.to_le_bytes());
        hdr[32..36].copy_from_slice(&(self.record_count as u32).to_le_bytes());
        hdr[36..40].copy_from_slice(&(self.name_count as u32).to_le_bytes());
        hdr[40..44].copy_from_slice(&(self.dir_count as u32).to_le_bytes());
        hdr[44..48].copy_from_slice(&(self.ext_count as u32).to_le_bytes());
        hdr[48..52].copy_from_slice(&(self.raw_path_count as u32).to_le_bytes());
        hdr[52..56].copy_from_slice(&(self.col_words as u32).to_le_bytes());
        hdr[56..64].copy_from_slice(&total_file_size.to_le_bytes());

        let mut toc_bytes = Vec::with_capacity(toc_len * TOC_ENTRY_SIZE);
        for &(tag, off, len) in &toc[..toc_len] {
            toc_bytes.extend_from_slice(&tag.to_le_bytes());
            toc_bytes.extend_from_slice(&0u32.to_le_bytes());
            toc_bytes.extend_from_slice(&(off as u64).to_le_bytes());
            toc_bytes.extend_from_slice(&(len as u64).to_le_bytes());
        }
        let header_toc_hash = fnv1a_32_header_toc(&hdr, &toc_bytes);

        writer.write_all(&hdr)?;
        writer.write_all(&toc_bytes)?;
        let after_toc = HEADER_SIZE + toc_bytes.len();
        let first_off = toc[0].1;
        if first_off > after_toc {
            write_zero_pad(writer, first_off - after_toc)?;
        }

        if let Some(snap) = scope_snapshot_json {
            writer.write_all(snap)?;
            write_zero_pad(writer, align8_len(snap.len()) - snap.len())?;
        }
        for &(_tag, span) in &self.data_sections {
            let bytes = self
                .mmap
                .slice_bytes(span.offset, span.len)
                .ok_or(V7Error::BadFormat("clean copy section OOB"))?;
            writer.write_all(bytes)?;
            write_zero_pad(writer, align8_len(span.len) - span.len)?;
        }

        writer.write_all(FOOTER_MAGIC)?;
        writer.write_all(&header_toc_hash.to_le_bytes())?;
        Ok(())
    }

}
