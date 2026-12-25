use super::*;

impl MmapV7Base {
    // --- 目录树只读零拷贝原语 ---

    #[inline(always)]
    pub(super) fn dir_parents(&self) -> &[u32] {
        unsafe {
            self.mmap
                .slice_pod_unchecked::<u32>(self.dir_tree.parent_off, self.dir_tree.dir_count)
        }
    }

    #[inline(always)]
    pub(super) fn dir_seg_ids(&self) -> &[u32] {
        unsafe {
            self.mmap
                .slice_pod_unchecked::<u32>(self.dir_tree.seg_id_off, self.dir_tree.dir_count)
        }
    }

    #[inline(always)]
    pub(super) fn dir_subtree_ends(&self) -> &[u32] {
        unsafe {
            self.mmap
                .slice_pod_unchecked::<u32>(self.dir_tree.subtree_end_off, self.dir_tree.dir_count)
        }
    }

    #[inline(always)]
    pub(super) fn dir_direct_refs_slice(&self) -> &[u32] {
        unsafe {
            self.mmap
                .slice_pod_unchecked::<u32>(self.dir_tree.direct_refs_off, self.dir_tree.dir_count)
        }
    }

    #[inline(always)]
    pub(super) fn dir_depths(&self) -> &[u8] {
        unsafe {
            self.mmap
                .slice_bytes_unchecked(self.dir_tree.depth_off, self.dir_tree.dir_count)
        }
    }

    #[inline(always)]
    pub(super) fn dir_flags(&self) -> &[u8] {
        unsafe {
            self.mmap
                .slice_bytes_unchecked(self.dir_tree.flags_off, self.dir_tree.dir_count)
        }
    }

    #[inline(always)]
    pub(super) fn dir_children_offs(&self) -> &[u32] {
        unsafe {
            self.mmap.slice_pod_unchecked::<u32>(
                self.dir_tree.children_off_off,
                self.dir_tree.dir_count + 1,
            )
        }
    }

    #[inline(always)]
    pub(super) fn dir_children_ids(&self) -> &[u32] {
        unsafe {
            self.mmap.slice_pod_unchecked::<u32>(
                self.dir_tree.children_ids_off,
                self.dir_tree.children_len,
            )
        }
    }

    #[inline]
    pub(super) fn dir_seg_str(&self, dir_id: u32) -> &str {
        let seg_ids = self.dir_seg_ids();
        let Some(&sid) = seg_ids.get(dir_id as usize) else {
            return "";
        };
        if sid == DIR_NONE {
            return "";
        }
        self.dir_tree.segs.get(&self.mmap, sid as usize).unwrap_or("")
    }

    #[inline]
    pub(crate) fn dir_direct_refs(&self, dir_id: u32) -> usize {
        self.dir_direct_refs_slice()
            .get(dir_id as usize)
            .copied()
            .unwrap_or(0) as usize
    }

    #[inline]
    pub(crate) fn dir_meta(&self, dir_id: u32) -> Option<(usize, bool)> {
        let idx = dir_id as usize;
        if idx >= self.dir_tree.dir_count {
            return None;
        }
        let flags = self.dir_flags()[idx];
        if (flags & DIR_FLAG_LIVE) == 0 {
            return None;
        }
        let depth = self.dir_depths()[idx] as usize;
        Some((depth, (flags & DIR_FLAG_HIDDEN) != 0))
    }

