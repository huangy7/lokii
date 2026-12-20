//! FSEvents 增量事件流的共享会话机制：防抖合并队列与用户态丢事件后的静默重放计数。
//!
//! 主索引服务与外置卷分片各自消费一条事件流，二者对单个事件「意味着什么」的判定不同
//! （如 `IDS_WRAPPED` 对主索引触发全量对账，对外置卷则升级为日志失效待确认），
//! 但合并窗口、批次上限、超时计算与重放次数上限必须完全一致。这些时序规则集中在此处，
//! 两条事件循环只保留各自的事件判定。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::watcher::Change;

/// 轻量小批次快车道静默防抖：单次编辑/创建/删除 <= 16 条且未触发突发门限时，15ms 即刷入索引。
pub(crate) const FAST_DEBOUNCE_MS: u64 = 15;
/// 快车道允许的最多待合并路径数。
const FAST_BATCH_MAX_PATHS: usize = 16;
/// 1 秒滑动窗口内达到该事件数则触发突发升级（退出 15ms 快车道）。
const BURST_EVENTS_PER_SEC: u32 = 64;
/// 单批内同一父目录下变更超过该阈值时升级为常规批量合并窗口。
const HOT_DIR_EVENT_LIMIT: u32 = 8;
/// 静默多久视为常规批量事件已经落定，可以刷入索引。
pub(crate) const DEFAULT_DEBOUNCE_MS: u64 = 500;
/// 连续事件最长合并窗口：持续高频写入时也至少每隔这么久刷一次。
pub(crate) const MAX_DEBOUNCE: Duration = Duration::from_millis(2000);
/// 一批最多容纳的路径数，超过立即刷入以限制单批写锁时长。
pub(crate) const MAX_BATCH_SIZE: usize = 10_000;
/// 嘈杂构建/缓存目录事件静默等待时间。
pub(crate) const NOISY_QUIET: Duration = Duration::from_secs(5);
/// 嘈杂目录事件最长延后上限，确保最终收敛入库。
pub(crate) const NOISY_MAX: Duration = Duration::from_secs(60);
/// `CACHEDIR.TAG` 探测结果记忆化缓存上限（防长期运行体积膨胀）。
const CACHEDIR_CACHE_MAX: usize = 512;
/// 仅用户态丢事件时，静默这么久后从已应用位置重开流重放。
pub(crate) const GAP_QUIET: Duration = Duration::from_secs(2);
/// 连续重放这么多次仍丢事件则放弃重放，交由各域的兜底策略（全量对账或待确认）。
pub(crate) const GAP_REPLAYS: u32 = 3;

/// 三级自适应按路径合并与防抖队列：
/// - Tier 1 (15ms): 常规轻量编辑（<= 16 路径、无单目录爆发、速率 < 64/s）
/// - Tier 2 (500ms / 2s): 常规批量变更（git checkout / 解压 / 大批操作）
/// - Tier 3 (5s / 60s): 嘈杂构建与缓存目录（`node_modules`、`target`、`CACHEDIR.TAG` 等）
#[derive(Default)]
pub(crate) struct EventBatcher {
    pending: HashMap<PathBuf, Change>,
    deferred_noisy: HashMap<PathBuf, Change>,
    first_pending: Option<Instant>,
    last_pending: Option<Instant>,
    first_noisy: Option<Instant>,
    last_noisy: Option<Instant>,
    events: usize,
    noisy_events: usize,
    rate_window_start: Option<Instant>,
    rate_window_events: u32,
    burst_until: Option<Instant>,
    dir_counts: HashMap<PathBuf, u32>,
    hot_dir_triggered: bool,
    cachedir_tags: HashMap<PathBuf, bool>,
    disable_fast_lane: bool,
    skip_cachedir_tag_probe: bool,
}

fn is_static_noisy_component(name: &str) -> bool {
    matches!(
        name,
        "node_modules" | "target" | ".build" | "__pycache__" | ".gradle" | ".next" | ".nuxt"
    ) || name.eq_ignore_ascii_case("DerivedData")
        || name.eq_ignore_ascii_case("Caches")
}

impl EventBatcher {
    /// 为网络卷创建合并队列：禁用 15ms 快车道以使用 500ms/2s 合并窗口，并跳过同步 `CACHEDIR.TAG` 磁盘探测。
    pub(crate) fn for_network() -> Self {
        Self {
            disable_fast_lane: true,
            skip_cachedir_tag_probe: true,
            ..Self::default()
        }
    }

