import Darwin
import Foundation

/// 在大型窗口关闭或检索视窗空闲收起后，异步提示系统 malloc 分配器归还空闲页。
enum MemoryReclaimer {
    private static let queue = DispatchQueue(label: "com.lokii.memoryReclaimer", qos: .utility)

    static func reclaimProcessMemory() {
        queue.async {
            malloc_zone_pressure_relief(nil, 0)
        }
    }
}
