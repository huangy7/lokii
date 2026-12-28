import AppKit

/// 统一主窗口与悬浮搜索条的离线卷重连确认、进度反馈、挂载通知与重连后打开/在访达显示流程。
final class OfflineResultActionCoordinator {
    struct Presentation {
        let window: () -> NSWindow?
        let onShowBlocked: (String) -> Void
        let onShowProgress: (_ message: String, _ volumeName: String) -> Void
        let onCancelProgress: () -> Void
        let onOpenSucceeded: () -> Void
        let onRevealResolved: (String) -> Void
    }

    static let defaultConfirmHandler: VolumeReconnectService.ReconnectConfirmHandler = {
        descriptor, itemName, action, parentWindow, completion in
        if Thread.isMainThread {
            MainActor.assumeIsolated {
                VolumeReconnectService.presentReconnectConfirmation(
                    descriptor: descriptor,
                    itemName: itemName,
                    action: action,
                    parentWindow: parentWindow,
                    completion: completion
                )
            }
        } else {
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    VolumeReconnectService.presentReconnectConfirmation(
                        descriptor: descriptor,
                        itemName: itemName,
                        action: action,
                        parentWindow: parentWindow,
                        completion: completion
                    )
                }
            }
        }
    }

    var isReconnectingOrConfirming = false
    var volumeReconnectService: VolumeReconnectService
    var confirmHandler: VolumeReconnectService.ReconnectConfirmHandler

    init(
        volumeReconnectService: VolumeReconnectService = .shared,
        confirmHandler: @escaping VolumeReconnectService.ReconnectConfirmHandler = OfflineResultActionCoordinator.defaultConfirmHandler
    ) {
        self.volumeReconnectService = volumeReconnectService
        self.confirmHandler = confirmHandler
    }

    func handle(
        item: FfiSearchResult,
        action: OfflineReconnectAction,
        engine: SearchEngine,
        presentation: Presentation
    ) {
        let descriptor = engine.offlineReconnectDescriptor(forPath: item.path)
        guard let descriptor, descriptor.canAutoReconnect else {
            let message = engine.offlineUnavailableMessage(
                for: descriptor,
                fallbackVolumeName: item.volumeName
            )
            presentation.onShowBlocked(message)
            return
        }
        guard !isReconnectingOrConfirming else { return }

        isReconnectingOrConfirming = true
        confirmHandler(descriptor, item.name, action, presentation.window()) { [weak self] confirmed in
            guard let self else { return }
            guard confirmed else {
                self.isReconnectingOrConfirming = false
                return
            }

            let progressText = String(format: L("search.offline.reconnecting"), descriptor.displayName)
            presentation.onShowProgress(progressText, descriptor.displayName)
            self.volumeReconnectService.reconnect(
                descriptor: descriptor,
                targetPath: item.path
            ) { [weak self] result in
                guard let self else { return }
                self.isReconnectingOrConfirming = false
                switch result {
                case .mounted(let mountPoint, let resolvedPath):
                    engine.notifyVolumeMounted(mountPath: mountPoint)
                    switch action {
                    case .open:
                        engine.openFileAsync(path: resolvedPath) { outcome in
                            if outcome.succeeded {
                                presentation.onCancelProgress()
                                presentation.onOpenSucceeded()
                            } else {
                                let message = outcome.errorMessage ?? L("search.offline.actionBlocked")
                                presentation.onShowBlocked(message)
                            }
                        }
                    case .reveal:
                        presentation.onCancelProgress()
                        presentation.onRevealResolved(resolvedPath)
                    }
                case .cancelled:
                    presentation.onCancelProgress()
                case .failed(let message):
                    presentation.onShowBlocked(message)
                }
            }
        }
    }
}
