use super::*;

#[uniffi::export]
impl LokiiCore {
    /// Snapshot current statuses of all configured mounted volume slots.
    pub fn get_volume_statuses(&self) -> Vec<FfiVolumeStatus> {
        self.volumes
            .statuses()
            .into_iter()
            .map(FfiVolumeStatus::from)
            .collect()
    }

    /// Remove a volume slot and delete its cached index shard and manifest record.
    pub fn clear_volume_cache(&self, path_or_id: String) -> Result<bool, FfiError> {
        self.volumes
            .clear_volume_cache(&path_or_id)
            .map_err(|message| FfiError::IoError { message })
    }

    /// Trigger an atomic background rescan for a mounted volume slot.
    pub fn rescan_volume(&self, path_or_id: String) -> Result<bool, FfiError> {
        self.volumes
            .rescan_volume(&path_or_id)
            .map_err(|message| FfiError::IoError { message })
    }

    /// Confirm and start scanning a single volume currently waiting in `NeedsConfirmation`.
    pub fn confirm_volume_scan(&self, path_or_id: String) -> Result<bool, FfiError> {
        self.volumes
            .confirm_volume_scan(&path_or_id)
            .map_err(|message| FfiError::IoError { message })
    }

    /// Confirm and start scanning all volumes currently waiting in `NeedsConfirmation`.
    pub fn confirm_all_pending_volume_scans(&self) -> u32 {
        self.volumes.confirm_all_pending_volume_scans()
    }

    /// Cancel an in-flight external/network volume scan without losing any prior cache.
    pub fn cancel_volume_scan(&self, path_or_id: String) -> Result<bool, FfiError> {
        self.volumes
            .cancel_volume_scan(&path_or_id)
            .map_err(|message| FfiError::IoError { message })
    }

    /// Notify the coordinator that a filesystem was mounted at `mount_path`.
    pub fn notify_volume_mounted(&self, mount_path: String) {
        self.volumes
            .notify_volume_mounted(Path::new(&mount_path));
    }

    /// Notify the coordinator that `mount_path` is about to unmount so scans and
    /// directory handles are cancelled immediately while preserving offline caches.
    pub fn notify_volume_will_unmount(&self, mount_path: String) {
        self.volumes
            .notify_volume_will_unmount(Path::new(&mount_path));
    }

    /// Notify the coordinator that `mount_path` finished unmounting.
    pub fn notify_volume_did_unmount(&self, mount_path: String) {
        self.volumes
            .notify_volume_did_unmount(Path::new(&mount_path));
    }

    /// Notify the coordinator that macOS woke from sleep so network volume
    /// live-watch streams can reattach over reconnected sessions.
    pub fn notify_system_did_wake(&self) {
        self.volumes.notify_system_did_wake();
    }
}

/// Preview Smart Case and inline regex-sugar state using the core query parser.
#[uniffi::export]
pub fn preview_query_flags(query: String, mode: FfiSearchMode) -> FfiQueryPreview {
    let preview = search::preview_query_flags(&query, SearchMode::from(&mode));
    FfiQueryPreview {
        has_effective_uppercase: preview.has_effective_uppercase,
        has_regex_sugar: preview.has_regex_sugar,
        has_path_syntax: preview.has_path_syntax,
    }
}

// 过滤值语法（分类别名、大小单位、修改时间表达式）只由核心解析：前端的过滤胶囊与浮层
// 据此判定词元是否生效，保证界面呈现的过滤状态与实际检索使用的条件一致。

/// 解析 `type:` 分类名或别名（如 doc / img / zip），未知分类返回 `None`。
#[uniffi::export]
pub fn parse_filter_category(category: String) -> Option<FfiFileType> {
    search::FileType::from_category(category.trim()).map(Into::into)
}

/// 解析 `size:` 过滤值中的单个容量（`10m`、`1.5gb`、`300bytes` 等，十进制单位），无法解析返回 `None`。
/// 比较运算符与区间由前端按「用户书写的阈值」呈现，核心检索时再换算为闭区间。
#[uniffi::export]
pub fn parse_filter_size_bytes(raw: String) -> Option<u64> {
    search::filter::parse_size_bytes(&raw)
}