    fn is_noisy_path(&mut self, path: &Path) -> bool {
        if path.components().any(|c| {
            c.as_os_str()
                .to_str()
                .is_some_and(is_static_noisy_component)
        }) {
            return true;
        }
        if self.skip_cachedir_tag_probe {
            return false;
        }
        for ancestor in path.ancestors().skip(1).take(4) {
            if ancestor.as_os_str().is_empty() || ancestor == Path::new("/") {
                break;
            }
            if let Some(&tagged) = self.cachedir_tags.get(ancestor) {
                if tagged {
                    return true;
                }
                continue;
            }
            let has_tag = ancestor.join("CACHEDIR.TAG").is_file();
            if self.cachedir_tags.len() >= CACHEDIR_CACHE_MAX {
                self.cachedir_tags.clear();
            }
            self.cachedir_tags.insert(ancestor.to_path_buf(), has_tag);
            if has_tag {
                return true;
            }
        }
        false
    }

    /// 合并一条路径变更：按路径噪音分级分流至主队列或低频延迟队列，并维护 1 秒速率与热目录突发升级状态。
    pub fn enqueue(&mut self, path: PathBuf, flags: u32, inode: Option<u64>) {
        let now = Instant::now();
        if self
            .rate_window_start
            .is_none_or(|start| now.saturating_duration_since(start) >= Duration::from_secs(1))
        {
            self.rate_window_start = Some(now);
            self.rate_window_events = 0;
        }
        self.rate_window_events = self.rate_window_events.saturating_add(1);
        if self.rate_window_events >= BURST_EVENTS_PER_SEC {
            self.burst_until = Some(now + Duration::from_secs(2));
        }

        if self.is_noisy_path(&path) {
            let change = self.deferred_noisy.entry(path).or_default();
            change.flags |= flags;
            change.inode = inode.or(change.inode);
            self.noisy_events += 1;
            self.first_noisy.get_or_insert(now);
            self.last_noisy = Some(now);
            return;
        }

        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                if let Some(count) = self.dir_counts.get_mut(parent) {
                    *count = count.saturating_add(1);
                    if *count > HOT_DIR_EVENT_LIMIT {
                        self.hot_dir_triggered = true;
                    }
                } else {
                    self.dir_counts.insert(parent.to_path_buf(), 1);
                }
            }
        }

        let change = self.pending.entry(path).or_default();
        change.flags |= flags;
        change.inode = inode.or(change.inode);
        self.events += 1;
        self.first_pending.get_or_insert(now);
        self.last_pending = Some(now);
    }

    /// 已有窗口时保持起点不变，否则从现在开启合并窗口。
    pub fn touch(&mut self) {
        let now = Instant::now();
        self.first_pending.get_or_insert(now);
        self.last_pending.get_or_insert(now);
    }

    /// 从现在重新开启合并窗口（范围补扫等需要尽快在下一个静默点刷入的场景）。
    pub fn restart_window(&mut self) {
        let now = Instant::now();
        self.first_pending = Some(now);
        self.last_pending = Some(now);
    }

    #[cfg(test)]
    pub fn has_window(&self) -> bool {
        self.first_pending.is_some()
    }

    #[inline]
    pub(crate) fn is_fast_lane(&self) -> bool {
        !self.disable_fast_lane
            && !self.pending.is_empty()
            && self.pending.len() <= FAST_BATCH_MAX_PATHS
            && !self.hot_dir_triggered
            && self.burst_until.is_none_or(|until| Instant::now() >= until)
    }

    #[inline]
    fn normal_is_due(&self, quiet: bool) -> bool {
        if self.pending.is_empty() && self.first_pending.is_none() {
            return quiet && self.deferred_noisy.is_empty();
        }
        quiet
            || self.first_pending.is_some_and(|t| t.elapsed() >= MAX_DEBOUNCE)
            || self.pending.len() >= MAX_BATCH_SIZE
    }

    #[inline]
    fn noisy_is_due(&self) -> bool {
        !self.deferred_noisy.is_empty()
            && (self.last_noisy.is_some_and(|t| t.elapsed() >= NOISY_QUIET)
                || self.first_noisy.is_some_and(|t| t.elapsed() >= NOISY_MAX)
                || self.deferred_noisy.len() >= MAX_BATCH_SIZE)
    }

    /// 下一次等待事件的超时：
    /// - Tier 1 快车道返回剩余 `15ms` 静默等待，同时受 `MAX_DEBOUNCE` 上限约束；
    /// - Tier 2 返回 `500ms` 常规窗口（受 `MAX_DEBOUNCE` 约束）；
    /// - Tier 3 仅含嘈杂目录事件时仍上限 `500ms`，避免阻塞控制面与配置变更轮询。
    pub fn debounce_timeout(&self) -> Duration {
        let default = Duration::from_millis(DEFAULT_DEBOUNCE_MS);
        if self.is_fast_lane() {
            let fast = Duration::from_millis(FAST_DEBOUNCE_MS);
            let rem_quiet = match self.last_pending {
                Some(last) => fast.saturating_sub(last.elapsed()),
                None => fast,
            };
            let rem_max = match self.first_pending {
                Some(first) => MAX_DEBOUNCE.saturating_sub(first.elapsed()),
                None => fast,
            };
            return rem_quiet.min(rem_max);
        }
        if !self.pending.is_empty() || self.first_pending.is_some() {
            return match self.first_pending {
                Some(first) => default.min(MAX_DEBOUNCE.saturating_sub(first.elapsed())),
                None => default,
            };
        }
        if !self.deferred_noisy.is_empty() {
            let rem_quiet = match self.last_noisy {
                Some(last) => NOISY_QUIET.saturating_sub(last.elapsed()),
                None => NOISY_QUIET,
            };
            let rem_max = match self.first_noisy {
                Some(first) => NOISY_MAX.saturating_sub(first.elapsed()),
                None => NOISY_MAX,
            };
            return default.min(rem_quiet).min(rem_max);
        }
        default
    }

    /// 精确计算主队列剩余防抖等待时间，供网络卷与 `ShallowDirQueue` 复用同一 `recv_timeout` 时避免被浅层定时唤醒截断静默窗口。
    pub fn remaining_debounce_timeout(&self) -> Duration {
        let default = Duration::from_millis(DEFAULT_DEBOUNCE_MS);
        if self.is_fast_lane() {
            return self.debounce_timeout();
        }
        if !self.pending.is_empty() || self.first_pending.is_some() {
            let rem_quiet = match self.last_pending {
                Some(last) => default.saturating_sub(last.elapsed()),
                None => default,
            };
            let rem_max = match self.first_pending {
                Some(first) => MAX_DEBOUNCE.saturating_sub(first.elapsed()),
                None => default,
            };
            return rem_quiet.min(rem_max);
        }
        self.debounce_timeout()
    }

    /// 自最后一次普通事件入队以来，是否已满静默等待阈值。
    pub fn is_quiet_elapsed(&self) -> bool {
        let min_quiet = if self.is_fast_lane() {
            Duration::from_millis(FAST_DEBOUNCE_MS)
        } else {
            Duration::from_millis(DEFAULT_DEBOUNCE_MS)
        };
        self.last_pending.is_none_or(|t| t.elapsed() >= min_quiet)
    }

    /// 是否应当刷入：主队列到期、延迟嘈杂队列到期，或双方均空时沿用 `quiet` 空轮询信号。
    pub fn is_due(&self, quiet: bool) -> bool {
        if self.pending.is_empty()
            && self.first_pending.is_none()
            && !self.deferred_noisy.is_empty()
        {
            return self.noisy_is_due();
        }
        self.normal_is_due(quiet) || self.noisy_is_due()
    }

    pub fn is_empty(&self) -> bool {
        self.pending.is_empty() && self.deferred_noisy.is_empty()
    }

    /// 仅取出当前已到期的队列变更；未到期的嘈杂目录事件保留在延迟队列中等待后续静默收敛。
    pub fn take_due(&mut self, quiet: bool) -> (HashMap<PathBuf, Change>, usize) {
        let drain_normal =
            self.normal_is_due(quiet) && (!self.pending.is_empty() || self.first_pending.is_some());
        let drain_noisy = self.noisy_is_due();
        let mut out = if drain_normal {
            self.first_pending = None;
            self.last_pending = None;
            self.dir_counts.clear();
            self.hot_dir_triggered = false;
            std::mem::take(&mut self.pending)
        } else {
            HashMap::new()
        };
        let mut count = if drain_normal {
            std::mem::take(&mut self.events)
        } else {
            0
        };
        if drain_noisy {
            self.first_noisy = None;
            self.last_noisy = None;
            count += std::mem::take(&mut self.noisy_events);
            let noisy = std::mem::take(&mut self.deferred_noisy);
            if out.is_empty() {
                out = noisy;
            } else {
                for (path, change) in noisy {
                    let entry = out.entry(path).or_default();
                    entry.flags |= change.flags;
                    entry.inode = change.inode.or(entry.inode);
                }
            }
        }
        (out, count)
    }

    /// 取出全部待刷入变更（合并主队列与延迟队列）及其原始事件数，并关闭全部合并窗口。
    pub fn take(&mut self) -> (HashMap<PathBuf, Change>, usize) {
        self.first_pending = None;
        self.last_pending = None;
        self.first_noisy = None;
        self.last_noisy = None;
        self.dir_counts.clear();
        self.hot_dir_triggered = false;
        let mut out = std::mem::take(&mut self.pending);
        let noisy = std::mem::take(&mut self.deferred_noisy);
        for (path, change) in noisy {
            let entry = out.entry(path).or_default();
            entry.flags |= change.flags;
            entry.inode = change.inode.or(entry.inode);
        }
        let events = std::mem::take(&mut self.events) + std::mem::take(&mut self.noisy_events);
        (out, events)
    }

    /// 丢弃未刷入的变更（重开流后会重新送达，应用按磁盘现状收敛，可重复）。
    pub fn clear(&mut self) {
        self.pending.clear();
        self.deferred_noisy.clear();
        self.events = 0;
        self.noisy_events = 0;
        self.first_pending = None;
        self.last_pending = None;
        self.first_noisy = None;
        self.last_noisy = None;
        self.dir_counts.clear();
        self.hot_dir_triggered = false;
    }

    #[cfg(test)]
    pub fn backdate_window(&mut self, by: Duration) {
        let at = Instant::now() - by;
        self.first_pending = Some(at);
        self.last_pending = Some(at);
    }

    #[cfg(test)]
    pub fn backdate_noisy(&mut self, first_by: Duration, last_by: Duration) {
        let now = Instant::now();
        self.first_noisy = Some(now - first_by);
        self.last_noisy = Some(now - last_by);
    }
}

