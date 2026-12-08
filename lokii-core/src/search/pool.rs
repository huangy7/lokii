use std::cell::RefCell;
use std::sync::OnceLock;

use nucleo_matcher::{Config, Matcher};

/// 两段式有序表前缀探针长度：优先在调用线程扫完前 4,096 项，命中局部即早停而零线程唤醒开销。
pub(crate) const PREFIX_PROBE_NAMES: usize = 4_096;
/// 唯一名有序切片启用并行的最小剩余规模。
pub(crate) const PAR_UNIQUE_NAMES_MIN: usize = 16_384;
/// 唯一名并行分块粒度。
pub(crate) const PAR_UNIQUE_NAMES_CHUNK: usize = 8_192;
/// 全记录流式扫描启用并行的最小条目规模。
pub(crate) const PAR_RECORDS_MIN: usize = 32_768;
/// 全记录并行分块粒度。
pub(crate) const PAR_RECORDS_CHUNK: usize = 16_384;
/// 父目录池启用并行评估的最小父目录数量。
pub(crate) const PAR_PARENTS_MIN: usize = 16_384;

/// 检测交互检索并行线程数：
/// macOS 优先查询性能核物理核数（`hw.perflevel0.physicalcpu`）并夹逼到 `2..=12`，
/// 避免能效核参与并行分片造成 `join` 汇合阶段的木桶拖尾效应；其余环境回退逻辑核数 `2..=8`。
pub(crate) fn perf_worker_count() -> usize {
    #[cfg(target_os = "macos")]
    {
        let mut perf_cpus: libc::c_int = 0;
        let mut size = std::mem::size_of::<libc::c_int>();
        let rc = unsafe {
            libc::sysctlbyname(
                c"hw.perflevel0.physicalcpu".as_ptr(),
                (&mut perf_cpus as *mut libc::c_int).cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc == 0 && perf_cpus > 0 {
            return (perf_cpus as usize).clamp(2, 12);
        }
    }
    std::thread::available_parallelism()
        .map(|n| n.get().clamp(2, 8))
        .unwrap_or(4)
}

#[cfg(target_os = "macos")]
fn set_user_interactive_qos() {
    unsafe {
        let _ = libc::pthread_set_qos_class_self_np(
            libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE,
            0,
        );
    }
}

/// 全局常驻检索线程池（惰性初始化一次，工作线程常驻并绑定用户交互 QoS）。
pub(crate) fn search_pool() -> &'static rayon::ThreadPool {
    static POOL: OnceLock<rayon::ThreadPool> = OnceLock::new();
    POOL.get_or_init(|| {
        let workers = perf_worker_count();
        rayon::ThreadPoolBuilder::new()
            .num_threads(workers)
            .thread_name(|idx| format!("lokii-search-{idx}"))
            .start_handler(|_| {
                #[cfg(target_os = "macos")]
                set_user_interactive_qos();
            })
            .build()
            .expect("build lokii search rayon pool")
    })
}

thread_local! {
    static FUZZY_SCRATCH: RefCell<(Matcher, Vec<char>)> =
        RefCell::new((Matcher::new(Config::DEFAULT), Vec::with_capacity(256)));
    static ASCII_LOWER_SCRATCH: RefCell<Vec<u8>> = RefCell::new(Vec::with_capacity(128));
}

/// 借用当前线程的持久化 `Matcher` 与 UTF-32 暂存缓冲，免除并行分片重复分配约 135KB 动态规划表。
#[inline]
pub(crate) fn with_fuzzy_scratch<R>(f: impl FnOnce(&mut Matcher, &mut Vec<char>) -> R) -> R {
    FUZZY_SCRATCH.with(|cell| {
        let mut guard = cell.borrow_mut();
        let (ref mut matcher, ref mut buf) = *guard;
        f(matcher, buf)
    })
}

/// 借用当前线程的持久化 ASCII 小写转存缓冲，供通配符等并行闭包零分配复用。
#[inline]
pub(crate) fn with_ascii_buf<R>(f: impl FnOnce(&mut Vec<u8>) -> R) -> R {
    ASCII_LOWER_SCRATCH.with(|cell| {
        let mut buf = cell.borrow_mut();
        f(&mut buf)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rayon::prelude::*;

    #[test]
    fn search_pool_and_fuzzy_scratch_work() {
        let count = perf_worker_count();
        assert!((2..=12).contains(&count));
        let sum: usize = search_pool().install(|| {
            (0usize..64)
                .into_par_iter()
                .map(|v| {
                    with_fuzzy_scratch(|_matcher, buf| {
                        buf.clear();
                        buf.push('a');
                        v + buf.len()
                    })
                })
                .sum()
        });
        assert_eq!(sum, (0..64).sum::<usize>() + 64);
    }
}