/// 判断 `mtime:` / `modified:` 过滤值是否为有效的相对时长或日历日期表达式。
#[uniffi::export]
pub fn is_valid_modified_filter(payload: String) -> bool {
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    search::filter::parse_modified_token(&payload, now_secs).is_some()
}

/// 单次分析查询字符串，统一输出工具栏预览标志、过滤条件、UTF-16 高亮区间与诊断路径候选。
#[uniffi::export]
pub fn analyze_query(query: String, mode: FfiSearchMode) -> FfiQueryAnalysis {
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let analysis = search::filter::analyze_query_for_ui(&query, SearchMode::from(&mode), now_secs);
    FfiQueryAnalysis {
        preview: FfiQueryPreview {
            has_effective_uppercase: analysis.preview.has_effective_uppercase,
            has_regex_sugar: analysis.preview.has_regex_sugar,
            has_path_syntax: analysis.preview.has_path_syntax,
        },
        keyword: analysis.keyword,
        selected_types: analysis.selected_types.into_iter().map(Into::into).collect(),
        min_size_bytes: analysis.min_size_bytes,
        max_size_bytes: analysis.max_size_bytes,
        modified_preset: analysis.modified_preset.map(Into::into),
        custom_modified_tokens: analysis.custom_modified_tokens,
        highlight_spans: analysis
            .highlight_spans
            .into_iter()
            .map(|s| FfiFilterHighlightSpan {
                key_start_utf16: s.key_start_utf16,
                key_len_utf16: s.key_len_utf16,
                value_start_utf16: s.value_start_utf16,
                value_len_utf16: s.value_len_utf16,
            })
            .collect(),
        diagnostic_path_candidate: analysis.diagnostic_path_candidate,
        has_inline_scope: analysis.has_inline_scope,
    }
}

/// 将作用域目录路径编码为安全的 `in:` 词元，避免前后端对引号与转义规则各自维护一套实现。
#[uniffi::export]
pub fn format_in_scope_token(path: String) -> String {
    search::filter::format_in_scope_token(&path)
}

/// 将指定目录路径以 `in:` 作用域条件改写进查询字符串（按核心词法区分顶层并集 `|` 与正则）。
#[uniffi::export]
pub fn rewrite_query_in_scope(query: String, path: String, mode: FfiSearchMode) -> String {
    search::filter::rewrite_query_in_scope(&query, &path, SearchMode::from(&mode))
}

/// 清洗设置页路径诊断输入（引号、file:// URI、百分号编码与 shell 空格转义）。
#[uniffi::export]
pub fn sanitize_diagnostic_path(raw: String) -> String {
    search::filter::sanitize_diagnostic_input(&raw)
}

/// 判定给定路径在当前权限状态下是否仍被 macOS TCC 保护列表拦截（含 `/System/Volumes/Data` 别名）。
#[uniffi::export]
pub fn is_path_under_blocked_protected_folder(
    path: String,
    has_fda: bool,
    granted_protected_dirs: Vec<String>,
    home_override: Option<String>,
) -> bool {
    if has_fda {
        return false;
    }
    let home = home_override
        .filter(|s| !s.trim().is_empty())
        .map(std::path::PathBuf::from)
        .or_else(dirs::home_dir);
    let expanded = if let Some(ref home_dir) = home {
        if path == "~" {
            home_dir.clone()
        } else if let Some(rest) = path.strip_prefix("~/") {
            home_dir.join(rest)
        } else {
            std::path::PathBuf::from(&path)
        }
    } else {
        std::path::PathBuf::from(&path)
    };
    let active_protected = crate::permissions::active_protected_paths_with_home(
        has_fda,
        &granted_protected_dirs,
        home.as_deref(),
    );
    crate::permissions::is_protected_or_descendant(&expanded, &active_protected)
}

/// 导出系统应用索引根列表，避免前端硬编码副本与核心漂移。
#[uniffi::export]
pub fn default_app_index_roots() -> Vec<String> {
    crate::config::APP_INDEX_ROOTS
        .iter()
        .map(|s| (*s).to_string())
        .collect()
}

/// Return `AppConfig::default()` as a strongly-typed UniFFI record so the frontend
/// shares Rust's single source of truth with compile-time schema verification.
#[uniffi::export]
pub fn default_app_config() -> FfiAppConfig {
    FfiAppConfig::from(AppConfig::default())
}

