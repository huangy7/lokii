//! 搜索查询的共享限制常量。
//!
//! 正则长度与编译大小必须在名字模式和完整路径模式使用同一口径，避免同一条查询
//! 在切换 Match Path 后表现为接受或报错不一致。

/// 用户输入正则（`regex:` 或模式锁定的正则表达式）在 trim 后、NFC 规范化前的最大字节数。
pub(crate) const MAX_USER_REGEX_BYTES: usize = 1024;

/// `regex` crate 编译后状态机大小上限；用户正则与完整路径生成的 glob 正则共用此值。
pub(crate) const REGEX_SIZE_LIMIT: usize = 10_000_000;
