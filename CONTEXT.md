# Lokii Frontend

Core domain vocabulary for Lokii's macOS AppKit/SwiftUI search interface. Keep definitions concise and use these terms consistently across code, tests, and architecture discussions.

## Language

**SearchSurface**:
One of Lokii's two mutually exclusive search window presentations (`SearchWindow` or `FloatingSearchWindowController`), scheduled by `PresentationController`.
_Avoid_: search view, window mode controller.

**SearchSession**:
The UI-agnostic search intent, mode/case/path/scope state, debounced execution queue, and recent-search history lifecycle backing a single `SearchSurface`.
_Avoid_: search state manager, query store.

**SearchInput**:
The deep module owning a `SearchSurface`'s query field orchestration: single-pass query analysis caching, inline filter syntax highlighting, mode and filter capsule controls, IME-safe filter synchronization, recent-search dropdown, and shared input keyboard commands.
_Avoid_: search bar helper, toolbar chrome helper.

**FilterPresentation**:
The seam through which `SearchInput` displays and synchronizes structured filter controls without knowing whether the host surface uses a transient popover or an inline glass strip.
_Avoid_: filter panel, filter UI delegate.

**ModeIndicatorState**:
The UI-agnostic visual state (`inactive`, `autoActive`, `locked`, `inactiveSlashed`) of a search mode indicator derived by `SearchSession` and rendered by `InlinePillButton`.
_Avoid_: pill visual state in Core.

**QueryAnalysisSnapshot**:
The cached result of a single Rust `analyzeQuery` call paired with its derived `FilterState`, shared across syntax highlighting, mode indicators, filter UI sync, and search execution for a `(query, mode)` pair.
_Avoid_: parsed query cache, analysis bag.

**VolumeDomain**:
The core module under `Core/VolumeDomain/` owning canonical path normalization, `/Volumes/` namespace and mount-root parsing, path containment, kernel disk-image volume discovery, and canonical volume display naming, icons, and sorting.
_Avoid_: settings path helper, preferences volume utils.

**VolumePath**:
The single source of truth for normalizing filesystem paths, matching paths against tracked volume statuses, and checking `/Volumes/` containment across Core, UI surfaces, Preferences, and Toolkit.
_Avoid_: path normalizer copies.

**VolumeKind**:
Typed classification of an external volume (`localExternal` vs `network`) encapsulating its canonical SF Symbol and localized label.
_Avoid_: raw `"network"` string switches.

**AppearanceTokens**:
The module under `Appearance/` providing semantic light/dark AppKit and SwiftUI color tokens, appearance-safe `CALayer` resolution helpers, and `ThemeManager` theme switching.
_Avoid_: inline dark-mode branches, theme helpers.

**GlassMaterialSurface**:
The dual-adapter material seam (`NativeLiquidGlassAdapter` on macOS 26+ and `VisualEffectGlassAdapter` fallback) behind `GlassMaterialHostView`, isolating liquid-glass host surfaces from window and dropdown controllers.
_Avoid_: inline `#available(macOS 26.0, *)` view trees.

**InteractiveSurfaceCardButton**:
The shared non-activating `NSButton` base for clickable empty-state cards and chips (`SyntaxTipCardView`, `RecentSearchChipView`, `EmptyActionCardView`, `IdleVolumeChipView`), centralizing tracking areas, press/hover states, pointing-hand cursors, disabled opacity, and appearance-safe layer updates.
_Avoid_: custom bare `NSView` card state machines.

**ResultsEmptyStateController**:
The dedicated child view controller owning all six empty-state presentations (`noMatches`, `excluded`, `loading`, `indexing`, `idleEmpty`, `scopedReady`), syntax tips, recent-search chips, external-volume chips, and action cards with a single typed `ResultsEmptyStateDelegate`.
_Avoid_: empty-state extensions stuffed into the results table controller.

**ResultsBottomBarController**:
The dedicated child view controller owning the breadcrumb path bar (including memory-only offline reconstruction), multi-selection summary, FDA hint, progressive load-more pill, rebuild button, volume scan progress popover, and temporary status feedback capsule.
_Avoid_: bottom-bar layout and status timers inside the results table controller.