    pub(crate) fn dir_format_node_into(&self, dir_id: u32, out: &mut String) {
        let parents = self.dir_parents();
        let seg_ids = self.dir_seg_ids();
        let flags = self.dir_flags();
        let mut cur_id = dir_id;
        let mut segs: [u32; 64] = [DIR_NONE; 64];
        let mut seg_len = 0usize;
        let mut extra: Vec<u32> = Vec::new();
        let mut has_leading_slash = false;

        loop {
            let idx = cur_id as usize;
            if idx >= self.dir_tree.dir_count || (flags[idx] & DIR_FLAG_LIVE) == 0 {
                break;
            }
            let parent = parents[idx];
            if parent == DIR_NONE {
                has_leading_slash = (flags[idx] & DIR_FLAG_ROOT_SLASH) != 0;
                break;
            }
            let sid = seg_ids[idx];
            if extra.is_empty() && seg_len < segs.len() {
                segs[seg_len] = sid;
                seg_len += 1;
            } else {
                if extra.is_empty() {
                    extra.extend_from_slice(&segs[..seg_len]);
                }
                extra.push(sid);
            }
            cur_id = parent;
        }

        if has_leading_slash {
            out.push('/');
        }
        let iter: &[u32] = if extra.is_empty() {
            &segs[..seg_len]
        } else {
            &extra
        };
        for &sid in iter.iter().rev() {
            if let Some(seg) = self.dir_tree.segs.get(&self.mmap, sid as usize) {
                out.push_str(seg);
                out.push('/');
            }
        }
    }

    pub(crate) fn dir_format_into_stack_or_heap<const N: usize>(
        &self,
        dir_id: u32,
        out: &mut StackOrHeapPath<N>,
    ) {
        let parents = self.dir_parents();
        let seg_ids = self.dir_seg_ids();
        let flags = self.dir_flags();
        let mut cur_id = dir_id;
        let mut segs: [u32; 64] = [DIR_NONE; 64];
        let mut seg_len = 0usize;
        let mut extra: Vec<u32> = Vec::new();
        let mut has_leading_slash = false;

        loop {
            let idx = cur_id as usize;
            if idx >= self.dir_tree.dir_count || (flags[idx] & DIR_FLAG_LIVE) == 0 {
                break;
            }
            let parent = parents[idx];
            if parent == DIR_NONE {
                has_leading_slash = (flags[idx] & DIR_FLAG_ROOT_SLASH) != 0;
                break;
            }
            let sid = seg_ids[idx];
            if extra.is_empty() && seg_len < segs.len() {
                segs[seg_len] = sid;
                seg_len += 1;
            } else {
                if extra.is_empty() {
                    extra.extend_from_slice(&segs[..seg_len]);
                }
                extra.push(sid);
            }
            cur_id = parent;
        }

        if has_leading_slash {
            out.push_str("/");
        }
        let iter: &[u32] = if extra.is_empty() {
            &segs[..seg_len]
        } else {
            &extra
        };
        for &sid in iter.iter().rev() {
            if let Some(seg) = self.dir_tree.segs.get(&self.mmap, sid as usize) {
                out.push_str(seg);
                out.push_str("/");
            }
        }
    }

    pub(crate) fn dir_equals_bytes(&self, dir_id: u32, target: &[u8]) -> bool {
        let parents = self.dir_parents();
        let seg_ids = self.dir_seg_ids();
        let flags = self.dir_flags();
        let mut idx = dir_id as usize;
        if idx >= self.dir_tree.dir_count || (flags[idx] & DIR_FLAG_LIVE) == 0 {
            return false;
        }
        if parents[idx] == DIR_NONE {
            return if (flags[idx] & DIR_FLAG_ROOT_SLASH) != 0 {
                target == b"/"
            } else {
                target.is_empty()
            };
        }
        let mut rem = target;
        while parents[idx] != DIR_NONE {
            let Some(stripped) = rem.strip_suffix(b"/") else {
                return false;
            };
            let Some(seg) = self.dir_tree.segs.get(&self.mmap, seg_ids[idx] as usize) else {
                return false;
            };
            let Some(next_rem) = stripped.strip_suffix(seg.as_bytes()) else {
                return false;
            };
            rem = next_rem;
            idx = parents[idx] as usize;
            if idx >= self.dir_tree.dir_count || (flags[idx] & DIR_FLAG_LIVE) == 0 {
                return false;
            }
        }
        if (flags[idx] & DIR_FLAG_ROOT_SLASH) != 0 {
            rem == b"/"
        } else {
            rem.is_empty()
        }
    }

