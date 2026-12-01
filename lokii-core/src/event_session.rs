//! FSEvents 增量事件流的共享会话机制：防抖合并队列与用户态丢事件后的静默重放计数。
//!
//! 主索引服务与外置卷分片各自消费一条事件流，二者对单个事件「意味着什么」的判定不同
//! （如 `IDS_WRAPPED` 对主索引触发全量对账，对外置卷则升级为日志失效待确认），
//! 但合并窗口、批次上限、超时计算与重放次数上限必须完全一致。这些时序规则集中在此处，
//! 两条事件循环只保留各自的事件判定。

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::watcher::Change;

/// 静默多久视为一批事件已经落定，可以刷入索引。
pub(crate) const DEFAULT_DEBOUNCE_MS: u64 = 500;
/// 连续事件最长合并窗口：持续高频写入时也至少每隔这么久刷一次。
pub(crate) const MAX_DEBOUNCE: Duration = Duration::from_millis(2000);
/// 一批最多容纳的路径数，超过立即刷入以限制单批写锁时长。
pub(crate) const MAX_BATCH_SIZE: usize = 10_000;
/// 仅用户态丢事件时，静默这么久后从已应用位置重开流重放。
pub(crate) const GAP_QUIET: Duration = Duration::from_secs(2);
/// 连续重放这么多次仍丢事件则放弃重放，交由各域的兜底策略（全量对账或待确认）。
pub(crate) const GAP_REPLAYS: u32 = 3;

/// 按路径合并的待刷入变更队列与合并窗口计时。
#[derive(Default)]
pub(crate) struct EventBatcher {
    pending: HashMap<PathBuf, Change>,
    first_pending: Option<Instant>,
    events: usize,
}

impl EventBatcher {
    /// 合并一条路径变更：标志位按位累积，inode 取最新的非空值。
    pub fn enqueue(&mut self, path: PathBuf, flags: u32, inode: Option<u64>) {
        let change = self.pending.entry(path).or_default();
        change.flags |= flags;
        change.inode = inode.or(change.inode);
        self.events += 1;
        self.touch();
    }

    /// 已有窗口时保持起点不变，否则从现在开启合并窗口。
    pub fn touch(&mut self) {
        self.first_pending.get_or_insert_with(Instant::now);
    }

    /// 从现在重新开启合并窗口（范围补扫等需要尽快在下一个静默点刷入的场景）。
    pub fn restart_window(&mut self) {
        self.first_pending = Some(Instant::now());
    }

    #[cfg(test)]
    pub fn has_window(&self) -> bool {
        self.first_pending.is_some()
    }

    /// 下一次等待事件的超时：常规静默窗口，但不超过最长合并窗口的剩余时间。
    pub fn debounce_timeout(&self) -> Duration {
        let debounce = Duration::from_millis(DEFAULT_DEBOUNCE_MS);
        match self.first_pending {
            Some(first) => debounce.min(MAX_DEBOUNCE.saturating_sub(first.elapsed())),
            None => debounce,
        }
    }

    /// 是否应当刷入：已静默、已超过最长合并窗口，或批次已满。
    pub fn is_due(&self, quiet: bool) -> bool {
        quiet
            || self.first_pending.is_some_and(|t| t.elapsed() >= MAX_DEBOUNCE)
            || self.pending.len() >= MAX_BATCH_SIZE
    }

    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    /// 取出全部待刷入变更与其对应的原始事件数，并关闭合并窗口。
    pub fn take(&mut self) -> (HashMap<PathBuf, Change>, usize) {
        self.first_pending = None;
        (
            std::mem::take(&mut self.pending),
            std::mem::take(&mut self.events),
        )
    }

    /// 丢弃未刷入的变更（重开流后会重新送达，应用按磁盘现状收敛，可重复）。
    pub fn clear(&mut self) {
        self.pending.clear();
        self.events = 0;
        self.first_pending = None;
    }

    #[cfg(test)]
    pub fn backdate_window(&mut self, by: Duration) {
        self.first_pending = Some(Instant::now() - by);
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
}
