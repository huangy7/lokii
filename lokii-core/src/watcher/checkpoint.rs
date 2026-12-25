//! 主索引检查点与范围同步状态的单互斥体封装。
//!
//! 将原先分散在 6 个独立原子/锁中的 `applied`、`fingerprint`、`applied_snapshot`、
//! `pending_snapshot_active`、`scope_dirty_seq`、`applied_scope_seq` 收拢为单把互斥锁，
//! 结构上杜绝跨字段撕裂读取与二次 `is_persist_safe()` 校验夹心。

use parking_lot::Mutex;

use crate::cache::Checkpoint;
use crate::scope_diff::PrimaryScopeSnapshot;

struct CheckpointInner {
    applied: u64,
    fingerprint: u64,
    applied_snapshot: PrimaryScopeSnapshot,
    pending_snapshot_active: bool,
    scope_dirty_seq: u64,
    applied_scope_seq: u64,
}

impl CheckpointInner {
    #[inline]
    fn is_persist_safe(&self) -> bool {
        !self.pending_snapshot_active && self.scope_dirty_seq == self.applied_scope_seq
    }
}

/// 跨监听线程与外部 `WatcherHandle` 共享的原子检查点状态。
pub(in crate::watcher) struct PrimaryCheckpointState {
    inner: Mutex<CheckpointInner>,
}

impl PrimaryCheckpointState {
    pub(in crate::watcher) fn new(applied: u64, snapshot: PrimaryScopeSnapshot) -> Self {
        let fingerprint = snapshot.fingerprint_fnv1a();
        Self {
            inner: Mutex::new(CheckpointInner {
                applied,
                fingerprint,
                applied_snapshot: snapshot,
                pending_snapshot_active: false,
                scope_dirty_seq: 0,
                applied_scope_seq: 0,
            }),
        }
    }

    pub(in crate::watcher) fn is_persist_safe(&self) -> bool {
        self.inner.lock().is_persist_safe()
    }

    pub(in crate::watcher) fn mark_scope_dirty(&self) -> u64 {
        let mut guard = self.inner.lock();
        guard.scope_dirty_seq += 1;
        guard.scope_dirty_seq
    }

    pub(in crate::watcher) fn scope_dirty_seq(&self) -> u64 {
        self.inner.lock().scope_dirty_seq
    }

    pub(in crate::watcher) fn is_scope_dirty(&self) -> (u64, bool) {
        let guard = self.inner.lock();
        (
            guard.scope_dirty_seq,
            guard.scope_dirty_seq != guard.applied_scope_seq,
        )
    }

    pub(in crate::watcher) fn advance_applied_scope_seq(&self, seq: u64) {
        let mut guard = self.inner.lock();
        if seq > guard.applied_scope_seq {
            guard.applied_scope_seq = seq;
        }
    }

    pub(in crate::watcher) fn applied(&self) -> u64 {
        self.inner.lock().applied
    }

    pub(in crate::watcher) fn set_applied(&self, event_id: u64) {
        self.inner.lock().applied = event_id;
    }

    pub(in crate::watcher) fn advance_applied(&self, seen: u64) {
        let mut guard = self.inner.lock();
        if seen > guard.applied {
            guard.applied = seen;
        }
    }

    pub(in crate::watcher) fn fingerprint(&self) -> u64 {
        self.inner.lock().fingerprint
    }

    pub(in crate::watcher) fn current_applied_snapshot(&self) -> PrimaryScopeSnapshot {
        self.inner.lock().applied_snapshot.clone()
    }

    pub(in crate::watcher) fn set_pending_snapshot_active(&self, active: bool) {
        self.inner.lock().pending_snapshot_active = active;
    }

    #[cfg(test)]
    pub(in crate::watcher) fn is_pending_snapshot_active(&self) -> bool {
        self.inner.lock().pending_snapshot_active
    }

    pub(in crate::watcher) fn set_applied_snapshot(&self, snapshot: PrimaryScopeSnapshot) {
        let fp = snapshot.fingerprint_fnv1a();
        let mut guard = self.inner.lock();
        guard.applied_snapshot = snapshot;
        guard.fingerprint = fp;
    }

    /// 原子提交增量快照更新：同时更新快照、指纹、复位补扫标记并推进已对账序号。
    pub(in crate::watcher) fn commit_incremental_snapshot(
        &self,
        snapshot: PrimaryScopeSnapshot,
        applied_seq: Option<u64>,
    ) {
        let fp = snapshot.fingerprint_fnv1a();
        let mut guard = self.inner.lock();
        guard.applied_snapshot = snapshot;
        guard.fingerprint = fp;
        guard.pending_snapshot_active = false;
        if let Some(seq) = applied_seq {
            if seq > guard.applied_scope_seq {
                guard.applied_scope_seq = seq;
            }
        }
    }

