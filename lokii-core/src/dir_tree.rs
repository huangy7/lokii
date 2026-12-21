// 紧凑目录树：替代完整父路径字符串池，仅按节点保存「父节点指针 + 末段文件名」，
// 并惰性维护 DFS 前序遍历表与子树连续区间 `[dfs_start, dfs_end)`，消除冗余祖先路径前缀并加速子树检索。

use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::OnceLock;

use crate::compact_index::IndexError;
use crate::string_pool::StringPool;

pub(crate) const DIR_NONE: u32 = u32::MAX;

pub(crate) const DIR_FLAG_LIVE: u8 = 1 << 0;
pub(crate) const DIR_FLAG_HIDDEN: u8 = 1 << 1;
pub(crate) const DIR_FLAG_ROOT_SLASH: u8 = 1 << 2;
const DIR_MAX_DEPTH: u8 = 32;

/// 堆上目录树节点（24B）：按树形层级复用各段目录名，消除完整路径前缀的重复存储。
#[derive(Clone, Copy)]
struct DirNode {
    parent: u32,
    seg_id: u32,
    direct_refs: u32,
    child_count: u32,
    depth: u8,
    flags: u8,
    next_free: u32,
}

impl Default for DirNode {
    fn default() -> Self {
        Self {
            parent: DIR_NONE,
            seg_id: DIR_NONE,
            direct_refs: 0,
            child_count: 0,
            depth: 0,
            flags: 0,
            next_free: DIR_NONE,
        }
    }
}

impl DirNode {
    #[inline]
    fn is_live(self) -> bool {
        (self.flags & DIR_FLAG_LIVE) != 0
    }

    #[inline]
    fn is_hidden(self) -> bool {
        (self.flags & DIR_FLAG_HIDDEN) != 0
    }

    #[inline]
    fn is_root_slash(self) -> bool {
        (self.flags & DIR_FLAG_ROOT_SLASH) != 0
    }
}

/// 惰性构建的 DFS 前序与子树连续区间索引：
/// 节点 `d` 的整棵子树对应 `dfs_order[dfs_pos[d] .. subtree_end[dfs_pos[d]]]`。
pub(crate) struct DirDfsIndex {
    pub(crate) dfs_order: Vec<u32>,
    pub(crate) dfs_pos: Vec<u32>,
    pub(crate) subtree_end: Vec<u32>,
    pub(crate) children_off: Vec<u32>,
    pub(crate) children_dfs: Vec<u32>,
}

impl DirDfsIndex {
    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.dfs_order.len()
    }

    fn estimated_bytes(&self) -> usize {
        self.dfs_order.capacity() * 4
            + self.dfs_pos.capacity() * 4
            + self.subtree_end.capacity() * 4
            + self.children_off.capacity() * 4
            + self.children_dfs.capacity() * 4
    }
}

/// `in:` / 路径前缀查树返回的 DFS 连续区间 `[dfs_start, dfs_end)`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DirSubtreeRange {
    pub(crate) dfs_start: u32,
    pub(crate) dfs_end: u32,
    pub(crate) root_is_direct: bool,
}

/// 零堆分配只读父路径句柄：视图与 TopK 候选仅传递轻量值语义句柄，按需才就地格式化父路径。
#[derive(Clone, Copy)]
pub enum ParentRef<'a> {
    Slice(&'a str),
    DirNode {
        tree: &'a DirTree,
        dir_id: u32,
    },
    MmapDirNode {
        base: &'a crate::v7_format::MmapV7Base,
        dir_id: u32,
    },
}

impl<'a> ParentRef<'a> {
    #[inline]
    pub fn format_into(&self, out: &mut String) {
        match *self {
            Self::Slice(s) => out.push_str(s),
            Self::DirNode { tree, dir_id } => tree.format_node_into(dir_id, out),
            Self::MmapDirNode { base, dir_id } => base.dir_format_node_into(dir_id, out),
        }
    }

    #[inline]
    pub fn to_cow(&self) -> Cow<'a, str> {
        match *self {
            Self::Slice(s) => Cow::Borrowed(s),
            Self::DirNode { tree, dir_id } => {
                let mut buf = String::new();
                tree.format_node_into(dir_id, &mut buf);
                Cow::Owned(buf)
            }
            Self::MmapDirNode { base, dir_id } => {
                let mut buf = String::new();
                base.dir_format_node_into(dir_id, &mut buf);
                Cow::Owned(buf)
            }
        }
    }

    #[inline]
    pub(crate) fn equals_bytes(&self, target: &[u8]) -> bool {
        match *self {
            Self::Slice(s) => s.as_bytes() == target,
            Self::DirNode { tree, dir_id } => tree.node_equals_bytes(dir_id, target),
            Self::MmapDirNode { base, dir_id } => base.dir_equals_bytes(dir_id, target),
        }
    }

    #[inline]
    pub(crate) fn starts_with_bytes(&self, prefix: &[u8]) -> bool {
        match *self {
            Self::Slice(s) => s.as_bytes().starts_with(prefix),
            Self::DirNode { tree, dir_id } => {
                if prefix.len() <= 256 {
                    let mut stack = StackStrBuf::<256>::new();
                    if tree.try_format_into_buf(dir_id, &mut stack) {
                        return stack.as_bytes().starts_with(prefix);
                    }
                }
                let mut buf = String::new();
                tree.format_node_into(dir_id, &mut buf);
                buf.as_bytes().starts_with(prefix)
            }
            Self::MmapDirNode { base, dir_id } => base.dir_starts_with_bytes(dir_id, prefix),
        }
    }

    /// 比较 `(parent, name)` 拼接全路径的字节字典序；同目录复用节点直接比对 `name` 零开销跳过父路径展开。
    #[inline]
    pub(crate) fn cmp_with_name(&self, self_name: &str, other: &Self, other_name: &str) -> Ordering {
        match (*self, *other) {
            (
                Self::DirNode {
                    tree: lt,
                    dir_id: ld,
                },
                Self::DirNode {
                    tree: rt,
                    dir_id: rd,
                },
            ) if std::ptr::eq(lt, rt) && ld == rd => {
                return self_name.cmp(other_name);
            }
            (
                Self::MmapDirNode {
                    base: lb,
                    dir_id: ld,
                },
                Self::MmapDirNode {
                    base: rb,
                    dir_id: rd,
                },
            ) if std::ptr::eq(lb, rb) && ld == rd => {
                return self_name.cmp(other_name);
            }
            _ => {}
        }
        let mut lbuf = StackOrHeapPath::<512>::new();
        self.format_into_stack_or_heap(&mut lbuf);
        lbuf.push_str(self_name);
        let mut rbuf = StackOrHeapPath::<512>::new();
        other.format_into_stack_or_heap(&mut rbuf);
        rbuf.push_str(other_name);
        lbuf.as_bytes().cmp(rbuf.as_bytes())
    }

    fn format_into_stack_or_heap<const N: usize>(&self, out: &mut StackOrHeapPath<N>) {
        match *self {
            Self::Slice(s) => out.push_str(s),
            Self::DirNode { tree, dir_id } => tree.format_into_stack_or_heap(dir_id, out),
            Self::MmapDirNode { base, dir_id } => base.dir_format_into_stack_or_heap(dir_id, out),
        }
    }
}