    pub(crate) fn dir_starts_with_bytes(&self, dir_id: u32, prefix: &[u8]) -> bool {
        if prefix.len() <= 256 {
            let parents = self.dir_parents();
            let seg_ids = self.dir_seg_ids();
            let flags = self.dir_flags();
            let mut segs: [u32; 64] = [DIR_NONE; 64];
            let mut seg_len = 0usize;
            let mut cur_id = dir_id;
            let mut stack = StackStrBuf::<256>::new();
            let mut overflow = false;
            let mut has_leading_slash = false;
            loop {
                let idx = cur_id as usize;
                if idx >= self.dir_tree.dir_count || (flags[idx] & DIR_FLAG_LIVE) == 0 {
                    overflow = true;
                    break;
                }
                if parents[idx] == DIR_NONE {
                    has_leading_slash = (flags[idx] & DIR_FLAG_ROOT_SLASH) != 0;
                    break;
                }
                if seg_len >= segs.len() {
                    overflow = true;
                    break;
                }
                segs[seg_len] = seg_ids[idx];
                seg_len += 1;
                cur_id = parents[idx];
            }
            if !overflow && (!has_leading_slash || stack.push_bytes(b"/")) {
                let mut ok = true;
                for &sid in segs[..seg_len].iter().rev() {
                    let Some(seg) = self.dir_tree.segs.get(&self.mmap, sid as usize) else {
                        ok = false;
                        break;
                    };
                    if !stack.push_bytes(seg.as_bytes()) || !stack.push_bytes(b"/") {
                        ok = false;
                        break;
                    }
                }
                if ok {
                    return stack.as_bytes().starts_with(prefix);
                }
            }
        }
        let mut buf = String::new();
        self.dir_format_node_into(dir_id, &mut buf);
        buf.as_bytes().starts_with(prefix)
    }

    pub(crate) fn dir_find_node(&self, parent: &str) -> Option<u32> {
        let starts_slash = parent.starts_with('/');
        let mut cur = if starts_slash {
            self.dir_tree.root_slash?
        } else {
            self.dir_tree.root_empty?
        };
        let children_offs = self.dir_children_offs();
        let children_ids = self.dir_children_ids();
        if !(parent.is_empty() || parent == "/") {
            let without_leading = parent.strip_prefix('/').unwrap_or(parent);
            let body = without_leading.strip_suffix('/').unwrap_or(without_leading);
            for seg in body.split('/') {
                let c_start = *children_offs.get(cur as usize)? as usize;
                let c_end = *children_offs.get(cur as usize + 1)? as usize;
                let children = children_ids.get(c_start..c_end)?;
                if children.is_empty() {
                    return None;
                }
                let folded_seg = crate::cjk::fold_cow(seg);
                let pos = children.partition_point(|&cid| {
                    cmp_seg_against_folded(self.dir_seg_str(cid), folded_seg.as_ref())
                        == Ordering::Less
                });
                let mut found = None;
                for &cid in &children[pos..] {
                    let cseg = self.dir_seg_str(cid);
                    if cseg == seg {
                        found = Some(cid);
                        break;
                    }
                    if cmp_seg_against_folded(cseg, folded_seg.as_ref()) != Ordering::Equal {
                        break;
                    }
                }
                cur = found?;
            }
        }
        Some(cur)
    }

    pub(crate) fn dir_find_live(&self, parent: &str) -> Option<u32> {
        let cur = self.dir_find_node(parent)?;
        let flag = *self.dir_flags().get(cur as usize)?;
        ((flag & DIR_FLAG_LIVE) != 0).then_some(cur)
    }

    /// 精确大小写匹配目录前缀（须以 `/` 开头且不含 `//`），返回其在 DFS 序中的连续区间 `[start, end)`。
    /// 即使目标节点自身 `DIR_FLAG_LIVE == 0`（仅含更深层后代目录），也会返回完整子树范围。
    pub(crate) fn dir_find_exact_subtree_range(&self, prefix: &str) -> Option<(u32, u32)> {
        if !prefix.starts_with('/') || prefix.contains("//") {
            return None;
        }
        let node = self.dir_find_node(prefix)?;
        let end = *self.dir_subtree_ends().get(node as usize)?;
        (end > node).then_some((node, end))
    }

