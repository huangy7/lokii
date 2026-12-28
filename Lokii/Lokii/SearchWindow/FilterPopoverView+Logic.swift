import SwiftUI
import AppKit

extension FilterPopoverView {
    // MARK: - 状态流转与逻辑辅助方法

    /// 是否处于全部类型均允许状态（空集合、包含 .all 或包含全部具体类别）
    public var isAllSelected: Bool {
        !state.hasTypeConstraint
    }

    /// 是否处于大小区间倒置状态（即下限大于上限）
    public var isSizeRangeInverted: Bool {
        if isMinEnabled && isMaxEnabled,
           let minB = Self.calculateBytes(text: minText, unit: minUnit),
           let maxB = Self.calculateBytes(text: maxSizeText, unit: maxSizeUnit) {
            return minB > maxB
        }
        if let minB = state.minSizeBytes, let maxB = state.maxSizeBytes {
            return minB > maxB
        }
        return false
    }

    /// 是否处于仅选中文件夹类型且启用了大小限制的状态
    public var isFolderOnlyWithSizeConstraint: Bool {
        state.selectedTypes == [.folder] && (isMinEnabled || isMaxEnabled)
    }

    /// 处理下限大小文本输入变化，启动 250ms 防抖
    public func handleMinTextChange(_ newText: String) {
        let cleaned = Self.sanitizeNumberString(newText)
        minText = cleaned
        guard isMinEnabled else { return }
        localBox.isUserEditingMin = true
        localBox.minDebounceTask?.cancel()
        localBox.minDebounceTask = Task { @MainActor in
            do {
                try await Task.sleep(nanoseconds: 250_000_000)
            } catch {
                return
            }
            guard !Task.isCancelled else { return }
            flushMinSize()
        }
    }

    /// 仅在状态实际发生变更时才置位 `isInternalUpdate`，避免无变化操作（如空态清空/重置）留下粘滞标志吞掉下次外部同步。
    private func updateStateInternally(_ mutate: (inout FilterState) -> Void) {
        let previous = state
        mutate(&state)
        if state != previous {
            localBox.isInternalUpdate = true
        }
        onStateChanged?(state)
    }

    /// 立即同步下限大小至 FilterState
    public func flushMinSize() {
        localBox.minDebounceTask?.cancel()
        localBox.minDebounceTask = nil
        localBox.isUserEditingMin = false
        guard isMinEnabled else {
            if state.minSizeBytes != nil {
                updateStateInternally { $0.minSizeBytes = nil }
            }
            return
        }
        let bytes = Self.calculateBytes(text: minText, unit: minUnit)
        if state.minSizeBytes != bytes {
            localBox.lastSyncedMinBytes = bytes
            updateStateInternally { $0.minSizeBytes = bytes }
        }
    }

    /// 切换下限大小开关（即时响应，零延迟）
    public func handleMinToggle(_ enabled: Bool) {
        localBox.minDebounceTask?.cancel()
        localBox.minDebounceTask = nil
        localBox.isUserEditingMin = false
        isMinEnabled = enabled
        updateStateInternally { next in
            if enabled {
                if let bytes = Self.calculateBytes(text: minText, unit: minUnit) {
                    next.minSizeBytes = bytes
                    localBox.lastSyncedMinBytes = bytes
                } else {
                    minText = "10"
                    minUnit = .mb
                    let defaultBytes = Self.calculateBytes(text: "10", unit: .mb)
                    next.minSizeBytes = defaultBytes
                    localBox.lastSyncedMinBytes = defaultBytes
                }
            } else {
                next.minSizeBytes = nil
                localBox.lastSyncedMinBytes = nil
            }
        }
    }

    /// 切换下限单位（立即生效）
    public func handleMinUnitChange(_ newUnit: SizeUnit) {
        minUnit = newUnit
        if isMinEnabled {
            flushMinSize()
        }
    }