/// 静默期满后的处置。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum GapDecision {
    /// 从已应用位置重开流补齐丢失的事件
    Replay,
    /// 连续重放仍在丢事件，交由各域兜底
    GiveUp,
}

/// 用户态丢事件后的静默重放计数：丢事件时冻结已应用位置，静默期满后从该位置重开流补齐。
pub(crate) struct GapReplay {
    since: Option<Instant>,
    replays: u32,
    quiet: Duration,
}

impl GapReplay {
    pub fn new(quiet: Duration) -> Self {
        Self {
            since: None,
            replays: 0,
            quiet,
        }
    }

    /// 记录一次丢事件；静默计时从这次重新开始。
    pub fn freeze(&mut self) {
        self.since = Some(Instant::now());
    }

    /// 是否处于等待重放的冻结期（期间不得推进已应用位置）。
    pub fn is_frozen(&self) -> bool {
        self.since.is_some()
    }

    /// 若下一次重放到期将放弃：用于在丢事件到达时立即走兜底策略，而不必再等一个静默窗口。
    pub fn next_replay_gives_up(&self) -> bool {
        self.replays >= GAP_REPLAYS
    }

    /// 冻结期剩余静默时长；未冻结时为 `None`。
    pub fn remaining_quiet(&self) -> Option<Duration> {
        self.since.map(|at| self.quiet.saturating_sub(at.elapsed()))
    }