    pub(crate) fn dir_find_subtree_ranges_folded(&self, folded_abs_prefix: &str) -> Vec<DirSubtreeRange> {
        let mut out = Vec::new();
        if !folded_abs_prefix.starts_with('/') {
            return out;
        }
        let Some(root_dfs) = self.dir_tree.root_slash else {
            return out;
        };
        let subtree_ends = self.dir_subtree_ends();
        let rem = &folded_abs_prefix[1..];
        if rem.is_empty() {
            out.push(DirSubtreeRange {
                dfs_start: root_dfs,
                dfs_end: subtree_ends[root_dfs as usize],
                root_is_direct: true,
            });
            return out;
        }
        let last_exact = rem.ends_with('/');
        let body = rem.strip_suffix('/').unwrap_or(rem);
        let segs: Vec<&str> = body.split('/').collect();
        let children_offs = self.dir_children_offs();
        let children_ids = self.dir_children_ids();

        let mut frontier = vec![root_dfs];
        let mut next_frontier = Vec::new();
        for (depth_idx, &target) in segs.iter().enumerate() {
            let is_last = depth_idx + 1 == segs.len();
            next_frontier.clear();
            for &parent_dfs in &frontier {
                let c_start = children_offs[parent_dfs as usize] as usize;
                let c_end = children_offs[parent_dfs as usize + 1] as usize;
                let children = &children_ids[c_start..c_end];
                if children.is_empty() {
                    continue;
                }
                let pos = children.partition_point(|&c_dfs| {
                    cmp_seg_against_folded(self.dir_seg_str(c_dfs), target) == Ordering::Less
                });
                for &c_dfs in &children[pos..] {
                    let seg = self.dir_seg_str(c_dfs);
                    let in_match = if is_last && !last_exact {
                        seg_folded_starts_with(seg, target)
                    } else {
                        cmp_seg_against_folded(seg, target) == Ordering::Equal
                    };
                    if !in_match {
                        break;
                    }
                    if is_last {
                        out.push(DirSubtreeRange {
                            dfs_start: c_dfs,
                            dfs_end: subtree_ends[c_dfs as usize],
                            root_is_direct: last_exact,
                        });
                    } else {
                        next_frontier.push(c_dfs);
                    }
                }
            }
            if frontier.is_empty() || (!is_last && next_frontier.is_empty()) {
                return out;
            }
            std::mem::swap(&mut frontier, &mut next_frontier);
        }
        out
    }

    pub(crate) fn dir_dfs_subtree_chunks(&self, max_chunk: usize) -> Vec<(usize, usize)> {
        let total = self.dir_tree.dir_count;
        if total == 0 {
            return Vec::new();
        }
        let target = max_chunk.max(1);
        let subtree_ends = self.dir_subtree_ends();
        let children_offs = self.dir_children_offs();
        let mut ranges = Vec::new();
        let mut cur = 0usize;
        while cur < total {
            let sub_end = subtree_ends[cur] as usize;
            if sub_end - cur <= target || children_offs[cur] == children_offs[cur + 1] {
                ranges.push((cur, sub_end));
                cur = sub_end;
                continue;
            }
            ranges.push((cur, cur + 1));
            cur += 1;
        }
        ranges
    }

    pub(crate) fn dir_eval_dfs_collect<T: Copy>(
        &self,
        start_dfs: usize,
        end_dfs: usize,
        keep: impl Fn(T) -> bool,
        eval: &mut impl FnMut(&str) -> (T, bool),
        hits: &mut Vec<(u32, T)>,
    ) {
        self.dir_eval_dfs_collect_with(start_dfs, end_dfs, keep, eval, &|_, refs| refs > 0, hits);
    }

    pub(crate) fn dir_eval_dfs_collect_with<T: Copy>(
        &self,
        start_dfs: usize,
        end_dfs: usize,
        keep: impl Fn(T) -> bool,
        eval: &mut impl FnMut(&str) -> (T, bool),
        has_refs: &impl Fn(u32, u32) -> bool,
        hits: &mut Vec<(u32, T)>,
    ) {
        self.dir_eval_dfs_walk(start_dfs, end_dfs, eval, has_refs, &mut |dir_id, val| {
            if keep(val) {
                hits.push((dir_id, val));
            }
        });
    }