    /// 处理上限大小文本输入变化，启动 250ms 防抖
    public func handleMaxTextChange(_ newText: String) {
        let cleaned = Self.sanitizeNumberString(newText)
        maxSizeText = cleaned
        guard isMaxEnabled else { return }
        localBox.isUserEditingMax = true
        localBox.maxDebounceTask?.cancel()
        localBox.maxDebounceTask = Task { @MainActor in
            do {
                try await Task.sleep(nanoseconds: 250_000_000)
            } catch {
                return
            }
            guard !Task.isCancelled else { return }
            flushMaxSize()
        }
    }

    /// 立即同步上限大小至 FilterState
    public func flushMaxSize() {
        localBox.maxDebounceTask?.cancel()
        localBox.maxDebounceTask = nil
        localBox.isUserEditingMax = false
        guard isMaxEnabled else {
            if state.maxSizeBytes != nil {
                updateStateInternally { $0.maxSizeBytes = nil }
            }
            return
        }
        let bytes = Self.calculateBytes(text: maxSizeText, unit: maxSizeUnit)
        if state.maxSizeBytes != bytes {
            localBox.lastSyncedMaxBytes = bytes
            updateStateInternally { $0.maxSizeBytes = bytes }
        }
    }

    /// 切换上限大小开关（即时响应，零延迟）
    public func handleMaxToggle(_ enabled: Bool) {
        localBox.maxDebounceTask?.cancel()
        localBox.maxDebounceTask = nil
        localBox.isUserEditingMax = false
        isMaxEnabled = enabled
        updateStateInternally { next in
            if enabled {
                if let bytes = Self.calculateBytes(text: maxSizeText, unit: maxSizeUnit) {
                    next.maxSizeBytes = bytes
                    localBox.lastSyncedMaxBytes = bytes
                } else {
                    maxSizeText = "500"
                    maxSizeUnit = .kb
                    let defaultBytes = Self.calculateBytes(text: "500", unit: .kb)
                    next.maxSizeBytes = defaultBytes
                    localBox.lastSyncedMaxBytes = defaultBytes
                }
            } else {
                next.maxSizeBytes = nil
                localBox.lastSyncedMaxBytes = nil
            }
        }
    }

    /// 切换上限单位（立即生效）
    public func handleMaxUnitChange(_ newUnit: SizeUnit) {
        maxSizeUnit = newUnit
        if isMaxEnabled {
            flushMaxSize()
        }
    }

    /// 立即生效所有未提交的输入防抖变更
    public func flushDebouncedChanges() {
        flushMinSize()
        flushMaxSize()
    }

    /// 切换具体文件类型的选择状态
    public func toggleFileType(_ type: FfiFileType) {
        updateStateInternally { next in
            if next.selectedTypes.contains(type) {
                next.selectedTypes.remove(type)
            } else {
                next.selectedTypes.insert(type)
            }
        }
    }

    /// 切换全部文件类型总控开关
    public func toggleAllTypes() {
        // 无论当前是完全放行还是局部选定，点击「全部」均重置为无类型约束
        updateStateInternally { $0.selectedTypes.removeAll() }
    }

    /// 切换或清除修改时间预设条件；传入 `nil` 表示恢复「不限」，再次点击已选预设时取消选中。
    public func selectModifiedTimePreset(_ preset: ModifiedTimePreset?) {
        updateStateInternally { next in
            if let preset {
                if next.modifiedTime == .preset(preset) {
                    next.modifiedTime = nil
                } else {
                    next.modifiedTime = .preset(preset)
                }
            } else {
                next.modifiedTime = nil
            }
        }
    }

    /// 清空所有激活的过滤条件
    public func clearAll() {
        localBox.minDebounceTask?.cancel()
        localBox.minDebounceTask = nil
        localBox.maxDebounceTask?.cancel()
        localBox.maxDebounceTask = nil
        localBox.isUserEditingMin = false
        localBox.isUserEditingMax = false
        isMinEnabled = false
        isMaxEnabled = false
        localBox.lastSyncedMinBytes = nil
        localBox.lastSyncedMaxBytes = nil
        updateStateInternally { $0.clearAll() }
    }

