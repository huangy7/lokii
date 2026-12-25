use super::*;

/// 供 `CompactIndex` 生成分段 v7 缓存的紧凑输入视图。
pub(crate) struct V7WritePayload<'a> {
    pub(crate) checkpoint: Option<(u64, u64)>,
    pub(crate) scope_snapshot_json: Option<&'a [u8]>,
    pub(crate) record_count: u32,
    pub(crate) name_count: u32,
    pub(crate) dir_count: u32,
    pub(crate) ext_count: u32,
    pub(crate) raw_path_count: u32,
    pub(crate) col_words: u32,
    // Hot
    pub(crate) hot_packed: Option<&'a [u64]>,
    pub(crate) hot_name: &'a [u32],
    pub(crate) hot_path: &'a [u32],
    pub(crate) hot_ext_flags: &'a [u32],
    // Cold
    pub(crate) size_lo: &'a [u32],
    pub(crate) size_ov_ords: &'a [u32],
    pub(crate) size_ov_vals: &'a [u64],
    pub(crate) modified_lo: &'a [u32],
    pub(crate) modified_ov_ords: &'a [u32],
    pub(crate) modified_ov_vals: &'a [u64],
    pub(crate) created_lo: &'a [u32],
    pub(crate) created_ov_ords: &'a [u32],
    pub(crate) created_ov_vals: &'a [u64],
    // Strings
    pub(crate) names: &'a [&'a str],
    pub(crate) folded_ids: &'a [u32],
    pub(crate) folded_strs: &'a [&'a str],
    // DirTree in DFS preorder
    pub(crate) dir_root_empty: Option<u32>,
    pub(crate) dir_root_slash: Option<u32>,
    pub(crate) dir_parent: &'a [u32],
    pub(crate) dir_seg_id: &'a [u32],
    pub(crate) dir_subtree_end: &'a [u32],
    pub(crate) dir_direct_refs: &'a [u32],
    pub(crate) dir_depth: &'a [u8],
    pub(crate) dir_flags: &'a [u8],
    pub(crate) dir_children_off: &'a [u32],
    pub(crate) dir_children_ids: &'a [u32],
    pub(crate) dir_segs: &'a [&'a str],
    // Ext & RawPaths
    pub(crate) exts: &'a [&'a str],
    pub(crate) raw_paths: &'a [&'a str],
    // CSR
    pub(crate) csr_slots: &'a [u32],
    pub(crate) csr_multi_pool: &'a [u32],
    pub(crate) csr_mixed_ids: &'a [u32],
    pub(crate) csr_mixed_lens: &'a [u32],
    // NameMeta & ColSigs
    pub(crate) name_meta: &'a [NameStaticMeta],
    pub(crate) col_popcounts: &'a [u32; 128],
    pub(crate) col_plane_slots: &'a [u16; 128],
    pub(crate) col_planes: &'a [u64],
    // RankedAux
    pub(crate) head_off: &'a [u32; 257],
    pub(crate) head_names: &'a [u32],
    pub(crate) empty_ext_names: &'a [u32],
    pub(crate) ext_keys: &'a [u64],
    pub(crate) ext_off: &'a [u32],
    pub(crate) ext_ids: &'a [u32],
    pub(crate) exact_hashes: &'a [u32],
    pub(crate) exact_name_ids: &'a [u32],
    pub(crate) anomalies: &'a [u32],
}

struct StrTableMeasure {
    offsets: Vec<u32>,
    data_bytes: usize,
}

fn measure_str_table(strs: &[&str]) -> Result<StrTableMeasure, V7Error> {
    let mut offsets = Vec::with_capacity(strs.len() + 1);
    offsets.push(0u32);
    let mut total = 0usize;
    for &s in strs {
        total = total
            .checked_add(s.len())
            .ok_or(V7Error::InvalidIndex(IndexError::IdOverflow))?;
        let off = u32::try_from(total)
            .map_err(|_| V7Error::InvalidIndex(IndexError::IdOverflow))?;
        offsets.push(off);
    }
    Ok(StrTableMeasure {
        offsets,
        data_bytes: total,
    })
}

fn cold_col_byte_len(record_count: usize, ov_count: usize) -> usize {
    let before_vals = record_count * 4 + 8 + ov_count * 4;
    let vals_off = align8_len(before_vals);
    vals_off + ov_count * 8
}

