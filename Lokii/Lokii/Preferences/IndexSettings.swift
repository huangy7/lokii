import Foundation

/// 偏好设置索引页可编辑的索引配置。
///
/// 草稿与已保存配置各是一个值：脏状态即二者不等，放弃更改即把已保存值写回草稿，
/// 恢复默认即写入默认值。新增可编辑索引选项时只需在此处登记一次，
/// 不必在脏比对、保存、放弃与恢复默认中逐字段同步。
struct IndexSettings: Equatable {
    var indexPaths: [String]
    var indexApps: Bool
    var excludePatterns: [String]
    var excludeGlobs: [String]
    var excludePaths: [String]
    var includeHidden: Bool
    var excludeSensitive: Bool
    var networkLiveWatch: Bool
    var networkRescanEnabled: Bool
    var networkRescanMinutes: Int

    init(_ config: LokiiConfig.IndexConfig) {
        indexPaths = config.indexPaths
        indexApps = config.indexApps
        excludePatterns = config.exclude
        excludeGlobs = config.excludeGlobs
        excludePaths = config.excludePaths
        includeHidden = config.includeHidden
        excludeSensitive = config.excludeSensitive
        networkLiveWatch = config.networkLiveWatch
        networkRescanEnabled = config.networkRescanEnabled
        networkRescanMinutes = config.networkRescanMinutes
    }

    static var defaults: IndexSettings { IndexSettings(LokiiConfig.defaultConfig.index) }

    /// 把可编辑字段写入完整索引配置；敏感词表、结果上限等不在设置页编辑的字段沿用 `base`
    func applied(to base: LokiiConfig.IndexConfig) -> LokiiConfig.IndexConfig {
        var config = base
        config.indexPaths = indexPaths
        config.indexApps = indexApps
        config.exclude = excludePatterns
        config.excludeGlobs = excludeGlobs
        config.excludePaths = excludePaths
        config.includeHidden = includeHidden
        config.excludeSensitive = excludeSensitive
        config.networkLiveWatch = networkLiveWatch
        config.networkRescanEnabled = networkRescanEnabled
        config.networkRescanMinutes = networkRescanMinutes
        return config
    }
}