impl PartialEq for ParentRef<'_> {
    fn eq(&self, other: &Self) -> bool {
        match (*self, *other) {
            (Self::Slice(a), Self::Slice(b)) => a == b,
            (
                Self::DirNode {
                    tree: lt,
                    dir_id: ld,
                },
                Self::DirNode {
                    tree: rt,
                    dir_id: rd,
                },
            ) if std::ptr::eq(lt, rt) && ld == rd => true,
            (
                Self::MmapDirNode {
                    base: lb,
                    dir_id: ld,
                },
                Self::MmapDirNode {
                    base: rb,
                    dir_id: rd,
                },
            ) if std::ptr::eq(lb, rb) && ld == rd => true,
            _ => {
                let mut lbuf = StackOrHeapPath::<512>::new();
                self.format_into_stack_or_heap(&mut lbuf);
                let mut rbuf = StackOrHeapPath::<512>::new();
                other.format_into_stack_or_heap(&mut rbuf);
                lbuf.as_bytes() == rbuf.as_bytes()
            }
        }
    }
}

impl Eq for ParentRef<'_> {}

impl PartialOrd for ParentRef<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for ParentRef<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.cmp_with_name("", other, "")
    }
}

pub(crate) struct StackStrBuf<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> StackStrBuf<N> {
    #[inline]
    pub(crate) fn new() -> Self {
        Self {
            buf: [0u8; N],
            len: 0,
        }
    }

    #[inline]
    pub(crate) fn push_bytes(&mut self, bytes: &[u8]) -> bool {
        let Some(end) = self.len.checked_add(bytes.len()) else {
            return false;
        };
        if end > N {
            return false;
        }
        self.buf[self.len..end].copy_from_slice(bytes);
        self.len = end;
        true
    }

    #[inline]
    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }
}

pub(crate) enum StackOrHeapPath<const N: usize> {
    Stack { buf: [u8; N], len: usize },
    Heap(String),
}

impl<const N: usize> StackOrHeapPath<N> {
    #[inline]
    pub(crate) fn new() -> Self {
        Self::Stack {
            buf: [0u8; N],
            len: 0,
        }
    }

    #[inline]
    pub(crate) fn push_str(&mut self, s: &str) {
        match self {
            Self::Stack { buf, len } => {
                let end = *len + s.len();
                if end <= N {
                    buf[*len..end].copy_from_slice(s.as_bytes());
                    *len = end;
                } else {
                    let mut owned = String::with_capacity(end);
                    owned.push_str(unsafe { std::str::from_utf8_unchecked(&buf[..*len]) });
                    owned.push_str(s);
                    *self = Self::Heap(owned);
                }
            }
            Self::Heap(owned) => owned.push_str(s),
        }
    }

    #[inline]
    fn as_bytes(&self) -> &[u8] {
        match self {
            Self::Stack { buf, len } => &buf[..*len],
            Self::Heap(owned) => owned.as_bytes(),
        }
    }
}

#[inline]
fn seg_depth_contribution(seg: &str) -> u8 {
    if !seg.as_bytes().contains(&b'\\') {
        return u8::from(!seg.is_empty());
    }
    let mut count = 0u8;
    let mut in_seg = false;
    for &b in seg.as_bytes() {
        if b == b'\\' {
            in_seg = false;
        } else if !in_seg {
            in_seg = true;
            count = count.saturating_add(1);
        }
    }
    count
}

#[inline]
fn cmp_folded(left: &str, right: &str) -> Ordering {
    if left.is_ascii() && right.is_ascii() {
        return left
            .bytes()
            .map(|b| b.to_ascii_lowercase())
            .cmp(right.bytes().map(|b| b.to_ascii_lowercase()));
    }
    let l = crate::cjk::fold_cow(left);
    let r = crate::cjk::fold_cow(right);
    l.as_ref().cmp(r.as_ref())
}

#[inline]
pub(crate) fn cmp_seg_against_folded(seg: &str, target_folded: &str) -> Ordering {
    if seg.is_ascii() && target_folded.is_ascii() {
        return seg
            .bytes()
            .map(|b| b.to_ascii_lowercase())
            .cmp(target_folded.bytes());
    }
    let l = crate::cjk::fold_cow(seg);
    l.as_ref().cmp(target_folded)
}

#[inline]
pub(crate) fn seg_folded_starts_with(seg: &str, prefix_folded: &str) -> bool {
    if seg.is_ascii() {
        return prefix_folded.is_ascii()
            && seg.len() >= prefix_folded.len()
            && seg.as_bytes()[..prefix_folded.len()]
                .eq_ignore_ascii_case(prefix_folded.as_bytes());
    }
    crate::cjk::fold_cow(seg).starts_with(prefix_folded)
}

#[inline]
fn eq_prefix_case(a: &str, b: &str, case_insensitive: bool) -> bool {
    if !case_insensitive {
        a == b
    } else if a.is_ascii() && b.is_ascii() {
        a.eq_ignore_ascii_case(b)
    } else {
        a.to_lowercase() == b.to_lowercase()
    }
}

/// 紧凑目录树：每个唯一目录仅存 `(parent_dir, seg_id)`，不再重复存储多层祖先路径。
pub struct DirTree {
    nodes: Vec<DirNode>,
    segments: StringPool,
    children: HashMap<(u32, u32), u32>,
    root_slash: Option<u32>,
    root_empty: Option<u32>,
    active_dir_count: usize,
    live_node_count: usize,
    free_head: u32,
    dfs_cache: OnceLock<DirDfsIndex>,
}

impl Default for DirTree {
    fn default() -> Self {
        Self {
            nodes: Vec::new(),
            segments: StringPool::default(),
            children: HashMap::new(),
            root_slash: None,
            root_empty: None,
            active_dir_count: 0,
            live_node_count: 0,
            free_head: DIR_NONE,
            dfs_cache: OnceLock::new(),
        }
    }
}

impl DirTree {
    #[inline]
    pub fn active_len(&self) -> usize {
        self.active_dir_count
    }

    #[inline]
    pub fn slot_len(&self) -> usize {
        self.nodes.len()
    }

    #[inline]
    pub(crate) fn root_slash_id(&self) -> Option<u32> {
        self.root_slash
    }

    #[inline]
    pub(crate) fn root_empty_id(&self) -> Option<u32> {
        self.root_empty
    }

    #[inline]
    pub(crate) fn node_raw(&self, dir_id: u32) -> Option<(u32, u32, u32, u8, u8)> {
        let node = self.nodes.get(dir_id as usize)?;
        Some((
            node.parent,
            node.seg_id,
            node.direct_refs,
            node.depth,
            node.flags,
        ))
    }

    #[inline]
    pub(crate) fn seg_text(&self, seg_id: u32) -> Option<&str> {
        self.segments.get(seg_id)
    }

    #[inline]
    pub fn ref_count(&self, dir_id: u32) -> usize {
        self.nodes
            .get(dir_id as usize)
            .filter(|n| n.is_live())
            .map_or(0, |n| n.direct_refs as usize)
    }

    /// 读取目录节点的 `(depth, is_hidden)`，直接替代原先独立的 `parent_meta` 字节表。
    #[inline]
    pub fn meta(&self, dir_id: u32) -> Option<(usize, bool)> {
        let node = self.nodes.get(dir_id as usize)?;
        if !node.is_live() || node.direct_refs == 0 {
            return None;
        }
        Some((node.depth as usize, node.is_hidden()))
    }

    #[inline]
    pub fn meta_any_live(&self, dir_id: u32) -> Option<(usize, bool)> {
        let node = self.nodes.get(dir_id as usize)?;
        if !node.is_live() {
            return None;
        }
        Some((node.depth as usize, node.is_hidden()))
    }