    /// 原子提交完整索引换入结果。
    pub(in crate::watcher) fn commit_swap(
        &self,
        checkpoint: Checkpoint,
        snapshot: PrimaryScopeSnapshot,
    ) {
        let mut guard = self.inner.lock();
        guard.applied = checkpoint.event_id;
        guard.applied_snapshot = snapshot;
        guard.fingerprint = checkpoint.fingerprint;
        guard.pending_snapshot_active = false;
    }

    /// 若当前范围指纹等于 `expected_fingerprint`，则推进 `applied_scope_seq`。
    pub(in crate::watcher) fn advance_applied_scope_seq_if_fingerprint_matches(
        &self,
        expected_fingerprint: u64,
        seq: u64,
    ) {
        let mut guard = self.inner.lock();
        if guard.applied_snapshot.fingerprint_fnv1a() == expected_fingerprint
            && seq > guard.applied_scope_seq
        {
            guard.applied_scope_seq = seq;
        }
    }

    pub(in crate::watcher) fn checkpoint(&self) -> Option<Checkpoint> {
        let guard = self.inner.lock();
        if !guard.is_persist_safe() || guard.applied == 0 {
            return None;
        }
        Some(Checkpoint {
            event_id: guard.applied,
            fingerprint: guard.fingerprint,
        })
    }

    pub(in crate::watcher) fn checkpoint_with_snapshot(
        &self,
    ) -> Option<(Checkpoint, PrimaryScopeSnapshot)> {
        let guard = self.inner.lock();
        if !guard.is_persist_safe() || guard.applied == 0 {
            return None;
        }
        Some((
            Checkpoint {
                event_id: guard.applied,
                fingerprint: guard.fingerprint,
            },
            guard.applied_snapshot.clone(),
        ))
    }

    /// 校验在 `sync_data()` 期间检查点未被回退、未切换范围指纹且仍处于可落盘稳态。
    pub(in crate::watcher) fn is_commit_valid_for(&self, cp: &Checkpoint) -> bool {
        let guard = self.inner.lock();
        guard.is_persist_safe() && guard.applied >= cp.event_id && guard.fingerprint == cp.fingerprint
    }

    #[cfg(test)]
    pub(in crate::watcher) fn with_pending_snapshot(
        applied: u64,
        snapshot: PrimaryScopeSnapshot,
        pending: bool,
    ) -> Self {
        let state = Self::new(applied, snapshot);
        state.set_pending_snapshot_active(pending);
        state
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;

    fn snap(include_hidden: bool) -> PrimaryScopeSnapshot {
        let mut cfg = AppConfig::default();
        cfg.index.include_hidden = include_hidden;
        PrimaryScopeSnapshot::from_inputs(&cfg, &[], &[], false)
    }

    #[test]
    fn dirty_seq_and_pending_snapshot_block_persist_until_committed() {
        let initial = snap(false);
        let state = PrimaryCheckpointState::new(10, initial.clone());
        assert!(state.is_persist_safe());
        assert_eq!(state.checkpoint().unwrap().event_id, 10);

        let seq = state.mark_scope_dirty();
        assert_eq!(seq, 1);
        assert!(!state.is_persist_safe());
        assert!(state.checkpoint_with_snapshot().is_none());

        let next = snap(true);
        state.set_pending_snapshot_active(true);
        state.commit_incremental_snapshot(next.clone(), Some(seq));
        assert!(state.is_persist_safe());
        let (cp, saved) = state.checkpoint_with_snapshot().unwrap();
        assert_eq!(cp.fingerprint, next.fingerprint_fnv1a());
        assert_eq!(saved, next);
    }

    #[test]
    fn commit_valid_allows_forward_applied_and_rejects_reset_or_fingerprint_drift() {
        let initial = snap(false);
        let fp = initial.fingerprint_fnv1a();
        let state = PrimaryCheckpointState::new(20, initial);
        let cp = Checkpoint {
            event_id: 20,
            fingerprint: fp,
        };
        assert!(state.is_commit_valid_for(&cp));

        state.advance_applied(35);
        assert!(state.is_commit_valid_for(&cp));

        state.set_applied(5);
        assert!(!state.is_commit_valid_for(&cp));

        state.set_applied(35);
        state.set_applied_snapshot(snap(true));
        assert!(!state.is_commit_valid_for(&cp));
    }
}