**ResultsActionCoordinator**:
The cohesive action and menu coordinator owning table and breadcrumb context menus, menu validation, `NSServices` pasteboard payloads, contextual scope leases, AppleScript Finder Get Info, safe trash/delete preflights, and `VolumePath`-backed offline checks via `ResultsActionHost` and `ResultsActionEnvironment`.
_Avoid_: duplicated offline path helpers or closure bags on view controllers.

**SearchScopeAuthority**:
The narrow protocol conformed to by `SearchSession` making it the sole authority for structured `SearchScope` state across `SearchWindow` and `SearchMainSplitViewController`, eliminating shadow scope copies and split-view pass-through relays.
_Avoid_: mirrored `activeScope` copies and `applyResults` filter echoes.

**CoreClient**:
The minimal protocol seam below `SearchEngine` wrapping the UniFFI `LokiiCore` runtime; production uses `LokiiCore` directly while tests inject `InMemoryCoreAdapter` to drive startup, volume lifecycle, config persistence, and error handling deterministically without disk state. `SearchEngine` caches `LokiiConfig` alongside `volumeStatuses` under `statusLock`, refreshing outside the lock on initialization, `updateConfig(_:)`, and `onConfigReloaded`.
_Avoid_: calling `LokiiCore()` directly, caller-side shadow config caches, or adding `forTesting` hooks onto `SearchEngine`.

**indexDraft**:
The single stored `IndexSettings` value owned by `PreferencesViewModel` representing all editable index preferences, replacing mirrored per-field draft properties and repeated `LokiiConfig` assembly helpers.
_Avoid_: mirrored per-field `@Published` index draft copies.

**AppNavigation**:
The narrow protocol seam under `App/AppNavigation.swift` through which `SearchWindow`, `FloatingSearchWindowController`, `PreferencesWindowController`, and `ToolkitWindowController` request global preferences opening (via atomic `PreferencesWindowController.open(tab:diagnosticPath:)`), Full Disk Access guide presentation, FDA prompting, and toolkit launch without downcasting `NSApp.delegate` to `AppDelegate`.
_Avoid_: `NSApp.delegate as? AppDelegate` casts, global `FDAGuideWindowController.onWillShow` hooks, and multi-step `selectTab` / `showWindow` / `prefillDiagnosticPath` call ordering.

**SingleInstanceGuard**:
The standalone startup lock module under `App/SingleInstanceGuard.swift` enforcing a single live Lokii instance via non-blocking exclusive `flock` before `LokiiCore`, watchers, or the query server initialize.
_Avoid_: embedding process lock mechanics inside `AppDelegate.swift`.

**GlassDropdownHost**:
The shared lazy non-activating glass panel host under `Components/GlassDropdownHost.swift` (paired with `GlassDropdownContentView` and `GlassDropdownRowView`) backing both recent-search history and inline syntax completion dropdowns, encapsulating panel creation, multi-screen positioning, outside-click dismissal, and fade animations.
_Avoid_: duplicated `NSPanel` / rim / monitor / hover implementations per dropdown.

**ShortcutRecorderBinding**:
The policy seam implemented by `GlobalShortcutRecorderBinding` and `LocalShortcutRecorderBinding` so global hotkeys and local search shortcuts share one `KeyboardShortcuts.RecorderCocoa` capsule control.
_Avoid_: copied AppKit shortcut recorder subclasses.

**SearchShortcutStore**:
The persisted store and in-memory matcher under `SearchInput/SearchShortcutStore.swift` owning customizable search-window filter panel and exclusive file-type shortcuts across both `SearchSurface` windows.
_Avoid_: hardcoded `⌥F` branches in window subclasses.

**SurfaceVisibilityController**:
The shared visibility lifecycle module under `App/SurfaceVisibilityController.swift` (paired with `QuickLookOwnership`) managing fade-animation generation tokens, reduce-motion gating, programmatic frame guards, attached-sheet teardown, idle buffer trimming, symmetric `onWillHide` / `onDidHide` callbacks, and ownership-verified `QLPreviewPanel` dismissal across both `SearchSurface` windows and Toolkit.
_Avoid_: duplicated `hideAnimationToken` / `idleTrimWorkItem` state machines or unguarded `QLPreviewPanel.shared().orderOut(nil)` calls.