    pub(crate) fn dir_eval_dfs<T: Copy>(
        &self,
        default: T,
        eval: impl FnMut(&str) -> (T, bool),
    ) -> Vec<T> {
        self.dir_eval_dfs_with(default, eval, |_, refs| refs > 0)
    }

    pub(crate) fn dir_eval_dfs_with<T: Copy>(
        &self,
        default: T,
        mut eval: impl FnMut(&str) -> (T, bool),
        has_refs: impl Fn(u32, u32) -> bool,
    ) -> Vec<T> {
        let mut out = vec![default; self.dir_tree.dir_count];
        self.dir_eval_dfs_walk(0, self.dir_tree.dir_count, &mut eval, &has_refs, &mut |dir_id, val| {
            if let Some(slot) = out.get_mut(dir_id as usize) {
                *slot = val;
            }
        });
        out
    }

    pub(super) fn dir_eval_dfs_walk<T: Copy>(
        &self,
        start_dfs: usize,
        end_dfs: usize,
        eval: &mut impl FnMut(&str) -> (T, bool),
        has_refs: &impl Fn(u32, u32) -> bool,
        emit: &mut impl FnMut(u32, T),
    ) {
        let total = self.dir_tree.dir_count;
        let end_clamped = end_dfs.min(total);
        if start_dfs >= end_clamped {
            return;
        }
        let parents = self.dir_parents();
        let seg_ids = self.dir_seg_ids();
        let subtree_ends = self.dir_subtree_ends();
        let direct_refs = self.dir_direct_refs_slice();
        let flags = self.dir_flags();

        let mut path_buf = String::with_capacity(256);
        let mut depth_lens: Vec<usize> = Vec::with_capacity(64);
        let mut parent_end_stack: Vec<usize> = Vec::with_capacity(64);

        let mut i = start_dfs;
        while i < end_clamped {
            while let Some(&prev_end) = parent_end_stack.last() {
                if i < prev_end {
                    break;
                }
                parent_end_stack.pop();
                if let Some(prev_len) = depth_lens.pop() {
                    path_buf.truncate(prev_len);
                }
            }

            let dir_id = i as u32;
            let saved_len = path_buf.len();
            if parents[i] == DIR_NONE {
                if (flags[i] & DIR_FLAG_ROOT_SLASH) != 0 {
                    path_buf.push('/');
                }
            } else if parent_end_stack.is_empty() {
                self.dir_format_node_into(dir_id, &mut path_buf);
            } else {
                if let Some(seg) = self.dir_tree.segs.get(&self.mmap, seg_ids[i] as usize) {
                    path_buf.push_str(seg);
                }
                path_buf.push('/');
            }

            let node_end = subtree_ends[i] as usize;
            // 基线直接引用为零但增量层在当前目录（含根目录）新增了记录时，必须触发评估并产出结果。
            let node_has_refs = has_refs(dir_id, direct_refs[i]);
            let eval_this = node_has_refs || parents[i] != DIR_NONE;
            if eval_this {
                let (val, subtree_constant) = eval(&path_buf);
                if subtree_constant {
                    let fill_end = node_end.min(end_clamped);
                    for (sub_idx, &refs) in direct_refs[i..fill_end].iter().enumerate() {
                        let sub_id = (i + sub_idx) as u32;
                        if has_refs(sub_id, refs) {
                            emit(sub_id, val);
                        }
                    }
                    path_buf.truncate(saved_len);
                    i = fill_end;
                    continue;
                }
                if node_has_refs {
                    emit(dir_id, val);
                }
            }

            if i + 1 < node_end && i + 1 < end_clamped {
                depth_lens.push(saved_len);
                parent_end_stack.push(node_end);
            } else {
                path_buf.truncate(saved_len);
            }
            i += 1;
        }
    }
}