    /// 静默期满则结束冻结并计入一次重放：未超过上限时应从已应用位置重开流，否则放弃重放。
    pub fn take_due(&mut self) -> Option<GapDecision> {
        let at = self.since?;
        if at.elapsed() < self.quiet {
            return None;
        }
        self.since = None;
        self.replays = self.replays.saturating_add(1);
        Some(if self.replays > GAP_REPLAYS {
            GapDecision::GiveUp
        } else {
            GapDecision::Replay
        })
    }

    /// 历史事件已完整送达且没有新的丢事件：重放成功，清零连续重放计数。
    pub fn history_caught_up(&mut self) {
        if self.since.is_none() {
            self.replays = 0;
        }
    }

    /// 索引已由全量扫描重建为与磁盘一致，之前的丢事件全部作废。
    pub fn reset(&mut self) {
        self.since = None;
        self.replays = 0;
    }

    #[cfg(test)]
    pub fn replays(&self) -> u32 {
        self.replays
    }

    #[cfg(test)]
    pub fn backdate(&mut self, by: Duration) {
        self.since = Some(Instant::now() - by);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enqueue_merges_flags_and_keeps_latest_inode() {
        let mut batch = EventBatcher::default();
        batch.enqueue(PathBuf::from("/a"), 0b01, Some(7));
        batch.enqueue(PathBuf::from("/a"), 0b10, None);
        batch.enqueue(PathBuf::from("/b"), 0b01, None);

        let (changes, events) = batch.take();
        assert_eq!(events, 3);
        assert_eq!(changes.len(), 2);
        let a = &changes[&PathBuf::from("/a")];
        assert_eq!(a.flags, 0b11);
        assert_eq!(a.inode, Some(7));
        assert!(!batch.has_window(), "取出后关闭合并窗口");
    }

    #[test]
    fn timeout_shrinks_to_remaining_max_window_and_overdue_is_due() {
        let mut batch = EventBatcher::default();
        assert_eq!(batch.debounce_timeout(), Duration::from_millis(DEFAULT_DEBOUNCE_MS));
        assert!(!batch.is_due(false));

        batch.enqueue(PathBuf::from("/a"), 1, None);
        batch.backdate_window(MAX_DEBOUNCE - Duration::from_millis(100));
        assert!(batch.debounce_timeout() <= Duration::from_millis(100));
        assert!(!batch.is_due(false));

        batch.backdate_window(MAX_DEBOUNCE);
        assert_eq!(batch.debounce_timeout(), Duration::ZERO);
        assert!(batch.is_due(false), "超过最长合并窗口必须刷入");
        assert!(batch.is_due(true));
    }

    #[test]
    fn full_batch_is_due_without_waiting() {
        let mut batch = EventBatcher::default();
        for i in 0..MAX_BATCH_SIZE {
            batch.enqueue(PathBuf::from(format!("/f{i}")), 1, None);
        }
        assert!(batch.is_due(false));
        batch.clear();
        assert!(batch.is_empty());
        assert!(!batch.is_due(false));
    }

    #[test]
    fn gap_replays_until_exhausted_and_resets_after_history_catch_up() {
        let mut gap = GapReplay::new(GAP_QUIET);
        assert_eq!(gap.take_due(), None);

        for round in 1..=GAP_REPLAYS {
            assert!(!gap.next_replay_gives_up());
            gap.freeze();
            assert!(gap.is_frozen());
            assert_eq!(gap.take_due(), None, "静默期未满不得重放");
            gap.backdate(GAP_QUIET);
            assert_eq!(gap.take_due(), Some(GapDecision::Replay));
            assert_eq!(gap.replays(), round);
            assert!(!gap.is_frozen());
        }
        assert!(gap.next_replay_gives_up());

        gap.freeze();
        gap.history_caught_up();
        assert!(gap.next_replay_gives_up(), "冻结期内送达的历史完成不代表重放成功");
        gap.backdate(GAP_QUIET);
        assert_eq!(gap.take_due(), Some(GapDecision::GiveUp));

        gap.history_caught_up();
        assert_eq!(gap.replays(), 0, "历史补齐后清零连续重放计数");

        gap.freeze();
        gap.reset();
        assert!(!gap.is_frozen());
    }

    #[test]
    fn fast_lane_targets_15ms_and_escalates_on_hot_dir_or_burst_rate() {
        let mut batch = EventBatcher::default();
        batch.enqueue(PathBuf::from("/proj/src/a.rs"), 1, None);
        assert!(batch.is_fast_lane());
        assert!(batch.debounce_timeout() <= Duration::from_millis(FAST_DEBOUNCE_MS));
        assert!(!batch.is_due(false));
        assert!(batch.is_due(true));

        // 同一目录超过 HOT_DIR_EVENT_LIMIT 触发突发升级，退出 15ms 快车道
        for i in 0..=HOT_DIR_EVENT_LIMIT {
            batch.enqueue(PathBuf::from(format!("/proj/src/f{i}.rs")), 1, None);
        }
        assert!(!batch.is_fast_lane());
        assert!(batch.debounce_timeout() > Duration::from_millis(FAST_DEBOUNCE_MS));

        let (drained, _) = batch.take();
        assert_eq!(drained.len(), 1 + HOT_DIR_EVENT_LIMIT as usize + 1);
        // 清空热目录标记后新单事件恢复快车道
        batch.enqueue(PathBuf::from("/proj/src/single.rs"), 1, None);
        assert!(batch.is_fast_lane());

        // 超过 FAST_BATCH_MAX_PATHS 不同目录路径同样升级为常规合并窗口
        for i in 0..FAST_BATCH_MAX_PATHS {
            batch.enqueue(PathBuf::from(format!("/dir_{i}/file.rs")), 1, None);
        }
        assert!(!batch.is_fast_lane());
        batch.clear();

        // 1 秒内达到 BURST_EVENTS_PER_SEC 自动退避为常规 500ms 窗口，即使清空后单文件也在退避期内
        for i in 0..BURST_EVENTS_PER_SEC {
            batch.enqueue(PathBuf::from(format!("/burst_{i}/file.rs")), 1, None);
        }
        let _ = batch.take();
        batch.enqueue(PathBuf::from("/proj/after_burst.rs"), 1, None);
        assert!(!batch.is_fast_lane());
    }

    #[test]
    fn noisy_paths_defer_until_quiet_or_max_while_normal_lane_flushes_fast() {
        let tmp = tempfile::tempdir().unwrap();
        let cachedir = tmp.path().join("my_cache");
        std::fs::create_dir_all(&cachedir).unwrap();
        std::fs::write(cachedir.join("CACHEDIR.TAG"), b"Signature: 8a477f597d28d172789f06886806bc55\n").unwrap();

        let mut batch = EventBatcher::default();
        batch.enqueue(PathBuf::from("/repo/node_modules/pkg/index.js"), 1, None);
        batch.enqueue(PathBuf::from("/repo/target/debug/lokii"), 1, None);
        batch.enqueue(cachedir.join("blob.bin"), 1, None);

        // 仅嘈杂队列时，500ms idle poll (`quiet = true`) 不会提前刷新，超时仍受 DEFAULT_DEBOUNCE_MS 限制
        assert!(!batch.is_due(false));
        assert!(!batch.is_due(true));
        assert!(batch.debounce_timeout() <= Duration::from_millis(DEFAULT_DEBOUNCE_MS));
        let (early, _) = batch.take_due(true);
        assert!(early.is_empty());
        assert!(!batch.is_empty());

        // 混合常规文件 + 嘈杂文件：take_due(true) 仅刷出常规文件，嘈杂文件继续延后
        batch.enqueue(PathBuf::from("/repo/src/lib.rs"), 1, None);
        assert!(batch.is_fast_lane());
        assert!(batch.is_due(true));
        let (normal_only, normal_events) = batch.take_due(true);
        assert_eq!(normal_events, 1);
        assert!(normal_only.contains_key(&PathBuf::from("/repo/src/lib.rs")));
        assert!(!normal_only.contains_key(&PathBuf::from("/repo/target/debug/lokii")));
        assert!(!batch.is_empty());

        // 达到 NOISY_QUIET 时 take_due 到期刷出全部嘈杂路径
        batch.backdate_noisy(NOISY_QUIET, NOISY_QUIET);
        assert!(batch.is_due(false));
        let (noisy_due, noisy_events) = batch.take_due(false);
        assert_eq!(noisy_events, 3);
        assert_eq!(noisy_due.len(), 3);
        assert!(batch.is_empty());
    }

    #[test]
    fn network_batcher_disables_fast_lane_and_cachedir_probe() {
        let tmp = tempfile::tempdir().unwrap();
        let cachedir = tmp.path().join("smb_cachedir");
        std::fs::create_dir_all(&cachedir).unwrap();
        std::fs::write(
            cachedir.join("CACHEDIR.TAG"),
            b"Signature: 8a477f597d28d172789f06886806bc55\n",
        )
        .unwrap();

        let mut batch = EventBatcher::for_network();
        // 即使目录下存在 CACHEDIR.TAG，网络批次也跳过远端 stat 探测，将其留在常规 500ms 队列
        batch.enqueue(cachedir.join("blob.bin"), 1, None);
        assert!(!batch.is_fast_lane());
        assert!(batch.debounce_timeout() > Duration::from_millis(FAST_DEBOUNCE_MS));
        assert!(batch.is_due(true));
        let (due, count) = batch.take_due(true);
        assert_eq!(count, 1);
        assert!(due.contains_key(&cachedir.join("blob.bin")));

        // 静态嘈杂目录名仍在内存直接识别并延迟
        batch.enqueue(PathBuf::from("/Volumes/NAS/proj/node_modules/pkg.js"), 1, None);
        assert!(!batch.is_due(true));
        assert!(!batch.is_empty());
    }
}