**SystemPrivacySettings**:
The unified module under `Core/SystemPrivacySettings.swift` owning all macOS System Settings privacy deep-link anchors (`fullDiskAccess`, `filesAndFolders`, `automation`, `inputMonitoring`) and their legacy fallback URLs behind an injectable `openURL` seam.
_Avoid_: scattered `x-apple.systempreferences` literals across `FDAGuideWindowController`, `ResultsActionCoordinator`, and `DoubleTapModifierMonitor`.

**FDAGuideEnvironment**:
The injectable environment value under `Components/FDAGuideWindowController.swift` isolating `UserDefaults`, `.app` bundle resolution, Finder reveal, and System Settings opening so `FDAGuideWindowController` and `FDAGuideView` never reach into global singletons directly and stay deterministically testable.
_Avoid_: reading `Bundle.main`, `UserDefaults.standard`, or `NSWorkspace.shared` inside `FDAGuideView`.

**LaunchOptions**:
The pure startup argument parser under `App/LaunchOptions.swift` centralizing `--background`, `--check-disk-access`, existing-instance activation, and login-item Apple Event detection across `LokiiApplication` and `SingleInstanceGuard` while skipping `argv[0]`.
_Avoid_: duplicating raw `CommandLine.arguments` scans across startup call sites.

**DeferredBackgroundLaunchCoordinator**:
The standalone launch coordination module under `App/DeferredBackgroundLaunchCoordinator.swift` deferring updater startup until first user window presentation and guarding the initial 0.3s Full Disk Access check against fade-out or quick-dismiss races via `hasCompletedInitialFDAPrompt` and injectable `DelayScheduler`.
_Avoid_: sprinkling updater startup flags manually inside `AppDelegate` handlers.

**AppMenuCoordinator**:
The dedicated menu module under `App/AppMenuCoordinator.swift` (absorbing `StatusItemVisibilityController` and localized menu helpers) owning the main menu bar, status bar icon visibility, tray menu construction, press-state hit geometry, and language refresh.
_Avoid_: embedding menu construction or NSMenuDelegate handlers directly inside `AppDelegate.swift`.

## Raycast Extension

**RaycastSearchSession**:
The UI-agnostic search lifecycle state machine under `extensions/raycast/src/lib/search-session.ts` owning debounce, generation-tracked query and `loadMore` cancellation, cursor pagination, `effectiveSort` tracking, optimistic trash removal, and unavailable recovery via a single discriminated `SearchViewState` union.
_Avoid_: multi-flag React hook state bags or launching Lokii directly from views.

**LokiiGateway**:
The minimal seam in `extensions/raycast/src/lib/search-session.ts` bridging `RaycastSearchSession` to the local query socket and app launcher; production injects `createUnixSocketLokiiAdapter()` while tests inject `InMemoryLokiiAdapter`.
_Avoid_: calling `socket-client.ts` or `lokii-app.ts` directly from React hooks or views.

**RecentSearchStore**:
The stateful history module under `extensions/raycast/src/lib/recent-search-store.ts` owning authoritative recent search items and serialized persistence behind the `KeyValueStorage` seam (`createRaycastKeyValueStorage()` in production, in-memory `Map` in tests).
_Avoid_: splitting pure array helpers from `LocalStorage` I/O and forcing UI callers to thread `recentSearches[]` across mutations.

**ExtensionConfig**:
The normalized Raycast preferences parser under `extensions/raycast/src/lib/config.ts` validating sort, window mode, and socket overrides against canonical `protocol.ts` options for all extension commands.
_Avoid_: duplicated `isValidSort` or `resolveWindowMode` helpers across command files.

**LokiiHandoff**:
The deep-link module under `extensions/raycast/src/lib/lokii-handoff.ts` owning `lokii://search?...` URL encoding, quicklink descriptors, and guarded handoff execution behind the `HandoffEnvironment` seam.
_Avoid_: constructing raw `lokii://` URLs or calling Raycast `open()` inconsistently across commands and actions.