    /// 从外部 state 同步本地编辑状态
    func syncLocalStateFromExternal() {
        if !localBox.isUserEditingMin {
            if let minBytes = state.minSizeBytes {
                isMinEnabled = true
                localBox.lastSyncedMinBytes = minBytes
                if Self.calculateBytes(text: minText, unit: minUnit) != minBytes {
                    let (t, u) = Self.decomposeBytes(minBytes)
                    minText = t
                    minUnit = u
                }
            } else if localBox.lastSyncedMinBytes != nil && !minText.isEmpty {
                isMinEnabled = false
                localBox.lastSyncedMinBytes = nil
            }
        }

        if !localBox.isUserEditingMax {
            if let maxBytes = state.maxSizeBytes {
                isMaxEnabled = true
                localBox.lastSyncedMaxBytes = maxBytes
                if Self.calculateBytes(text: maxSizeText, unit: maxSizeUnit) != maxBytes {
                    let (t, u) = Self.decomposeBytes(maxBytes)
                    maxSizeText = t
                    maxSizeUnit = u
                }
            } else if localBox.lastSyncedMaxBytes != nil && !maxSizeText.isEmpty {
                isMaxEnabled = false
                localBox.lastSyncedMaxBytes = nil
            }
        }
    }

    /// 安全校验数字文本，仅保留有效正数格式（仅允许 ASCII 0-9 数字与最多一个小数点）
    public static func sanitizeNumberString(_ raw: String) -> String {
        var seenDot = false
        var cleaned = ""
        for ch in raw {
            if ch.isASCII && ch.isNumber {
                cleaned.append(ch)
            } else if ch == "." && !seenDot {
                seenDot = true
                cleaned.append(ch)
            }
        }
        return cleaned
    }

    /// 根据用户输入文本与选定单位换算为精确字节数
    public static func calculateBytes(text: String, unit: SizeUnit) -> UInt64? {
        let trimmed = text.trimmingCharacters(in: .whitespaces)
        guard !trimmed.isEmpty else { return nil }

        if let intVal = UInt64(trimmed) {
            let (res, overflow) = intVal.multipliedReportingOverflow(by: unit.multiplier)
            return overflow ? UInt64.max : res
        }

        if let doubleVal = Double(trimmed), !doubleVal.isNaN, !doubleVal.isInfinite, doubleVal >= 0 {
            let res = doubleVal * Double(unit.multiplier)
            if res >= Double(UInt64.max) {
                return UInt64.max
            }
            return UInt64(res.rounded())
        }

        return nil
    }

    /// 将字节数逆向解构为最适宜呈现的数字文本与单位
    public static func decomposeBytes(_ bytes: UInt64) -> (text: String, unit: SizeUnit) {
        let posixLocale = Locale(identifier: "en_US_POSIX")
        if bytes >= 1_000_000_000 && bytes % 1_000_000_000 == 0 {
            return ("\(bytes / 1_000_000_000)", .gb)
        } else if bytes >= 1_000_000_000 && bytes % 100_000_000 == 0 {
            return (String(format: "%.1f", locale: posixLocale, Double(bytes) / 1_000_000_000), .gb)
        } else if bytes >= 1_000_000 && bytes % 1_000_000 == 0 {
            return ("\(bytes / 1_000_000)", .mb)
        } else if bytes >= 1_000_000 && bytes % 100_000 == 0 {
            return (String(format: "%.1f", locale: posixLocale, Double(bytes) / 1_000_000), .mb)
        } else if bytes >= 1_000 && bytes % 1_000 == 0 {
            return ("\(bytes / 1_000)", .kb)
        } else if bytes >= 1_000 && bytes % 100 == 0 {
            return (String(format: "%.1f", locale: posixLocale, Double(bytes) / 1_000), .kb)
        } else {
            return ("\(bytes)", .bytes)
        }
    }
}