fn write_cold_col<W: Write>(
    writer: &mut W,
    lo: &[u32],
    ov_ords: &[u32],
    ov_vals: &[u64],
) -> Result<(), V7Error> {
    write_u32_slice(writer, lo)?;
    let ov_count = u32::try_from(ov_ords.len())
        .map_err(|_| V7Error::InvalidIndex(IndexError::IdOverflow))?;
    writer.write_all(&ov_count.to_le_bytes())?;
    writer.write_all(&0u32.to_le_bytes())?;
    write_u32_slice(writer, ov_ords)?;
    let before_vals = lo.len() * 4 + 8 + ov_ords.len() * 4;
    let padded = align8_len(before_vals);
    if padded > before_vals {
        writer.write_all(&[0u8; 8][..padded - before_vals])?;
    }
    write_u64_slice(writer, ov_vals)?;
    Ok(())
}

pub(crate) fn stream_v7_payload<W: Write>(
    writer: &mut W,
    p: &V7WritePayload<'_>,
) -> Result<(), V7Error> {
    let rec_n = p.record_count as usize;
    let name_n = p.name_count as usize;
    let dir_n = p.dir_count as usize;

    let names_m = measure_str_table(p.names)?;
    let folded_m = measure_str_table(p.folded_strs)?;
    let segs_m = measure_str_table(p.dir_segs)?;
    let exts_m = measure_str_table(p.exts)?;
    let raws_m = measure_str_table(p.raw_paths)?;

    let mut toc: [(u32, usize, usize); 14] = [(0, 0, 0); 14];
    let mut toc_len = 0usize;

    let has_snapshot = p.scope_snapshot_json.is_some();
    let section_count = if has_snapshot { 14 } else { 13 };
    let mut cursor = align8_len(HEADER_SIZE + section_count * TOC_ENTRY_SIZE);

    let mut push_sec = |tag: u32, raw_len: usize| {
        let aligned_len = align8_len(raw_len);
        toc[toc_len] = (tag, cursor, raw_len);
        toc_len += 1;
        cursor += aligned_len;
    };

    if let Some(snap) = p.scope_snapshot_json {
        push_sec(SEC_SCOPE_SNAPSHOT, snap.len());
    }
    let hot_raw_len = if p.hot_packed.is_some() {
        rec_n * 8
    } else {
        rec_n * 12
    };
    push_sec(SEC_HOT_RECORDS, hot_raw_len);
    push_sec(SEC_REC_SIZE, cold_col_byte_len(rec_n, p.size_ov_ords.len()));
    push_sec(
        SEC_REC_MODIFIED,
        cold_col_byte_len(rec_n, p.modified_ov_ords.len()),
    );
    push_sec(
        SEC_REC_CREATED,
        cold_col_byte_len(rec_n, p.created_ov_ords.len()),
    );
    push_sec(SEC_NAMES, names_m.offsets.len() * 4 + names_m.data_bytes);
    push_sec(
        SEC_FOLDED_NAMES,
        8 + p.folded_ids.len() * 4 + folded_m.offsets.len() * 4 + folded_m.data_bytes,
    );
    let dir_meta_bytes = (dir_n * 2).next_multiple_of(4);
    let dir_len = 16
        + dir_n * 16
        + dir_meta_bytes
        + p.dir_children_off.len() * 4
        + p.dir_children_ids.len() * 4
        + segs_m.offsets.len() * 4
        + segs_m.data_bytes;
    push_sec(SEC_DIR_TREE, dir_len);
    push_sec(SEC_EXTENSIONS, exts_m.offsets.len() * 4 + exts_m.data_bytes);
    push_sec(SEC_RAW_PATHS, raws_m.offsets.len() * 4 + raws_m.data_bytes);
    let csr_len = 12
        + name_n * 4
        + p.csr_multi_pool.len() * 4
        + p.csr_mixed_ids.len() * 4
        + p.csr_mixed_lens.len() * 4;
    push_sec(SEC_NAME_CSR, csr_len);
    push_sec(SEC_NAME_META, name_n * std::mem::size_of::<NameStaticMeta>());
    push_sec(SEC_COL_SIGS, 768 + p.col_planes.len() * 8);
    let ranked_aux_len = 24
        + p.ext_keys.len() * 8
        + p.exact_hashes.len() * 4
        + p.head_off.len() * 4
        + p.head_names.len() * 4
        + p.empty_ext_names.len() * 4
        + p.ext_off.len() * 4
        + p.ext_ids.len() * 4
        + p.exact_name_ids.len() * 4
        + p.anomalies.len() * 4;
    push_sec(SEC_RANKED_AUX, ranked_aux_len);

    let total_file_size = (cursor + FOOTER_SIZE) as u64;

    // 1. Header (64 bytes)
    let (cp_event_id, cp_fp) = p.checkpoint.unwrap_or((0, 0));
    let flags = (if has_snapshot { HEADER_FLAG_HAS_SNAPSHOT } else { 0 })
        | (if p.hot_packed.is_none() {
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
    hdr[32..36].copy_from_slice(&p.record_count.to_le_bytes());
    hdr[36..40].copy_from_slice(&p.name_count.to_le_bytes());
    hdr[40..44].copy_from_slice(&p.dir_count.to_le_bytes());
    hdr[44..48].copy_from_slice(&p.ext_count.to_le_bytes());
    hdr[48..52].copy_from_slice(&p.raw_path_count.to_le_bytes());
    hdr[52..56].copy_from_slice(&p.col_words.to_le_bytes());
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

    // 2. Stream sections in TOC order
    if let Some(snap) = p.scope_snapshot_json {
        writer.write_all(snap)?;
        write_zero_pad(writer, align8_len(snap.len()) - snap.len())?;
    }

    // SEC_HOT_RECORDS
    if let Some(packed) = p.hot_packed {
        write_u64_slice(writer, packed)?;
    } else {
        write_u32_slice(writer, p.hot_name)?;
        write_u32_slice(writer, p.hot_path)?;
        write_u32_slice(writer, p.hot_ext_flags)?;
        write_zero_pad(writer, align8_len(hot_raw_len) - hot_raw_len)?;
    }

    // Cold cols
    write_cold_col(writer, p.size_lo, p.size_ov_ords, p.size_ov_vals)?;
    let s_raw = cold_col_byte_len(rec_n, p.size_ov_ords.len());
    write_zero_pad(writer, align8_len(s_raw) - s_raw)?;

    write_cold_col(writer, p.modified_lo, p.modified_ov_ords, p.modified_ov_vals)?;
    let m_raw = cold_col_byte_len(rec_n, p.modified_ov_ords.len());
    write_zero_pad(writer, align8_len(m_raw) - m_raw)?;

    write_cold_col(writer, p.created_lo, p.created_ov_ords, p.created_ov_vals)?;
    let c_raw = cold_col_byte_len(rec_n, p.created_ov_ords.len());
    write_zero_pad(writer, align8_len(c_raw) - c_raw)?;

    // SEC_NAMES
    write_u32_slice(writer, &names_m.offsets)?;
    write_str_slice_bytes(writer, p.names)?;
    let n_raw = names_m.offsets.len() * 4 + names_m.data_bytes;
    write_zero_pad(writer, align8_len(n_raw) - n_raw)?;

    // SEC_FOLDED_NAMES
    let f_count = u32::try_from(p.folded_ids.len())
        .map_err(|_| V7Error::InvalidIndex(IndexError::IdOverflow))?;
    writer.write_all(&f_count.to_le_bytes())?;
    writer.write_all(&0u32.to_le_bytes())?;
    write_u32_slice(writer, p.folded_ids)?;
    write_u32_slice(writer, &folded_m.offsets)?;
    write_str_slice_bytes(writer, p.folded_strs)?;
    let f_raw = 8 + p.folded_ids.len() * 4 + folded_m.offsets.len() * 4 + folded_m.data_bytes;
    write_zero_pad(writer, align8_len(f_raw) - f_raw)?;

    // SEC_DIR_TREE
    let r_empty = p.dir_root_empty.unwrap_or(DIR_NONE);
    let r_slash = p.dir_root_slash.unwrap_or(DIR_NONE);
    let c_len = u32::try_from(p.dir_children_ids.len())
        .map_err(|_| V7Error::InvalidIndex(IndexError::IdOverflow))?;
    let s_len = u32::try_from(p.dir_segs.len())
        .map_err(|_| V7Error::InvalidIndex(IndexError::IdOverflow))?;
    writer.write_all(&r_empty.to_le_bytes())?;
    writer.write_all(&r_slash.to_le_bytes())?;
    writer.write_all(&c_len.to_le_bytes())?;
    writer.write_all(&s_len.to_le_bytes())?;
    write_u32_slice(writer, p.dir_parent)?;
    write_u32_slice(writer, p.dir_seg_id)?;
    write_u32_slice(writer, p.dir_subtree_end)?;
    write_u32_slice(writer, p.dir_direct_refs)?;
    writer.write_all(p.dir_depth)?;
    writer.write_all(p.dir_flags)?;
    if dir_meta_bytes > dir_n * 2 {
        write_zero_pad(writer, dir_meta_bytes - dir_n * 2)?;
    }
    write_u32_slice(writer, p.dir_children_off)?;
    write_u32_slice(writer, p.dir_children_ids)?;
    write_u32_slice(writer, &segs_m.offsets)?;
    write_str_slice_bytes(writer, p.dir_segs)?;
    write_zero_pad(writer, align8_len(dir_len) - dir_len)?;

    // SEC_EXTENSIONS
    write_u32_slice(writer, &exts_m.offsets)?;
    write_str_slice_bytes(writer, p.exts)?;
    let e_raw = exts_m.offsets.len() * 4 + exts_m.data_bytes;
    write_zero_pad(writer, align8_len(e_raw) - e_raw)?;

    // SEC_RAW_PATHS
    write_u32_slice(writer, &raws_m.offsets)?;
    write_str_slice_bytes(writer, p.raw_paths)?;
    let w_raw = raws_m.offsets.len() * 4 + raws_m.data_bytes;
    write_zero_pad(writer, align8_len(w_raw) - w_raw)?;

    // SEC_NAME_CSR
    let mp_len_u32 = u32::try_from(p.csr_multi_pool.len())
        .map_err(|_| V7Error::InvalidIndex(IndexError::IdOverflow))?;
    let mx_cnt_u32 = u32::try_from(p.csr_mixed_ids.len())
        .map_err(|_| V7Error::InvalidIndex(IndexError::IdOverflow))?;
    writer.write_all(&mp_len_u32.to_le_bytes())?;
    writer.write_all(&mx_cnt_u32.to_le_bytes())?;
    writer.write_all(&0u32.to_le_bytes())?;
    write_u32_slice(writer, p.csr_slots)?;
    write_u32_slice(writer, p.csr_multi_pool)?;
    write_u32_slice(writer, p.csr_mixed_ids)?;
    write_u32_slice(writer, p.csr_mixed_lens)?;
    write_zero_pad(writer, align8_len(csr_len) - csr_len)?;

    // SEC_NAME_META
    let meta_bytes = unsafe {
        std::slice::from_raw_parts(
            p.name_meta.as_ptr() as *const u8,
            p.name_meta.len() * std::mem::size_of::<NameStaticMeta>(),
        )
    };
    writer.write_all(meta_bytes)?;
    write_zero_pad(writer, align8_len(meta_bytes.len()) - meta_bytes.len())?;

    // SEC_COL_SIGS
    write_u32_slice(writer, p.col_popcounts)?;
    let mut slots_bytes = [0u8; 256];
    for (idx, &slot) in p.col_plane_slots.iter().enumerate() {
        slots_bytes[idx * 2..idx * 2 + 2].copy_from_slice(&slot.to_le_bytes());
    }
    writer.write_all(&slots_bytes)?;
    write_u64_slice(writer, p.col_planes)?;
    let sig_raw = 768 + p.col_planes.len() * 8;
    write_zero_pad(writer, align8_len(sig_raw) - sig_raw)?;

    // SEC_RANKED_AUX
    let empty_ext_c = p.empty_ext_names.len() as u32;
    let ext_key_c = p.ext_keys.len() as u32;
    let ext_ids_c = p.ext_ids.len() as u32;
    let exact_c = p.exact_hashes.len() as u32;
    let anomaly_c = p.anomalies.len() as u32;
    writer.write_all(&empty_ext_c.to_le_bytes())?;
    writer.write_all(&ext_key_c.to_le_bytes())?;
    writer.write_all(&ext_ids_c.to_le_bytes())?;
    writer.write_all(&exact_c.to_le_bytes())?;
    writer.write_all(&anomaly_c.to_le_bytes())?;
    writer.write_all(&0u32.to_le_bytes())?;
    write_u64_slice(writer, p.ext_keys)?;
    write_u32_slice(writer, p.exact_hashes)?;
    write_u32_slice(writer, p.head_off)?;
    write_u32_slice(writer, p.head_names)?;
    write_u32_slice(writer, p.empty_ext_names)?;
    write_u32_slice(writer, p.ext_off)?;
    write_u32_slice(writer, p.ext_ids)?;
    write_u32_slice(writer, p.exact_name_ids)?;
    write_u32_slice(writer, p.anomalies)?;
    write_zero_pad(writer, align8_len(ranked_aux_len) - ranked_aux_len)?;

    // 3. Footer (8 bytes)
    writer.write_all(FOOTER_MAGIC)?;
    writer.write_all(&header_toc_hash.to_le_bytes())?;
    Ok(())
}