    #[inline]
    pub fn parent_ref(&self, dir_id: u32) -> Option<ParentRef<'_>> {
        let node = self.nodes.get(dir_id as usize)?;
        if !node.is_live() || node.direct_refs == 0 {
            return None;
        }
        Some(ParentRef::DirNode { tree: self, dir_id })
    }

    pub fn format_into(&self, dir_id: u32, out: &mut String) -> bool {
        out.clear();
        let Some(node) = self.nodes.get(dir_id as usize) else {
            return false;
        };
        if !node.is_live() || node.direct_refs == 0 {
            return false;
        }
        self.format_node_into(dir_id, out);
        true
    }

    pub fn format_string(&self, dir_id: u32) -> Option<String> {
        let node = self.nodes.get(dir_id as usize)?;
        if !node.is_live() || node.direct_refs == 0 {
            return None;
        }
        let mut out = String::new();
        self.format_node_into(dir_id, &mut out);
        Some(out)
    }

    pub(crate) fn format_node_into(&self, dir_id: u32, out: &mut String) {
        let mut cur_id = dir_id;
        let mut segs: [u32; 64] = [DIR_NONE; 64];
        let mut seg_len = 0usize;
        let mut extra: Vec<u32> = Vec::new();
        let mut has_leading_slash = false;

        loop {
            let Some(node) = self.nodes.get(cur_id as usize) else {
                break;
            };
            if !node.is_live() {
                break;
            }
            if node.parent == DIR_NONE {
                has_leading_slash = node.is_root_slash();
                break;
            }
            if extra.is_empty() && seg_len < segs.len() {
                segs[seg_len] = node.seg_id;
                seg_len += 1;
            } else {
                if extra.is_empty() {
                    extra.extend_from_slice(&segs[..seg_len]);
                }
                extra.push(node.seg_id);
            }
            cur_id = node.parent;
        }

        if has_leading_slash {
            out.push('/');
        }
        if extra.is_empty() {
            for &sid in segs[..seg_len].iter().rev() {
                if let Some(seg) = self.segments.get(sid) {
                    out.push_str(seg);
                    out.push('/');
                }
            }
        } else {
            for &sid in extra.iter().rev() {
                if let Some(seg) = self.segments.get(sid) {
                    out.push_str(seg);
                    out.push('/');
                }
            }
        }
    }

    fn format_into_stack_or_heap<const N: usize>(
        &self,
        dir_id: u32,
        out: &mut StackOrHeapPath<N>,
    ) {
        let mut segs: [u32; 64] = [DIR_NONE; 64];
        let mut seg_len = 0usize;
        let mut extra: Vec<u32> = Vec::new();
        let mut cur_id = dir_id;
        let mut has_leading_slash = false;

        loop {
            let Some(node) = self.nodes.get(cur_id as usize) else {
                break;
            };
            if !node.is_live() {
                break;
            }
            if node.parent == DIR_NONE {
                has_leading_slash = node.is_root_slash();
                break;
            }
            if extra.is_empty() && seg_len < segs.len() {
                segs[seg_len] = node.seg_id;
                seg_len += 1;
            } else {
                if extra.is_empty() {
                    extra.extend_from_slice(&segs[..seg_len]);
                }
                extra.push(node.seg_id);
            }
            cur_id = node.parent;
        }

        if has_leading_slash {
            out.push_str("/");
        }
        if extra.is_empty() {
            for &sid in segs[..seg_len].iter().rev() {
                if let Some(seg) = self.segments.get(sid) {
                    out.push_str(seg);
                    out.push_str("/");
                }
            }
        } else {
            for &sid in extra.iter().rev() {
                if let Some(seg) = self.segments.get(sid) {
                    out.push_str(seg);
                    out.push_str("/");
                }
            }
        }
    }

    fn try_format_into_buf<const N: usize>(&self, dir_id: u32, out: &mut StackStrBuf<N>) -> bool {
        let mut segs: [u32; 64] = [DIR_NONE; 64];
        let mut seg_len = 0usize;
        let mut cur_id = dir_id;
        let has_leading_slash;

        loop {
            let Some(node) = self.nodes.get(cur_id as usize) else {
                return false;
            };
            if !node.is_live() {
                return false;
            }
            if node.parent == DIR_NONE {
                has_leading_slash = node.is_root_slash();
                break;
            }
            if seg_len >= segs.len() {
                return false;
            }
            segs[seg_len] = node.seg_id;
            seg_len += 1;
            cur_id = node.parent;
        }
        if has_leading_slash && !out.push_bytes(b"/") {
            return false;
        }
        for &sid in segs[..seg_len].iter().rev() {
            let Some(seg) = self.segments.get(sid) else {
                return false;
            };
            if !out.push_bytes(seg.as_bytes()) || !out.push_bytes(b"/") {
                return false;
            }
        }
        true
    }

    fn node_equals_bytes(&self, dir_id: u32, target: &[u8]) -> bool {
        let Some(mut node) = self.nodes.get(dir_id as usize).copied() else {
            return false;
        };
        if !node.is_live() {
            return false;
        }
        if node.parent == DIR_NONE {
            return if node.is_root_slash() {
                target == b"/"
            } else {
                target.is_empty()
            };
        }
        let mut rem = target;
        while node.parent != DIR_NONE {
            let Some(stripped) = rem.strip_suffix(b"/") else {
                return false;
            };
            let Some(seg) = self.segments.get(node.seg_id) else {
                return false;
            };
            let Some(next_rem) = stripped.strip_suffix(seg.as_bytes()) else {
                return false;
            };
            rem = next_rem;
            let Some(parent_node) = self.nodes.get(node.parent as usize).copied() else {
                return false;
            };
            node = parent_node;
        }
        if node.is_root_slash() {
            rem == b"/"
        } else {
            rem.is_empty()
        }
    }

    #[inline]
    fn invalidate_dfs(&mut self) {
        let _ = self.dfs_cache.take();
    }

    fn alloc_node(&mut self, node: DirNode) -> Result<u32, IndexError> {
        let id = if self.free_head != DIR_NONE {
            let recycled = self.free_head;
            self.free_head = self.nodes[recycled as usize].next_free;
            self.nodes[recycled as usize] = node;
            recycled
        } else {
            let next = u32::try_from(self.nodes.len()).map_err(|_| IndexError::IdOverflow)?;
            if next == DIR_NONE {
                return Err(IndexError::IdOverflow);
            }
            self.nodes.push(node);
            next
        };
        self.live_node_count += 1;
        Ok(id)
    }

    fn ensure_root(&mut self, slash: bool) -> Result<(u32, bool), IndexError> {
        let slot = if slash {
            self.root_slash
        } else {
            self.root_empty
        };
        if let Some(id) = slot {
            return Ok((id, false));
        }
        let flags = DIR_FLAG_LIVE | if slash { DIR_FLAG_ROOT_SLASH } else { 0 };
        let id = self.alloc_node(DirNode {
            parent: DIR_NONE,
            seg_id: DIR_NONE,
            direct_refs: 0,
            child_count: 0,
            depth: 0,
            flags,
            next_free: DIR_NONE,
        })?;
        if slash {
            self.root_slash = Some(id);
        } else {
            self.root_empty = Some(id);
        }
        Ok((id, true))
    }

    fn prune_dead_tail(&mut self, start_dir: u32) -> bool {
        let mut topology_changed = false;
        let mut cur = start_dir;
        while cur != DIR_NONE {
            let node = self.nodes[cur as usize];
            if !node.is_live() || node.direct_refs > 0 || node.child_count > 0 {
                break;
            }
            topology_changed = true;
            if node.parent == DIR_NONE {
                if node.is_root_slash() {
                    self.root_slash = None;
                } else {
                    self.root_empty = None;
                }
            } else {
                self.children.remove(&(node.parent, node.seg_id));
                self.nodes[node.parent as usize].child_count =
                    self.nodes[node.parent as usize].child_count.saturating_sub(1);
                if node.seg_id != DIR_NONE {
                    self.segments.release(node.seg_id);
                }
            }
            self.nodes[cur as usize] = DirNode {
                next_free: self.free_head,
                ..DirNode::default()
            };
            self.free_head = cur;
            self.live_node_count -= 1;
            cur = node.parent;
        }
        topology_changed
    }

    fn ensure_chain_node(&mut self, parent: &str) -> Result<(u32, bool), IndexError> {
        let starts_slash = parent.starts_with('/');
        let (mut cur, mut created) = self.ensure_root(starts_slash)?;
        if parent.is_empty() || parent == "/" {
            return Ok((cur, created));
        }
        let without_leading = parent.strip_prefix('/').unwrap_or(parent);
        let body = without_leading.strip_suffix('/').unwrap_or(without_leading);
        for seg in body.split('/') {
            let existing_child = self
                .segments
                .find(seg)
                .and_then(|sid| self.children.get(&(cur, sid)).copied());
            if let Some(child_id) = existing_child {
                cur = child_id;
                continue;
            }
            let seg_id = match self.segments.intern(seg) {
                Ok(id) => id,
                Err(error) => {
                    if created {
                        let _ = self.prune_dead_tail(cur);
                        self.invalidate_dfs();
                    }
                    return Err(error);
                }
            };
            let parent_node = self.nodes[cur as usize];
            let depth = parent_node
                .depth
                .saturating_add(seg_depth_contribution(seg))
                .min(DIR_MAX_DEPTH);
            let is_hidden = parent_node.is_hidden() || seg.starts_with('.');
            let flags = DIR_FLAG_LIVE | if is_hidden { DIR_FLAG_HIDDEN } else { 0 };
            let child_id = match self.alloc_node(DirNode {
                parent: cur,
                seg_id,
                direct_refs: 0,
                child_count: 0,
                depth,
                flags,
                next_free: DIR_NONE,
            }) {
                Ok(id) => id,
                Err(error) => {
                    self.segments.release(seg_id);
                    if created {
                        let _ = self.prune_dead_tail(cur);
                        self.invalidate_dfs();
                    }
                    return Err(error);
                }
            };
            self.children.insert((cur, seg_id), child_id);
            self.nodes[cur as usize].child_count =
                self.nodes[cur as usize].child_count.saturating_add(1);
            cur = child_id;
            created = true;
        }
        Ok((cur, created))
    }

    pub(crate) fn intern_with_refs(&mut self, parent: &str, refs: u32) -> Result<u32, IndexError> {
        if refs == 0 {
            return Err(IndexError::InvalidReference);
        }
        let (dir_id, created) = self.ensure_chain_node(parent)?;
        let node = &mut self.nodes[dir_id as usize];
        if node.direct_refs > 0 {
            // 缓存加载阶段同一父路径重复出现时必须拒绝
            return Err(IndexError::InvalidReference);
        }
        node.direct_refs = refs;
        self.active_dir_count += 1;
        if created {
            self.invalidate_dfs();
        }
        Ok(dir_id)
    }

    pub fn intern(&mut self, parent: &str) -> Result<u32, IndexError> {
        let (dir_id, created) = self.ensure_chain_node(parent)?;
        let node = &mut self.nodes[dir_id as usize];
        let next_refs = node
            .direct_refs
            .checked_add(1)
            .ok_or(IndexError::ReferenceOverflow)?;
        node.direct_refs = next_refs;
        if next_refs == 1 {
            self.active_dir_count += 1;
        }
        if created {
            self.invalidate_dfs();
        }
        Ok(dir_id)
    }

    pub fn intern_with_hint(
        &mut self,
        parent: &str,
        hint: &mut Option<u32>,
    ) -> Result<u32, IndexError> {
        if let Some(hint_id) = *hint {
            if self
                .nodes
                .get(hint_id as usize)
                .is_some_and(|n| n.is_live())
                && self.node_equals_bytes(hint_id, parent.as_bytes())
            {
                let node = &mut self.nodes[hint_id as usize];
                let next_refs = node
                    .direct_refs
                    .checked_add(1)
                    .ok_or(IndexError::ReferenceOverflow)?;
                node.direct_refs = next_refs;
                if next_refs == 1 {
                    self.active_dir_count += 1;
                }
                return Ok(hint_id);
            }
        }
        let id = self.intern(parent)?;
        *hint = Some(id);
        Ok(id)
    }

    /// 复用已驻留的存活目录节点槽位并递增直接引用计数，供同目录批量物化跳过重复路径格式化与字符串比对。
    pub(crate) fn retain_live_id(&mut self, dir_id: u32) -> Result<u32, IndexError> {
        let Some(node) = self.nodes.get_mut(dir_id as usize) else {
            return Err(IndexError::InvalidReference);
        };
        if !node.is_live() {
            return Err(IndexError::InvalidReference);
        }
        let next_refs = node
            .direct_refs
            .checked_add(1)
            .ok_or(IndexError::ReferenceOverflow)?;
        node.direct_refs = next_refs;
        if next_refs == 1 {
            self.active_dir_count += 1;
        }
        Ok(dir_id)
    }

    pub fn release(&mut self, dir_id: u32) {
        let Some(node) = self.nodes.get_mut(dir_id as usize) else {
            return;
        };
        if !node.is_live() || node.direct_refs == 0 {
            return;
        }
        node.direct_refs -= 1;
        if node.direct_refs == 0 {
            self.active_dir_count -= 1;
            if self.prune_dead_tail(dir_id) {
                self.invalidate_dfs();
            }
        }
    }

    pub fn find(&self, parent: &str) -> Option<u32> {
        let starts_slash = parent.starts_with('/');
        let mut cur = if starts_slash {
            self.root_slash?
        } else {
            self.root_empty?
        };
        if !(parent.is_empty() || parent == "/") {
            let without_leading = parent.strip_prefix('/').unwrap_or(parent);
            let body = without_leading.strip_suffix('/').unwrap_or(without_leading);
            for seg in body.split('/') {
                let sid = self.segments.find(seg)?;
                cur = *self.children.get(&(cur, sid))?;
            }
        }
        let node = self.nodes.get(cur as usize)?;
        (node.is_live() && node.direct_refs > 0).then_some(cur)
    }

    pub(crate) fn find_live_node(&self, parent: &str) -> Option<u32> {
        let starts_slash = parent.starts_with('/');
        let mut cur = if starts_slash {
            self.root_slash?
        } else {
            self.root_empty?
        };
        if !(parent.is_empty() || parent == "/") {
            let without_leading = parent.strip_prefix('/').unwrap_or(parent);
            let body = without_leading.strip_suffix('/').unwrap_or(without_leading);
            for seg in body.split('/') {
                let sid = self.segments.find(seg)?;
                cur = *self.children.get(&(cur, sid))?;
            }
        }
        let node = self.nodes.get(cur as usize)?;
        node.is_live().then_some(cur)
    }

    pub fn matching_ids(&self, mut predicate: impl FnMut(&str) -> bool) -> Vec<bool> {
        let mut out = vec![false; self.nodes.len()];
        let mut buf = String::with_capacity(256);
        for (dir_id, node) in self.nodes.iter().enumerate() {
            if node.is_live() && node.direct_refs > 0 {
                buf.clear();
                self.format_node_into(dir_id as u32, &mut buf);
                out[dir_id] = predicate(&buf);
            }
        }
        out
    }

    pub(crate) fn dfs_index(&self) -> &DirDfsIndex {
        self.dfs_cache.get_or_init(|| self.build_dfs_index())
    }

    fn build_dfs_index(&self) -> DirDfsIndex {
        let slot_len = self.nodes.len();
        let live_cap = self.live_node_count;
        if live_cap == 0 {
            return DirDfsIndex {
                dfs_order: Vec::new(),
                dfs_pos: vec![DIR_NONE; slot_len],
                subtree_end: Vec::new(),
                children_off: Vec::new(),
                children_dfs: Vec::new(),
            };
        }

        // 先按线性扫描统计每个节点的子节点数并构建 CSR 邻接表，避免为每个目录分配 Vec。
        let mut raw_off = vec![0u32; slot_len + 2];
        for (dir_id, node) in self.nodes.iter().enumerate() {
            if node.is_live() && node.parent != DIR_NONE {
                let _ = dir_id;
                raw_off[node.parent as usize + 2] += 1;
            }
        }
        let mut total_edges = 0u32;
        for slot in &mut raw_off[1..=slot_len + 1] {
            total_edges += *slot;
            *slot = total_edges;
        }
        let mut raw_children = vec![0u32; total_edges as usize];
        for (dir_id, node) in self.nodes.iter().enumerate() {
            if node.is_live() && node.parent != DIR_NONE {
                let cursor = &mut raw_off[node.parent as usize + 1];
                raw_children[*cursor as usize] = dir_id as u32;
                *cursor += 1;
            }
        }
        raw_off.truncate(slot_len + 1);

        for parent_id in 0..slot_len {
            let start = raw_off[parent_id] as usize;
            let end = raw_off[parent_id + 1] as usize;
            if end - start > 1 {
                raw_children[start..end].sort_unstable_by(|&a, &b| {
                    let sa = self.segments.get(self.nodes[a as usize].seg_id).unwrap_or("");
                    let sb = self.segments.get(self.nodes[b as usize].seg_id).unwrap_or("");
                    cmp_folded(sa, sb)
                        .then_with(|| sa.cmp(sb))
                        .then_with(|| a.cmp(&b))
                });
            }
        }

        let mut dfs_order = Vec::with_capacity(live_cap);
        let mut dfs_pos = vec![DIR_NONE; slot_len];
        let mut subtree_end = vec![0u32; live_cap];
        let mut children_off = vec![0u32; live_cap + 1];
        let mut children_dfs = Vec::with_capacity(total_edges as usize);
        let mut temp_children: Vec<Vec<u32>> = vec![Vec::new(); live_cap];

        #[derive(Clone, Copy)]
        struct Frame {
            dfs_idx: u32,
            next_edge: usize,
            end_edge: usize,
        }

        let mut stack: Vec<Frame> = Vec::with_capacity(64);
        for root_opt in [self.root_empty, self.root_slash] {
            let Some(root_id) = root_opt else {
                continue;
            };
            if !self.nodes[root_id as usize].is_live() {
                continue;
            }
            let root_dfs = dfs_order.len() as u32;
            dfs_order.push(root_id);
            dfs_pos[root_id as usize] = root_dfs;
            stack.push(Frame {
                dfs_idx: root_dfs,
                next_edge: raw_off[root_id as usize] as usize,
                end_edge: raw_off[root_id as usize + 1] as usize,
            });
            while let Some(top) = stack.last_mut() {
                if top.next_edge < top.end_edge {
                    let child_dir = raw_children[top.next_edge];
                    top.next_edge += 1;
                    let child_dfs = dfs_order.len() as u32;
                    dfs_order.push(child_dir);
                    dfs_pos[child_dir as usize] = child_dfs;
                    temp_children[top.dfs_idx as usize].push(child_dfs);
                    stack.push(Frame {
                        dfs_idx: child_dfs,
                        next_edge: raw_off[child_dir as usize] as usize,
                        end_edge: raw_off[child_dir as usize + 1] as usize,
                    });
                } else {
                    let finished = stack.pop().unwrap();
                    subtree_end[finished.dfs_idx as usize] = dfs_order.len() as u32;
                }
            }
        }

        for (dfs_idx, list) in temp_children.into_iter().enumerate() {
            children_off[dfs_idx] = children_dfs.len() as u32;
            children_dfs.extend_from_slice(&list);
        }
        children_off[live_cap] = children_dfs.len() as u32;

        DirDfsIndex {
            dfs_order,
            dfs_pos,
            subtree_end,
            children_off,
            children_dfs,
        }
    }

    #[inline]
    fn seg_for_dfs(&self, dfs: &DirDfsIndex, dfs_idx: u32) -> &str {
        let dir_id = dfs.dfs_order[dfs_idx as usize];
        self.segments
            .get(self.nodes[dir_id as usize].seg_id)
            .unwrap_or("")
    }

    /// 针对绝对折叠前缀（如 `/users/foo/` 或 `/users/fo`）走树顶向下定位 DFS 连续子树区间。
    pub(crate) fn find_subtree_ranges_folded(&self, folded_abs_prefix: &str) -> Vec<DirSubtreeRange> {
        let mut out = Vec::new();
        if !folded_abs_prefix.starts_with('/') {
            return out;
        }
        let Some(root_id) = self.root_slash else {
            return out;
        };
        let dfs = self.dfs_index();
        let root_dfs = dfs.dfs_pos[root_id as usize];
        if root_dfs == DIR_NONE {
            return out;
        }
        let rem = &folded_abs_prefix[1..];
        if rem.is_empty() {
            out.push(DirSubtreeRange {
                dfs_start: root_dfs,
                dfs_end: dfs.subtree_end[root_dfs as usize],
                root_is_direct: true,
            });
            return out;
        }
        let last_exact = rem.ends_with('/');
        let body = rem.strip_suffix('/').unwrap_or(rem);
        let segs: Vec<&str> = body.split('/').collect();

        let mut frontier = vec![root_dfs];
        let mut next_frontier = Vec::new();
        for (depth_idx, &target) in segs.iter().enumerate() {
            let is_last = depth_idx + 1 == segs.len();
            next_frontier.clear();
            for &parent_dfs in &frontier {
                let c_start = dfs.children_off[parent_dfs as usize] as usize;
                let c_end = dfs.children_off[parent_dfs as usize + 1] as usize;
                let children = &dfs.children_dfs[c_start..c_end];
                if children.is_empty() {
                    continue;
                }
                let pos = children.partition_point(|&c_dfs| {
                    cmp_seg_against_folded(self.seg_for_dfs(dfs, c_dfs), target) == Ordering::Less
                });
                for &c_dfs in &children[pos..] {
                    let seg = self.seg_for_dfs(dfs, c_dfs);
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
                            dfs_end: dfs.subtree_end[c_dfs as usize],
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

    /// 精确区分大小写子树匹配（供 `compile_path_matcher` / `apply_event_batch` 定向删除与重命名使用）。
    pub(crate) fn find_exact_subtree_pids(&self, prefix: &str) -> Vec<u32> {
        let mut out = Vec::new();
        if !prefix.starts_with('/') && !prefix.ends_with('/') {
            return out;
        }
        if prefix != "/" && !prefix.is_empty() && self.find_live_node(prefix).is_none() {
            return out;
        }
        let starts_slash = prefix.starts_with('/');
        let root_id = if starts_slash {
            let Some(id) = self.root_slash else {
                return out;
            };
            id
        } else {
            let Some(id) = self.root_empty else {
                return out;
            };
            id
        };
        let dfs = self.dfs_index();
        let root_dfs = dfs.dfs_pos[root_id as usize];
        if root_dfs == DIR_NONE {
            return out;
        }
        let body = prefix
            .strip_prefix('/')
            .unwrap_or(prefix)
            .strip_suffix('/')
            .unwrap_or(prefix.strip_prefix('/').unwrap_or(prefix));
        if (starts_slash && prefix == "/") || (!starts_slash && body.is_empty()) {
            for &dir_id in &dfs.dfs_order[root_dfs as usize..dfs.subtree_end[root_dfs as usize] as usize] {
                if self.nodes[dir_id as usize].direct_refs > 0 {
                    out.push(dir_id);
                }
            }
            return out;
        }
        let segs: Vec<&str> = body.split('/').collect();
        let mut cur_dfs = root_dfs;
        for &target in &segs {
            let c_start = dfs.children_off[cur_dfs as usize] as usize;
            let c_end = dfs.children_off[cur_dfs as usize + 1] as usize;
            let children = &dfs.children_dfs[c_start..c_end];
            let pos = children.partition_point(|&c_dfs| {
                let seg = self.seg_for_dfs(dfs, c_dfs);
                cmp_folded(seg, target) == Ordering::Less
            });
            let mut matched = None;
            for &c_dfs in &children[pos..] {
                let seg = self.seg_for_dfs(dfs, c_dfs);
                let cmp = cmp_folded(seg, target);
                if cmp != Ordering::Equal {
                    break;
                }
                if seg == target {
                    matched = Some(c_dfs);
                    break;
                }
            }
            let Some(next) = matched else {
                return out;
            };
            cur_dfs = next;
        }
        let end = dfs.subtree_end[cur_dfs as usize] as usize;
        for &dir_id in &dfs.dfs_order[cur_dfs as usize..end] {
            if self.nodes[dir_id as usize].direct_refs > 0 {
                out.push(dir_id);
            }
        }
        out
    }

    /// 沿 DFS 前序复用单一路径缓冲顺序评估全树，支持 `subtree_constant` 子树整段填值剪枝。
    pub(crate) fn eval_dfs<T: Copy>(
        &self,
        default: T,
        mut eval: impl FnMut(&str) -> (T, bool),
    ) -> Vec<T> {
        let mut out = vec![default; self.nodes.len()];
        let dfs = self.dfs_index();
        self.eval_dfs_range(dfs, 0, dfs.len(), &mut out, &mut eval);
        out
    }

    pub(crate) fn eval_dfs_range<T: Copy>(
        &self,
        dfs: &DirDfsIndex,
        start_dfs: usize,
        end_dfs: usize,
        out: &mut [T],
        eval: &mut impl FnMut(&str) -> (T, bool),
    ) {
        self.eval_dfs_walk(dfs, start_dfs, end_dfs, eval, &mut |dir_id, val| {
            out[dir_id as usize] = val;
        });
    }

    pub(crate) fn eval_dfs_collect<T: Copy>(
        &self,
        dfs: &DirDfsIndex,
        start_dfs: usize,
        end_dfs: usize,
        keep: impl Fn(T) -> bool,
        eval: &mut impl FnMut(&str) -> (T, bool),
        hits: &mut Vec<(u32, T)>,
    ) {
        self.eval_dfs_walk(dfs, start_dfs, end_dfs, eval, &mut |dir_id, val| {
            if keep(val) {
                hits.push((dir_id, val));
            }
        });
    }

    /// 将 DFS 森林拆分为互不重叠的子树区间切片，用于并发 DFS 评估。
    pub(crate) fn dfs_subtree_chunks(&self, max_chunk: usize) -> Vec<(usize, usize)> {
        let dfs = self.dfs_index();
        let total = dfs.len();
        if total == 0 {
            return Vec::new();
        }
        let target = max_chunk.max(1);
        let mut ranges = Vec::new();
        let mut cur = 0usize;
        while cur < total {
            let sub_end = dfs.subtree_end[cur] as usize;
            if sub_end - cur <= target || dfs.children_off[cur] == dfs.children_off[cur + 1] {
                ranges.push((cur, sub_end));
                cur = sub_end;
                continue;
            }
            // 将当前过大的根节点自身与第一层/多层子节点切成若干不相交区间
            ranges.push((cur, cur + 1));
            cur += 1;
        }
        // 合并相邻过小的完整子树（保持相邻祖先已在 stack 外的根级别切片安全）
        ranges
    }

    fn eval_dfs_walk<T: Copy>(
        &self,
        dfs: &DirDfsIndex,
        start_dfs: usize,
        end_dfs: usize,
        eval: &mut impl FnMut(&str) -> (T, bool),
        emit: &mut impl FnMut(u32, T),
    ) {
        let mut path_buf = String::with_capacity(256);
        let mut depth_lens: Vec<usize> = Vec::with_capacity(64);
        let mut parent_end_stack: Vec<usize> = Vec::with_capacity(64);

        let mut i = start_dfs;
        while i < end_dfs {
            while let Some(&prev_end) = parent_end_stack.last() {
                if i < prev_end {
                    break;
                }
                parent_end_stack.pop();
                if let Some(prev_len) = depth_lens.pop() {
                    path_buf.truncate(prev_len);
                }
            }

            let dir_id = dfs.dfs_order[i];
            let node = self.nodes[dir_id as usize];
            let saved_len = path_buf.len();
            if node.parent == DIR_NONE {
                if node.is_root_slash() {
                    path_buf.push('/');
                }
            } else if parent_end_stack.is_empty() {
                // 分块并发或进入新兄弟子树时物化当前祖先前缀，子树内后续节点沿 path_buf 增量追加。
                self.format_node_into(dir_id, &mut path_buf);
            } else {
                if let Some(seg) = self.segments.get(node.seg_id) {
                    path_buf.push_str(seg);
                }
                path_buf.push('/');
            }

            let node_end = dfs.subtree_end[i] as usize;
            let eval_this = node.direct_refs > 0 || node.parent != DIR_NONE;
            if eval_this {
                let (val, subtree_constant) = eval(&path_buf);
                if subtree_constant {
                    let fill_end = node_end.min(end_dfs);
                    for &sub_dir_id in &dfs.dfs_order[i..fill_end] {
                        if self.nodes[sub_dir_id as usize].direct_refs > 0 {
                            emit(sub_dir_id, val);
                        }
                    }
                    path_buf.truncate(saved_len);
                    i = fill_end;
                    continue;
                }
                if node.direct_refs > 0 {
                    emit(dir_id, val);
                }
            }

            if i + 1 < node_end && i + 1 < end_dfs {
                depth_lens.push(saved_len);
                parent_end_stack.push(node_end);
            } else {
                path_buf.truncate(saved_len);
            }
            i += 1;
        }
    }

    pub(crate) fn remap_prefix(
        &mut self,
        old_prefix: &str,
        new_prefix: &str,
        case_insensitive: bool,
    ) -> Result<usize, IndexError> {
        if old_prefix == new_prefix {
            return Ok(0);
        }
        // 查找所有与 old_prefix 匹配的活跃根候选，仅在单一非根节点且目标无碰撞时就地迁移。
        let mut matched_roots = Vec::new();
        let mut buf = String::with_capacity(256);
        let mut active_count = 0usize;
        for (id, node) in self.nodes.iter().enumerate() {
            if !node.is_live() {
                continue;
            }
            buf.clear();
            self.format_node_into(id as u32, &mut buf);
            if eq_prefix_case(&buf, old_prefix, case_insensitive) {
                matched_roots.push(id as u32);
            }
            if node.direct_refs > 0 {
                let starts_hit = if case_insensitive {
                    if buf.is_ascii() && old_prefix.is_ascii() {
                        buf.len() >= old_prefix.len()
                            && buf.as_bytes()[..old_prefix.len()]
                                .eq_ignore_ascii_case(old_prefix.as_bytes())
                    } else {
                        buf.to_lowercase().starts_with(&old_prefix.to_lowercase())
                    }
                } else {
                    buf.starts_with(old_prefix)
                };
                if starts_hit {
                    active_count += 1;
                }
            }
        }
        if matched_roots.is_empty() && active_count == 0 {
            return Ok(0);
        }
        if matched_roots.len() != 1 || new_prefix.is_empty() || new_prefix == "/" {
            return Err(IndexError::InvalidReference);
        }
        let target_root = matched_roots[0];
        if self.nodes[target_root as usize].parent == DIR_NONE {
            return Err(IndexError::InvalidReference);
        }

        // 若目标前缀已存在（即使大小写或结构重合），回退由 fallback 全量重建并归并引用计数。
        if self.find_live_node(new_prefix).is_some() {
            return Err(IndexError::InvalidReference);
        }

        let new_trimmed = new_prefix.strip_suffix('/').unwrap_or(new_prefix);
        let (new_parent_path, new_last_seg) = match new_trimmed.rfind('/') {
            Some(pos) => new_trimmed.split_at(pos + 1),
            None => ("", new_trimmed),
        };
        let (new_parent_id, new_parent_created) = self.ensure_chain_node(new_parent_path)?;
        let new_seg_id = match self.segments.intern(new_last_seg) {
            Ok(sid) => sid,
            Err(err) => {
                if new_parent_created {
                    let _ = self.prune_dead_tail(new_parent_id);
                    self.invalidate_dfs();
                }
                return Err(err);
            }
        };
        if self.children.contains_key(&(new_parent_id, new_seg_id)) {
            self.segments.release(new_seg_id);
            if new_parent_created {
                let _ = self.prune_dead_tail(new_parent_id);
                self.invalidate_dfs();
            }
            return Err(IndexError::InvalidReference);
        }

        // 严禁将节点迁入自身或其后代子树，避免父子链成环导致无限循环。
        let mut check = new_parent_id;
        while check != DIR_NONE {
            if check == target_root {
                self.segments.release(new_seg_id);
                if new_parent_created {
                    let _ = self.prune_dead_tail(new_parent_id);
                    self.invalidate_dfs();
                }
                return Err(IndexError::InvalidReference);
            }
            check = self.nodes[check as usize].parent;
        }

        let old_node = self.nodes[target_root as usize];
        self.children.remove(&(old_node.parent, old_node.seg_id));
        self.nodes[old_node.parent as usize].child_count =
            self.nodes[old_node.parent as usize].child_count.saturating_sub(1);
        if old_node.seg_id != DIR_NONE {
            self.segments.release(old_node.seg_id);
        }

        // 先将节点挂接到新父节点再清理旧父链死尾，防止同父或祖先迁移时误释放仍在使用的 `new_parent_id`。
        self.nodes[target_root as usize].parent = new_parent_id;
        self.nodes[target_root as usize].seg_id = new_seg_id;
        self.children.insert((new_parent_id, new_seg_id), target_root);
        self.nodes[new_parent_id as usize].child_count =
            self.nodes[new_parent_id as usize].child_count.saturating_add(1);
        let _ = self.prune_dead_tail(old_node.parent);

        // 仅重算被迁移子树的 depth 与 is_hidden：单节点直接原地更新，有子树时 O(N) 一次扫描建邻接表。
        if self.nodes[target_root as usize].child_count == 0 {
            let node = self.nodes[target_root as usize];
            let pnode = self.nodes[node.parent as usize];
            let seg = self.segments.get(node.seg_id).unwrap_or("");
            let depth = pnode
                .depth
                .saturating_add(seg_depth_contribution(seg))
                .min(DIR_MAX_DEPTH);
            let hidden = pnode.is_hidden() || seg.starts_with('.');
            self.nodes[target_root as usize].depth = depth;
            self.nodes[target_root as usize].flags =
                DIR_FLAG_LIVE | if hidden { DIR_FLAG_HIDDEN } else { 0 };
        } else {
            let slot_len = self.nodes.len();
            let mut off = vec![0u32; slot_len + 2];
            for node in &self.nodes {
                if node.is_live() && node.parent != DIR_NONE {
                    off[node.parent as usize + 2] += 1;
                }
            }
            let mut total = 0u32;
            for slot in &mut off[1..=slot_len + 1] {
                total += *slot;
                *slot = total;
            }
            let mut children_list = vec![0u32; total as usize];
            for (dir_id, node) in self.nodes.iter().enumerate() {
                if node.is_live() && node.parent != DIR_NONE {
                    let cursor = &mut off[node.parent as usize + 1];
                    children_list[*cursor as usize] = dir_id as u32;
                    *cursor += 1;
                }
            }
            let mut bfs = vec![target_root];
            let mut cursor = 0usize;
            while cursor < bfs.len() {
                let cur = bfs[cursor];
                cursor += 1;
                let node = self.nodes[cur as usize];
                let pnode = self.nodes[node.parent as usize];
                let seg = self.segments.get(node.seg_id).unwrap_or("");
                let depth = pnode
                    .depth
                    .saturating_add(seg_depth_contribution(seg))
                    .min(DIR_MAX_DEPTH);
                let hidden = pnode.is_hidden() || seg.starts_with('.');
                self.nodes[cur as usize].depth = depth;
                self.nodes[cur as usize].flags =
                    DIR_FLAG_LIVE | if hidden { DIR_FLAG_HIDDEN } else { 0 };
                let s = off[cur as usize] as usize;
                let e = off[cur as usize + 1] as usize;
                bfs.extend_from_slice(&children_list[s..e]);
            }
        }
        self.invalidate_dfs();
        Ok(active_count)
    }

    pub fn validate_references(&self, counts: &[u32]) -> Result<(), IndexError> {
        if counts.len() != self.nodes.len() {
            return Err(IndexError::InvalidReference);
        }
        let mut counted_active = 0usize;
        for (dir_id, (&expected, node)) in counts.iter().zip(&self.nodes).enumerate() {
            if !node.is_live() {
                if expected != 0 || node.direct_refs != 0 || node.child_count != 0 {
                    return Err(IndexError::InvalidReference);
                }
                continue;
            }
            if node.direct_refs != expected {
                return Err(IndexError::InvalidReference);
            }
            if node.direct_refs == 0 && node.child_count == 0 {
                return Err(IndexError::InvalidReference);
            }
            if node.direct_refs > 0 {
                counted_active += 1;
            }
            let _ = dir_id;
        }
        if counted_active != self.active_dir_count {
            return Err(IndexError::InvalidReference);
        }
        Ok(())
    }

    pub fn cache_strings(&self) -> (Vec<String>, Vec<u32>) {
        let mut strings = Vec::with_capacity(self.active_dir_count);
        let mut remap = vec![DIR_NONE; self.nodes.len()];
        let mut buf = String::with_capacity(256);
        for (dir_id, node) in self.nodes.iter().enumerate() {
            if node.is_live() && node.direct_refs > 0 {
                remap[dir_id] = strings.len() as u32;
                buf.clear();
                self.format_node_into(dir_id as u32, &mut buf);
                strings.push(buf.clone());
            }
        }
        (strings, remap)
    }

    pub fn shrink_slots(&mut self) {
        self.segments.shrink_slots();
        self.nodes.shrink_to_fit();
        self.children.shrink_to_fit();
    }

    pub fn reserve_lookup(&mut self, count: usize) {
        self.children.reserve(count);
    }

    pub fn estimated_bytes(&self) -> usize {
        let children_bytes = self.children.capacity() * (std::mem::size_of::<((u32, u32), u32)>() + 1);
        let dfs_bytes = self.dfs_cache.get().map_or(0, DirDfsIndex::estimated_bytes);
        self.nodes.capacity() * std::mem::size_of::<DirNode>()
            + self.segments.estimated_bytes()
            + children_bytes
            + dfs_bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[inline]
    fn ref_parent_depth(parent: &str) -> usize {
        let mut count = 0usize;
        let mut in_seg = false;
        for &b in parent.as_bytes() {
            if b == b'/' || b == b'\\' {
                in_seg = false;
            } else if !in_seg {
                in_seg = true;
                count += 1;
            }
        }
        count.min(32)
    }

    #[inline]
    fn ref_parent_hidden(parent: &[u8]) -> bool {
        parent.first() == Some(&b'.') || parent.windows(2).any(|w| w == b"/.")
    }

    #[test]
    fn dir_tree_preserves_paths_metadata_cascade_prune_and_slot_reuse() {
        let samples = [
            "",
            "/",
            "/Users/alice/src/",
            "/Users/alice/src/deep/",
            "/Users/alice/.hidden/nested/",
            ".dotrel/sub/",
            "rel/dir/",
            "/a//b/",
            "/backslash/dir\\part/",
        ];
        let mut tree = DirTree::default();
        let mut ids = Vec::new();
        let mut hint = None;
        for &p in &samples {
            let id = tree.intern_with_hint(p, &mut hint).unwrap();
            ids.push((p, id));
            assert_eq!(tree.format_string(id).as_deref(), Some(p));
            assert_eq!(
                tree.meta(id),
                Some((ref_parent_depth(p), ref_parent_hidden(p.as_bytes())))
            );
            assert_eq!(tree.find(p), Some(id));
        }
        assert_eq!(tree.active_len(), samples.len());

        // 中间目录无直接文件时，find 必须返回 None，不泄露非活跃节点
        assert_eq!(tree.find("/Users/alice/"), None);

        // 释放深层隐藏路径触发级联修剪并复用空闲槽位
        let (_, hidden_id) = ids[4];
        tree.release(hidden_id);
        assert_eq!(tree.find("/Users/alice/.hidden/nested/"), None);
        assert_eq!(tree.format_string(hidden_id), None);
        assert_eq!(tree.active_len(), samples.len() - 1);

        let reused = tree.intern("/Users/bob/proj/").unwrap();
        assert_eq!(tree.format_string(reused).as_deref(), Some("/Users/bob/proj/"));
        assert_eq!(tree.active_len(), samples.len());
    }

    #[test]
    fn dir_tree_dfs_ranges_and_eval_subtree_skip_match_brute_force() {
        let mut tree = DirTree::default();
        let dirs = [
            "/work/Alpha/src/",
            "/work/alpha/docs/",
            "/work/Alpha/src/sub/",
            "/work/alphabet/raw/",
            "/other/Beta/",
            "rel/leaf/",
        ];
        let mut all_ids = Vec::new();
        for d in dirs {
            all_ids.push((d, tree.intern(d).unwrap()));
        }

        // 严格大小写与折叠树范围校验
        let collect_range = |prefix: &str| -> Vec<&'static str> {
            let dfs = tree.dfs_index();
            let mut matched = Vec::new();
            for r in tree.find_subtree_ranges_folded(prefix) {
                for &did in &dfs.dfs_order[r.dfs_start as usize..r.dfs_end as usize] {
                    if let Some((orig, _)) = all_ids.iter().find(|&&(_, id)| id == did) {
                        matched.push(*orig);
                    }
                }
            }
            matched.sort_unstable();
            matched
        };

        assert_eq!(
            collect_range("/work/alpha/"),
            vec!["/work/Alpha/src/", "/work/Alpha/src/sub/", "/work/alpha/docs/"]
        );
        assert_eq!(
            collect_range("/work/alpha"),
            vec![
                "/work/Alpha/src/",
                "/work/Alpha/src/sub/",
                "/work/alpha/docs/",
                "/work/alphabet/raw/",
            ]
        );
        let exact_pids = tree.find_exact_subtree_pids("/work/Alpha/");
        assert_eq!(exact_pids.len(), 2);

        // eval_dfs 子树单调跳过 vs 逐条暴力比对
        let mask = tree.eval_dfs(false, |parent| {
            let hit = parent.contains("/Alpha/");
            (hit, hit)
        });
        for (d, id) in all_ids {
            assert_eq!(mask[id as usize], d.contains("/Alpha/"));
        }
    }

    #[test]
    fn dir_tree_remap_prefix_moves_subtree_in_place() {
        let mut tree = DirTree::default();
        let p1 = tree.intern("/Volumes/Share/").unwrap();
        let p2 = tree.intern("/Volumes/Share/sub/.hidden/").unwrap();
        let p3 = tree.intern("/Volumes/ShareExtra/").unwrap();

        let count = tree
            .remap_prefix("/Volumes/Share/", "/Volumes/Moved/Vol/", false)
            .unwrap();
        assert_eq!(count, 2);
        assert_eq!(tree.format_string(p1).as_deref(), Some("/Volumes/Moved/Vol/"));
        assert_eq!(
            tree.format_string(p2).as_deref(),
            Some("/Volumes/Moved/Vol/sub/.hidden/")
        );
        assert_eq!(tree.meta(p2), Some((5, true)));
        assert_eq!(tree.format_string(p3).as_deref(), Some("/Volumes/ShareExtra/"));
        assert_eq!(tree.find("/Volumes/Share/"), None);
        assert_eq!(tree.find("/Volumes/Moved/Vol/"), Some(p1));

        let mut reusable = String::new();
        assert!(tree.format_into(p1, &mut reusable));
        assert_eq!(reusable, "/Volumes/Moved/Vol/");
        assert!(tree.format_into(p3, &mut reusable));
        assert_eq!(reusable, "/Volumes/ShareExtra/");
    }

    #[test]
    fn dir_tree_remap_prefix_rejects_cycle_and_cleans_old_parent() {
        let mut tree = DirTree::default();
        let _ = tree.intern("/Volumes/Share/sub/").unwrap();

        // Moving a directory into its own descendant must be rejected without mutating the tree.
        let err = tree
            .remap_prefix("/Volumes/Share/", "/Volumes/Share/sub/nested/", false)
            .unwrap_err();
        assert!(matches!(err, crate::compact_index::IndexError::InvalidReference));
        assert!(tree.find("/Volumes/Share/sub/").is_some());

        // Moving to a sibling under a new root cleans up the now-empty /Volumes/ old parent chain.
        let moved = tree
            .remap_prefix("/Volumes/Share/", "/Mounted/Share/", false)
            .unwrap();
        assert_eq!(moved, 1);
        assert!(tree.find("/Volumes/Share/").is_none());
        assert!(tree.find("/Mounted/Share/sub/").is_some());
    }
}