/// 把局部 JSON 配置补丁叠加到当前生效配置上：补丁未出现的键保持原值，
/// 使测试只需写出关心的字段。生产路径由 `FfiAppConfig::applied_to` 以强类型方式完成同样的叠加。
#[cfg(test)]
pub(super) fn merge_config_patch(base: &AppConfig, patch: &str) -> Option<AppConfig> {
    let mut patch: serde_json::Value = serde_json::from_str(patch).ok()?;
    normalize_legacy_general_patch(&mut patch);
    let base = serde_json::to_value(base).ok()?;
    serde_json::from_value(deep_merge(base, patch)).ok()
}

/// 将局部 JSON 补丁中仅携带遗留 `general.show_in_dock` 的场景转换为 `dock_icon_mode`，
/// 避免 `deep_merge` 叠加基底的 `dock_icon_mode` 后使遗留补丁被静默覆盖。
#[cfg(test)]
pub(super) fn normalize_legacy_general_patch(patch: &mut serde_json::Value) {
    let Some(general) = patch.get_mut("general").and_then(|v| v.as_object_mut()) else {
        return;
    };
    if general.contains_key("dock_icon_mode") {
        general.remove("show_in_dock");
        return;
    }
    if let Some(show_in_dock) = general.remove("show_in_dock") {
        if let Some(flag) = show_in_dock.as_bool() {
            let mode = if flag { "always" } else { "never" };
            general.insert(
                "dock_icon_mode".to_string(),
                serde_json::Value::String(mode.to_string()),
            );
        } else {
            // 非布尔值回写给反序列化阶段拒绝，确保畸形补丁仍返回 None
            general.insert("show_in_dock".to_string(), show_in_dock);
        }
    }
}

/// Recursively overlay `patch` onto `base`: objects merge key by key, while
/// arrays and scalars are replaced outright so a list can still be cleared.
#[cfg(test)]
pub(super) fn deep_merge(base: serde_json::Value, patch: serde_json::Value) -> serde_json::Value {
    match (base, patch) {
        (serde_json::Value::Object(mut base_map), serde_json::Value::Object(patch_map)) => {
            for (key, patch_value) in patch_map {
                let merged = match base_map.remove(&key) {
                    Some(base_value) => deep_merge(base_value, patch_value),
                    None => patch_value,
                };
                base_map.insert(key, merged);
            }
            serde_json::Value::Object(base_map)
        }
        (_, patch) => patch,
    }
}

/// 测试便捷入口：以局部 JSON 补丁表达配置改动，便于测试只写出关心的字段。
/// 前端已改用强类型 `FfiAppConfig`，这些入口不再导出。
#[cfg(test)]
impl LokiiCore {
    /// Preview what action saving `draft_config_json` would trigger for the local primary index.
    pub fn preview_primary_scope_action(
        &self,
        draft_config_json: String,
    ) -> Result<FfiPrimaryScopeAction, FfiError> {
        let current = self.config_store.read().clone();
        let draft = merge_config_patch(&current, &draft_config_json).ok_or_else(|| {
            FfiError::IoError {
                message: "Invalid draft config JSON".to_string(),
            }
        })?;
        Ok(self.preview_scope_action_for(&draft))
    }

    /// Diagnose why `path` is or is not indexed under `draft_config_json` without touching offline volumes.
    pub fn diagnose_path(
        &self,
        path: String,
        draft_config_json: String,
    ) -> Result<FfiPathDiagnosis, FfiError> {
        let current = self.config_store.read().clone();
        let draft = merge_config_patch(&current, &draft_config_json).ok_or_else(|| {
            FfiError::IoError {
                message: "Invalid draft config JSON".to_string(),
            }
        })?;
        Ok(self.diagnose_path_for(&path, &draft))
    }

    /// Update configuration from a JSON patch string. Returns true on success.
    /// Atomically writes `config.toml` and publishes to ConfigStore only after rename succeeds,
    /// then syncs primary store exclusions and VolumeCoordinator.
    pub fn update_config_from_json(&self, json: String) -> bool {
        self.commit_config_update(|current| {
            let merged = merge_config_patch(current, &json);
            if merged.is_none() {
                eprintln!("[Lokii] Failed to parse config JSON patch: {json}");
            }
            merged
        })
    }

}
