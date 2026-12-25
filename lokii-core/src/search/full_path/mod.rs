//! 完整路径匹配模式（`match_path = true`）双通道检索引擎。
//!
//! 在不改动 `v7` 磁盘格式与默认文件名快速路径的前提下，结合目录树并行 DFS 评估与惰性 `ParentCsr`：
//! 1. 通道 1 沿用既有 `RankedIndex`/列式签名文件名引擎，保障文件名命中优先与广匹配亚毫秒早停；
//! 2. 通道 2 在目录树上以子树继承方式一次评估全部唯一目录，低扇出目录直接经 `ParentCsr` 扫描，
//!    高扇出目录自动切换为基于唯一名表与列式签名的自适应并发逆向筛选，并复用 `PathQuery` 的
//!    `~` 展开、中英系统目录别名、前导 `/` 根锚定及挂载卷漂移重写语义；
//! 3. 全链路统一注入 `RecordRankContext::full_path()`，在打分与上界剪枝阶段严格执行隐藏降权，
//!    保证可见文件名命中 > 可见跨路径联合命中 > 可见纯父路径展开 > 全部隐藏项。

mod channel;
mod disjunction;
mod regex_path;
mod scoped;
mod substring;
mod wildcard;

pub(super) use disjunction::search_disjunction_full_path;
pub(super) use regex_path::search_compiled_regex_full_path;
pub(super) use substring::search_substring_full_path;
pub(super) use wildcard::search_wildcard_full_path;

pub(super) const ADAPTIVE_NAME_FIRST_THRESHOLD: usize = 8_192;
pub(super) const PAR_DIR_RECORDS_THRESHOLD: usize = 32_768;
pub(super) const SCOPED_DIRECT_SCAN_THRESHOLD: usize = 16_384;
