# Lokii 全界面 Sonoma 原生收敛实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 把 Lokii 的悬浮搜索条、主窗口、结果区、空态、筛选 popover、设置窗与存储工具箱统一收敛为 macOS 14 Sonoma 原生视觉与控件，不改变功能与信息架构。

**Architecture:** 先在 `App/ThemeManager.swift` 里建立唯一的 `SonomaStyle` 视觉 token（圆角/字体/语义色/选中态文字助手），并移除导致本地 Xcode 16.2 编译失败的 `NSGlassEffectView` 分支；再按“悬浮条与浮层 → 主窗口与结果区 → 设置与工具箱 → 余下表面”三阶段把自绘液态玻璃/手绘控件替换为 AppKit/SwiftUI 原生控件、系统材质与语义色。每阶段独立提交、独立测试、独立可回退。

**Tech Stack:** Swift 5.9+, AppKit + SwiftUI, SwiftPM (`swift test`), jj colocated 版本控制，macOS 14.6.1 Sonoma 实机。

**Spec:** `docs/superpowers/specs/2026-12-28-sonoma-native-ui-design.md`

## Global Constraints

- 部署目标保持 macOS 13.0；界面在所有系统版本使用同一套 Sonoma 视觉，删除所有 `NSGlassEffectView` / `#available(macOS 26.0, *)` 分支。
- 圆角只用 `SonomaStyle.Radius`：control 5 / button 6 / card 8 / hud 10 / panel 12（continuous）；不再出现 24/29 胶囊或 13/14/16/9.5/7.5 等旧值。
- 所有可见文字 ≥ 11pt；字号只用 `SonomaStyle.FontSize` 的 17 / 13 / 12 / 11 档（`NSFont.systemFontSize`=13、`smallSystemFontSize`=11）。
- 选中态文字：强调时 `.alternateSelectedControlTextColor`（次要 0.8），未强调时 `.labelColor` / `.secondaryLabelColor`；任何地方不再硬编码 `.white` 作为选中文字。
- 搜索框内联模式按钮与筛选触发按钮保留 `refusesFirstResponder` / 点击不抢焦点；其余改为标准 `NSButton` 的控件正常参与键盘焦点循环，不自动回焦。
- 所有控件、可点卡片、链接按钮保持系统箭头光标；全仓库 `Lokii/Lokii` 下不再出现 `.pointingHand`。
- 浅色/深色分支一律用语义色或系统材质，不再用 `effectiveAppearance.bestMatch([.darkAqua, .aqua])` 手算颜色，不再手写浅/深两套透明度表。
- 功能零改动：搜索语法、快捷键、双形态、密度档位、跨分类选择、CLI、更新、URL scheme、配置格式保持原样。
- 版本控制用 jj（`jj commit -m "..." <paths>`）；不覆盖 `/Applications/Lokii.app` 运行实例；实机验收用隔离 `CFFIXED_USER_HOME`/`HOME` 启动 `output/Lokii.app`。
- 常用测试命令：`cd Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test --filter <TestClass> 2>&1 | tail -30`；构建：仓库根 `make`。

## Review Focus

- 非 key 窗口 / 失焦时选中行文字是否可读：强调选中白字不得落到未强调浅灰底；未强调选中恢复 label/secondary，离线选中保持可读（测试：`SonomaStyle.selectionTextColor(emphasized:)`、`SearchResultsViewControllerTests` 选中色用例、悬浮行渲染测试）。
- 点击搜索框内联按钮后是否仍能连续键入：`InlinePillButton` 与筛选按钮保持 `acceptsFirstResponder == false`（测试：`CaseSensitivityTests.testModePillButtonsAndLocalizationInvariants`）。
- 悬浮条新尺寸下的高度/整行裁切/停靠：`expandedChromeHeight == 63`、`63 + n*44`、筛选条展开 99/91、可见行数向下取整（测试：`FloatingSearchBarTests.testFloatingSearchBarLayoutHeightCornerRadiusAndTopAnchoredResize` 及吸附测试）。
- 新字号/圆角下长路径与中文标签溢出：搜索容器最小宽 360、内联按钮 26×20、筛选胶囊高 22、悬浮行 44pt 仍截断不裁字（测试：`ToolbarTests`/`FilterPopoverControllerTests` 源码断言 + 实机截图长路径/中文场景）。
- 本地工具链可编译与无玻璃回归：任何 `NSGlassEffectView` 残留都会让 Xcode 16.2 编译失败；任何 `.hudWindow` 回到悬浮条主面板都是回归（测试：`SonomaConvergenceTests` 源码扫描 + `make` 构建通过）。

---

### Task 1: SonomaStyle tokens + 移除 NSGlassEffectView 编译阻塞

**Files:**
- Modify: `Lokii/Lokii/App/ThemeManager.swift`
- Modify: `Lokii/Lokii/FloatingBar/FloatingSearchWindowController.swift`
- Modify: `Lokii/Lokii/SearchWindow/RecentSearchDropdownController.swift`
- Test: `Lokii/Tests/LokiiTests/SonomaConvergenceTests.swift`（新建）

**Interfaces:**
- Consumes: 无
- Produces: `enum SonomaStyle`（`Radius.{control=5,button=6,card=8,hud=10,panel=12}`、`FontSize.{emptyTitle=17,body=13,callout=12,small=11}`、`body(_:)`、`callout(_:)`、`small(_:)`、`monospacedDigit(_:weight:)`、`hoverFill`、`accentSoftFill`、`selectionTextColor(emphasized:)`、`secondarySelectionTextColor(emphasized:)`）

- [ ] **Step 1: 写失败测试**

```swift
// Lokii/Tests/LokiiTests/SonomaConvergenceTests.swift
import AppKit
import XCTest
@testable import LokiiAppLib

final class SonomaConvergenceTests: XCTestCase {
    func testSonomaStyleTokens() {
        XCTAssertEqual(SonomaStyle.Radius.control, 5)
        XCTAssertEqual(SonomaStyle.Radius.button, 6)
        XCTAssertEqual(SonomaStyle.Radius.card, 8)
        XCTAssertEqual(SonomaStyle.Radius.hud, 10)
        XCTAssertEqual(SonomaStyle.Radius.panel, 12)
        XCTAssertEqual(SonomaStyle.FontSize.emptyTitle, 17)
        XCTAssertEqual(SonomaStyle.FontSize.body, NSFont.systemFontSize)
        XCTAssertEqual(SonomaStyle.FontSize.callout, 12)
        XCTAssertEqual(SonomaStyle.FontSize.small, NSFont.smallSystemFontSize)
        XCTAssertEqual(SonomaStyle.body().pointSize, 13)
        XCTAssertEqual(SonomaStyle.small(.medium).pointSize, 11)
        XCTAssertEqual(SonomaStyle.selectionTextColor(emphasized: true), .alternateSelectedControlTextColor)
        XCTAssertEqual(SonomaStyle.selectionTextColor(emphasized: false), .labelColor)
        XCTAssertEqual(SonomaStyle.secondarySelectionTextColor(emphasized: false), .secondaryLabelColor)
    }

    func testNoGlassEffectViewReferencesRemain() throws {
        let files = try TestFixture.repoSwiftFilePaths(inDirectory: "Lokii/Lokii")
        for file in files {
            let src = try TestFixture.readRepoFile(file)
            XCTAssertFalse(src.contains("NSGlassEffectView"), "\(file) 仍引用 NSGlassEffectView")
        }
    }
}
```

- [ ] **Step 2: 运行确认失败**

Run: `cd Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test --filter SonomaConvergenceTests 2>&1 | tail -30`
Expected: 编译失败（`cannot find 'SonomaStyle'` / `NSGlassEffectView`）。

- [ ] **Step 3: 实现**

- `ThemeManager.swift` 增加 `enum SonomaStyle`：数值与签名如 Interfaces；`selectionTextColor` 和 `secondarySelectionTextColor` 按 Global Constraints 选中态规则实现（未强调分别返回 `.labelColor`/`.secondaryLabelColor`，强调次要返回 `.alternateSelectedControlTextColor.withAlphaComponent(0.8)`）。
- `FloatingSearchWindowController.swift`：删掉 `if #available(macOS 26.0, *) { … NSGlassEffectView … } else { … }` 分支，只保留 `NSVisualEffectView`（本任务先保留 `.hudWindow` 与 rim，Task 2 再改）；删除 `glassEffectViewRef` 属性与 `updateGlassCornerRadius` 里的 `glassView` 分支。
- `RecentSearchDropdownController.swift`：`setupPanelSurface()` 删除 `NSGlassEffectView` 分支，只保留 `.popover` 的 `NSVisualEffectView`（本任务保留 rim，Task 6 再删）。

- [ ] **Step 4: 运行通过并验证构建**

Run: `cd Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test --filter SonomaConvergenceTests 2>&1 | tail -20`
Expected: PASS（2 tests）。
Run: `cd /Users/kumiko/Public/lokii && make 2>&1 | tail -5`
Expected: 退出码 0，产出 `output/Lokii.app`。

- [ ] **Step 5: 提交**

```bash
cd /Users/kumiko/Public/lokii
jj commit -m "style(ui): add Sonoma design tokens and remove NSGlassEffectView branches" \
  Lokii/Lokii/App/ThemeManager.swift \
  Lokii/Lokii/FloatingBar/FloatingSearchWindowController.swift \
  Lokii/Lokii/SearchWindow/RecentSearchDropdownController.swift \
  Lokii/Tests/LokiiTests/SonomaConvergenceTests.swift
```

---

### Task 2: 悬浮条面板几何与材质（固定 12pt 圆角 + .popover + 新高度）

**Files:**
- Modify: `Lokii/Lokii/App/WindowPresentationMode.swift`
- Modify: `Lokii/Lokii/FloatingBar/FloatingSearchWindowController.swift`
- Modify: `Lokii/Lokii/FloatingBar/FloatingBarBackingViews.swift`
- Test: `Lokii/Tests/LokiiTests/FloatingSearchBarTests.swift`
- Test: `Lokii/Tests/LokiiTests/SonomaConvergenceTests.swift`

**Interfaces:**
- Consumes: `SonomaStyle.Radius.panel`
- Produces: `FloatingSearchBarLayout.panelCornerRadius: CGFloat = 12`（替代 `collapsedCornerRadius`/`expandedCornerRadius` 全部用法）；`cornerRadius(for:filterBarExpanded:) -> CGFloat` 恒返回 12；`inputBarHeight = 48`、`rowHeight = 44`、`filterStripHeight = 36`

- [ ] **Step 1: 写失败测试**

在 `SonomaConvergenceTests` 增加：

```swift
func testFloatingPanelUsesSonomaMaterialAndFixedRadius() throws {
    XCTAssertEqual(FloatingSearchBarLayout.panelCornerRadius, 12)
    XCTAssertEqual(FloatingSearchBarLayout.cornerRadius(for: .collapsed), 12)
    XCTAssertEqual(FloatingSearchBarLayout.cornerRadius(for: .results(count: 3)), 12)

    let layout = try TestFixture.readRepoFile("Lokii/Lokii/App/WindowPresentationMode.swift")
    XCTAssertFalse(layout.contains("collapsedCornerRadius"))
    XCTAssertFalse(layout.contains("expandedCornerRadius"))

    let controller = try TestFixture.readRepoFile("Lokii/Lokii/FloatingBar/FloatingSearchWindowController.swift")
    XCTAssertTrue(controller.contains("material = .popover"))
    XCTAssertFalse(controller.contains("material = .hudWindow"))
    XCTAssertFalse(controller.contains("FloatingBarSpecularRimView"))

    let backing = try TestFixture.readRepoFile("Lokii/Lokii/FloatingBar/FloatingBarBackingViews.swift")
    XCTAssertFalse(backing.contains("FloatingBarSpecularRimView"))
}
```

更新 `FloatingSearchBarTests.testFloatingSearchBarLayoutHeightCornerRadiusAndTopAnchoredResize` 期望值：`expandedChromeHeight == 63`（48+1+6+8），三个 `cornerRadius` 均 `12`，收起高 `48`，行高相关为 `63 + n*44`（1/4/7 行及 50 行封顶、窄屏 4 行），message 高 `63 + 76 = 139`，筛选条展开 `expandedChromeHeight(filterBarExpanded: true) == 99`、筛选展开收起高 `91`、`63 + 1*44` 同理；同文件吸附测试里的 `let rowHeight: CGFloat = 54` 改 `44`。

- [ ] **Step 2: 运行确认失败**

Run: `cd Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test --filter FloatingSearchBarTests 2>&1 | tail -30`
Run: `cd Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test --filter SonomaConvergenceTests 2>&1 | tail -20`
Expected: 均 FAIL（旧值 29/24/58/73/54/111/103 与旧源码字符串）。

- [ ] **Step 3: 实现**

- `WindowPresentationMode.swift`：`inputBarHeight 48`、`rowHeight 44`、`filterStripHeight 36`；`collapsedCornerRadius`/`expandedCornerRadius` 合并为 `static let panelCornerRadius: CGFloat = SonomaStyle.Radius.panel`；`cornerRadius(for:filterBarExpanded:)` 恒返回 `panelCornerRadius`（删除 `ExpansionState` 分支）。
- `FloatingSearchWindowController.swift`：`visualView.material = .popover`（其余 `behindWindow`/`active` 保持）；删除 `FloatingBarSpecularRimView` 的创建、约束与 `fallbackSpecularRimView` 属性；`updateGlassCornerRadius` 改为把 `glassHostView`/`contentContainer`/`reduceTransparencyBackingView`/`materialView` 的圆角统一设为 `panelCornerRadius`（不再按状态取半径），调用点保持不变。
- `FloatingBarBackingViews.swift`：删除 `FloatingBarSpecularRimView` 类；`FloatingBarReduceTransparencyBackingView.cornerRadius` 默认值改 `SonomaStyle.Radius.panel`。
- 全仓搜索 `collapsedCornerRadius|expandedCornerRadius|FloatingBarSpecularRimView` 清零。

- [ ] **Step 4: 运行通过 + 构建**

Run: `cd Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test --filter FloatingSearchBarTests 2>&1 | tail -20`
Run: `cd Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test --filter SonomaConvergenceTests 2>&1 | tail -20`
Run: `cd /Users/kumiko/Public/lokii && make 2>&1 | tail -5`
Expected: 全部 PASS，构建成功。

- [ ] **Step 5: 提交**

```bash
jj commit -m "style(floating): fixed 12pt panel radius, popover material and Sonoma layout metrics" \
  Lokii/Lokii/App/WindowPresentationMode.swift \
  Lokii/Lokii/FloatingBar/FloatingSearchWindowController.swift \
  Lokii/Lokii/FloatingBar/FloatingBarBackingViews.swift \
  Lokii/Tests/LokiiTests/FloatingSearchBarTests.swift \
  Lokii/Tests/LokiiTests/SonomaConvergenceTests.swift
```

---

### Task 3: 搜索框内联模式按钮与筛选触发按钮（共享调色板 + 删除脉冲）

**Files:**
- Modify: `Lokii/Lokii/Components/InlinePillButton.swift`
- Modify: `Lokii/Lokii/Components/{CaseSensitivity,FuzzyMode,RegexMode,MatchPath}Button.swift`（仅字体/字重跟随 token，如需要）
- Modify: `Lokii/Lokii/SearchWindow/SearchWindowToolbar.swift`
- Modify: `Lokii/Lokii/SearchWindow/SearchWindow.swift`、`Lokii/Lokii/FloatingBar/FloatingSearchWindowController.swift`（filterButton 宽度约束 38→32）
- Test: `Lokii/Tests/LokiiTests/CaseSensitivityTests.swift`
- Test: `Lokii/Tests/LokiiTests/SonomaConvergenceTests.swift`

**Interfaces:**
- Consumes: `SonomaStyle.Radius.control`、`SonomaStyle.hoverFill`、`SonomaStyle.accentSoftFill`
- Produces: `InlinePillButton.intrinsicContentSize == NSSize(width: 26, height: 20)`；`FilterTriggerButton.intrinsicContentSize == NSSize(width: 32, height: 22)`；两者保留 `acceptsFirstResponder == false`

- [ ] **Step 1: 写失败测试**

`SonomaConvergenceTests` 增加：

```swift
func testInlinePillAndFilterTriggerUseSonomaPaletteWithoutPulse() throws {
    let pill = InlinePillButton()
    XCTAssertEqual(pill.intrinsicContentSize, NSSize(width: 26, height: 20))
    XCTAssertFalse(pill.acceptsFirstResponder)

    let trigger = FilterTriggerButton()
    XCTAssertEqual(trigger.intrinsicContentSize, NSSize(width: 32, height: 22))

    let src = try TestFixture.readRepoFile("Lokii/Lokii/Components/InlinePillButton.swift")
    XCTAssertFalse(src.contains("func pulse()"))
    XCTAssertFalse(src.contains(".white"))
    XCTAssertTrue(src.contains("alternateSelectedControlTextColor"))
    XCTAssertTrue(src.contains("SonomaStyle.Radius.control"))

    let toolbarSrc = try TestFixture.readRepoFile("Lokii/Lokii/SearchWindow/SearchWindowToolbar.swift")
    XCTAssertFalse(toolbarSrc.contains("xRadius: 6"))
    XCTAssertTrue(toolbarSrc.contains("SonomaStyle.Radius.control"))
}
```

`CaseSensitivityTests.testModePillButtonsAndLocalizationInvariants`：把 `XCTAssertTrue(btnSrc.contains("func pulse()"))` 改为 `XCTAssertFalse(btnSrc.contains("func pulse()"))`。

- [ ] **Step 2: 运行确认失败**

Run: `cd Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test --filter SonomaConvergenceTests 2>&1 | tail -30`
Expected: FAIL（旧 intrinsic 28×20 / 38×22、旧源码）。

- [ ] **Step 3: 实现**

- `InlinePillButton.swift`：`intrinsicContentSize` 28→26；删除 `pulse()` 方法及 `visualState.didSet` 中对 `pulse()` 的调用；`resolvedColors()` 改为：inactive/inactiveSlashed bg = hover/pressed 时 `SonomaStyle.hoverFill` 否则 clear，fg = slashed `.tertiaryLabelColor`、否则 hover `.labelColor` 否则 `.secondaryLabelColor`；autoActive bg `SonomaStyle.accentSoftFill`、fg `.controlAccentColor`；locked bg `.controlAccentColor`（pressed 用 `.controlAccentColor.withAlphaComponent(0.85)`? 不允许手写两套表，pressed 直接用 `controlAccentColor`）、fg `.alternateSelectedControlTextColor`；`draw(_:)` 圆角 `SonomaStyle.Radius.control`。
- `SearchWindowToolbar.swift` 的 `FilterTriggerButton`：`intrinsicContentSize` 宽 32；`countLabel.font = SonomaStyle.monospacedDigit(11, weight: .medium)`；字体/symbol 用 `SonomaStyle.small(.medium)` 与 11pt 符号；`draw(_:)` 圆角 `SonomaStyle.Radius.control`，active fill `SonomaStyle.accentSoftFill`，hover/pressed fill `SonomaStyle.hoverFill`；删掉多档 `withAlphaComponent` 表。
- `SearchWindow.swift`、`FloatingSearchWindowController.swift` 中 `filterButton.widthAnchor … 38` 改为 32；`SearchWindow.swift` 中 `uri`? 只改宽度。
- `CaseSensitivityTests` 同步断言。

- [ ] **Step 4: 运行通过**

Run: `cd Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test --filter SonomaConvergenceTests 2>&1 | tail -20`
Run: `cd Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test --filter CaseSensitivityTests 2>&1 | tail -20`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
jj commit -m "style(searchbar): Sonoma sizes and semantic states for inline mode pills" \
  Lokii/Lokii/Components/InlinePillButton.swift \
  Lokii/Lokii/Components/CaseSensitivityButton.swift \
  Lokii/Lokii/Components/FuzzyModeButton.swift \
  Lokii/Lokii/Components/RegexModeButton.swift \
  Lokii/Lokii/Components/MatchPathButton.swift \
  Lokii/Lokii/SearchWindow/SearchWindowToolbar.swift \
  Lokii/Lokii/SearchWindow/SearchWindow.swift \
  Lokii/Lokii/FloatingBar/FloatingSearchWindowController.swift \
  Lokii/Tests/LokiiTests/CaseSensitivityTests.swift \
  Lokii/Tests/LokiiTests/SonomaConvergenceTests.swift
```

---

### Task 4: 悬浮筛选胶囊、scope token 与分隔线

**Files:**
- Modify: `Lokii/Lokii/FloatingBar/FloatingBarInlineViews.swift`
- Modify: `Lokii/Lokii/FloatingBar/FloatingScopePillView.swift`
- Modify: `Lokii/Lokii/FloatingBar/FloatingSearchWindowController.swift`
- Test: `Lokii/Tests/LokiiTests/SonomaConvergenceTests.swift`

**Interfaces:**
- Consumes: `SonomaStyle.Radius.{control,button}`、`SonomaStyle.FontSize`、`SonomaStyle.{small,callout}`、`SonomaStyle.{hoverFill,accentSoftFill}`
- Produces: `FloatingGlassPillButton.intrinsicContentSize.height == 22`（inactive）/ `28`（prominentAction）；`FloatingScopePillView` 高 22

- [ ] **Step 1: 写失败测试**

```swift
func testFloatingFilterPillsUseSonomaControlGeometry() throws {
    let small = FloatingGlassPillButton()
    small.title = "PDF"
    small.visualStyle = .inactive
    XCTAssertEqual(small.intrinsicContentSize.height, 22)

    let prominent = FloatingGlassPillButton()
    prominent.title = "继续"
    prominent.visualStyle = .prominentAction
    XCTAssertEqual(prominent.intrinsicContentSize.height, 28)

    let inlineSrc = try TestFixture.readRepoFile("Lokii/Lokii/FloatingBar/FloatingBarInlineViews.swift")
    XCTAssertFalse(inlineSrc.contains("cornerRadius: 6.5"))
    XCTAssertFalse(inlineSrc.contains("bestMatch(from: [.darkAqua, .aqua])"))
    XCTAssertTrue(inlineSrc.contains("separatorColor"))

    let scopeSrc = try TestFixture.readRepoFile("Lokii/Lokii/FloatingBar/FloatingScopePillView.swift")
    XCTAssertFalse(scopeSrc.contains("withAlphaComponent(0.20)"))
    XCTAssertTrue(scopeSrc.contains("SonomaStyle.Radius.control"))
}
```

- [ ] **Step 2: 运行确认失败**

Run: `cd Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test --filter SonomaConvergenceTests 2>&1 | tail -30`
Expected: FAIL。

- [ ] **Step 3: 实现**

- `FloatingBarHairlineDividerView`：`draw(_:)` 改 `NSColor.separatorColor.setFill()` 画底部 1px 线，删除 `bestMatch` 浅深分支。
- `FloatingGlassPillButton`：`intrinsicContentSize` 高 22 / 28、小胶囊 hPad 8、prominent 14；文本字体 small 11 medium、prominent 13 semibold（`visualStyle.didSet` 同步 `textLabel.font`）；`draw(_:)` 圆角小 `SonomaStyle.Radius.control`、prominent `SonomaStyle.Radius.button`，删除描边与手写浅深表；颜色：inactive fg `.secondaryLabelColor`、hover/pressed fill `hoverFill`；neutralActive fill `hoverFill` fg `.labelColor`；accentActive fill `accentSoftFill` fg `.controlAccentColor`；prominentAction fill `.controlAccentColor` fg `.alternateSelectedControlTextColor`；删除该文件全部 `.pointingHand`。
- 悬浮筛选条布局（`FloatingBarInlineViews.swift` 中 `FloatingInlineFilterBarView` 的约束/常量）：spacing 5→6、横向 inset 16→12。
- `FloatingScopePillView.swift`：高度 26→22、圆角 13→`SonomaStyle.Radius.control`、标题 12 medium、清除符号 10；底色 `accentSoftFill`、文字 `.labelColor`、离线 `.secondaryLabelColor`，删除手写边框与浅深表。
- `FloatingSearchWindowController.swift`（输入栏几何，spec §6.1.2）：`searchField.font = .systemFont(ofSize: 17)`（悬浮条输入 17pt）；输入框高 30→28；左侧搜索图标 19pt→16pt（图标框 24→22）；leading 18→16；`clearButton` 图标 16pt、命中区 20×20；`selectedPreviewIconButton` 预览图标 28×28 圆角 7 → 20×20 原生 20pt 图标且不再手切圆角（删除相关 `cornerRadius = 7` 与 `masksToBounds`）；`modeDivider.fillColor = .separatorColor`（去掉 0.45 透明度），`modeDivider` 尺寸 1×16；所有胶囊按钮 `alphaValue = 0.72` 逻辑（`updateControlVisualOpacity`）删除/改为 1.0，状态由颜色表达；若 `FloatingSearchWindowController` 里有 scopePill 高度约束 26，改 22。按钮尺寸约束按 Task 3 的 26×20 内联按钮/32×22 筛选按钮同步调整。

- [ ] **Step 4: 运行通过**

Run: `cd Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test --filter SonomaConvergenceTests 2>&1 | tail -20`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
jj commit -m "style(floating): Sonoma filter pills, scope token and separators" \
  Lokii/Lokii/FloatingBar/FloatingBarInlineViews.swift \
  Lokii/Lokii/FloatingBar/FloatingScopePillView.swift \
  Lokii/Lokii/FloatingBar/FloatingSearchWindowController.swift \
  Lokii/Tests/LokiiTests/SonomaConvergenceTests.swift
```

---

### Task 5: 悬浮结果列表行（44pt 行高、系统选中块、语义文字色、加粗命中）

**Files:**
- Modify: `Lokii/Lokii/FloatingBar/FloatingSearchResultCellView.swift`
- Modify: `Lokii/Lokii/FloatingBar/FloatingSearchWindowController.swift`（单元格注册/字体相关常量）
- Test: `Lokii/Tests/LokiiTests/SonomaConvergenceTests.swift`

**Interfaces:**
- Consumes: `SonomaStyle.{body,small}`、`SonomaStyle.{selectionTextColor,secondarySelectionTextColor}`、`SonomaStyle.Radius.{control,button}`、`SonomaStyle.hoverFill`
- Produces: `FloatingSearchResultCellView.nameLabel.font.pointSize == 13`、`pathLabel.font.pointSize == 11`；`FloatingGlassRowView` 选中块 inset(dx: 8, dy: 1) 圆角 `SonomaStyle.Radius.button`；`setRowSelected(_:)` 保持为默认强调态包装，新增 `setRowSelection(selected: Bool, emphasized: Bool)`

- [ ] **Step 1: 写失败测试**

```swift
func testFloatingResultCellUsesSonomaTypographyAndSelection() throws {
    let cell = FloatingSearchResultCellView()
    XCTAssertEqual(cell.nameLabel.font?.pointSize, 13)
    XCTAssertEqual(cell.pathLabel.font?.pointSize, 11)

    let src = try TestFixture.readRepoFile("Lokii/Lokii/FloatingBar/FloatingSearchResultCellView.swift")
    XCTAssertFalse(src.contains(".white"))
    XCTAssertTrue(src.contains("alternateSelectedControlTextColor"))
    XCTAssertTrue(src.contains("unemphasizedSelectedContentBackgroundColor"))
    XCTAssertTrue(src.contains("insetBy(dx: 8, dy: 1)"))
    XCTAssertTrue(src.contains("SonomaStyle.Radius.button"))
}
```

- [ ] **Step 2: 运行确认失败**

Run: `cd Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test --filter SonomaConvergenceTests 2>&1 | tail -30`
Expected: FAIL。

- [ ] **Step 3: 实现**

- `FloatingGlassRowView`：`interiorBackgroundStyle` 返回 `isSelected ? .emphasized : .normal`；`drawSelection` 用 `bounds.insetBy(dx: 8, dy: 1)`、圆角 `SonomaStyle.Radius.button`、`isEmphasized ? .selectedContentBackgroundColor : .unemphasizedSelectedContentBackgroundColor` 填充；新增 `setRowSelection(selected: Bool, emphasized: Bool)` 传播给 cell（`setRowSelected(_:)` 调用它并传 `emphasized: true`）。
- `FloatingSearchResultCellView`：字体改 `SonomaStyle.body()`/`SonomaStyle.body(.semibold)`（13）、副名 11、路径 11、徽标 11 medium（删除 static 14.5/12.5/12/11 值）；渲染时按 `emphasized` 选 `SonomaStyle.selectionTextColor`/`secondarySelectionTextColor`，删除所有白字与手写 alpha；命中高亮只改字体为 bold，不改颜色（删除按 `isDark` 分支改色的逻辑）；布局 leading 12、图标 24、间距 10（改约束/初始化中的常量）；卷标胶囊高 18、圆角 `SonomaStyle.Radius.button`、底色 `hoverFill`（选中 `alternateSelectedControlTextColor.withAlphaComponent(0.18)`）、文字 11 medium；离线改 `.tertiaryLabelColor`（选中用 secondarySelectionTextColor），删除 `alphaValue = 0.55` 整视图压暗。
- 搜索该文件 `pointingHand`、`.white`、`bestMatch(from:` 清零（`bestMatch` 若仅用于高亮也删除）。

- [ ] **Step 4: 运行通过**

Run: `cd Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test --filter SonomaConvergenceTests 2>&1 | tail -20`
Run: `cd Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test --filter FloatingSearchBarTests 2>&1 | tail -20`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
jj commit -m "style(floating): Sonoma result rows, semantic selection colors and bold-only match highlight" \
  Lokii/Lokii/FloatingBar/FloatingSearchResultCellView.swift \
  Lokii/Lokii/FloatingBar/FloatingSearchWindowController.swift \
  Lokii/Tests/LokiiTests/SonomaConvergenceTests.swift
```

---

### Task 6: 历史下拉 + 悬浮条 toast

**Files:**
- Modify: `Lokii/Lokii/SearchWindow/RecentSearchDropdownController.swift`
- Modify: `Lokii/Lokii/FloatingBar/FloatingSearchWindowController.swift`
- Modify: `Lokii/Lokii/FloatingBar/FloatingSearchWindowController+Search.swift`
- Test: `Lokii/Tests/LokiiTests/SonomaConvergenceTests.swift`
- Test: `Lokii/Tests/LokiiTests/ToolbarTests.swift`（如涉及源码断言）

**Interfaces:**
- Consumes: `SonomaStyle.Radius.panel`、`SonomaStyle.Radius.hud`、`SonomaStyle.{body,small}`、`SonomaStyle.{hoverFill}`、`SonomaStyle.selectionTextColor`
- Produces: `RecentSearchDropdownController.cornerRadius == SonomaStyle.Radius.panel`；toast 背景为 `NSVisualEffectView(.hudWindow, .withinWindow)` 圆角 10

- [ ] **Step 1: 写失败测试**

```swift
func testHistoryDropdownAndToastAreSonomaNative() throws {
    let dropdown = try TestFixture.readRepoFile("Lokii/Lokii/SearchWindow/RecentSearchDropdownController.swift")
    XCTAssertTrue(dropdown.contains("SonomaStyle.Radius.panel"))
    XCTAssertFalse(dropdown.contains("RecentSearchDropdownRimView"))
    XCTAssertFalse(dropdown.contains("addCursorRect(bounds, cursor: .pointingHand)"))
    XCTAssertFalse(dropdown.contains("selectedContentBackgroundColor") == false) // 选中底必须是系统语义色
    XCTAssertTrue(dropdown.contains("selectedContentBackgroundColor"))

    let toastSources = try TestFixture.readRepoFiles([
        "Lokii/Lokii/FloatingBar/FloatingSearchWindowController.swift",
        "Lokii/Lokii/FloatingBar/FloatingSearchWindowController+Search.swift",
    ])
    XCTAssertTrue(toastSources.contains("material = .hudWindow"))
    XCTAssertTrue(toastSources.contains("blendingMode = .withinWindow"))
    XCTAssertFalse(toastSources.contains("NSColor.black.withAlphaComponent(0.72)"))
}
```

- [ ] **Step 2: 运行确认失败**

Run: `cd Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test --filter SonomaConvergenceTests 2>&1 | tail -30`
Expected: FAIL。

- [ ] **Step 3: 实现**

- `RecentSearchDropdownController.swift`：`cornerRadius` 改 `SonomaStyle.Radius.panel`；删除 `RecentSearchDropdownRimView` 类及 `setupPanelSurface` 中的创建/加子视图；删除内容视图浅色 46% 白蒙层（`layer.backgroundColor = white α 0.46` 整段）；行选中底/悬停（`RecentSearchDropdownRowView`）改 `selectedContentBackgroundColor` / `unemphasizedSelectedContentBackgroundColor`，文字用 `SonomaStyle.selectionTextColor(emphasized:)` 与 `.labelColor`，圆角 `SonomaStyle.Radius.control`、水平 inset 4；分组标题 11pt semibold `.secondaryLabelColor`；清空按钮 11pt regular `.secondaryLabelColor`，hover `.labelColor` + `hoverFill` 圆角 5；删除该文件全部 `.pointingHand`（3 处）。
- toast（两文件中的 `setupTransientToast` / 展示逻辑）：容器改 `NSVisualEffectView`（`material = .hudWindow`、`blendingMode = .withinWindow`、`state = .active`），`cornerRadius = SonomaStyle.Radius.hud`、`cornerMask = .layer` 或 `wantsLayer` 连续圆角，label 用 `SonomaStyle.body()` 与 `.labelColor`，padding 水平 12 垂直 7；保留原淡入淡出时长与显示逻辑；删除固定黑色 0.72 背景。

- [ ] **Step 4: 运行通过**

Run: `cd Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test --filter SonomaConvergenceTests 2>&1 | tail -20`
Run: `cd Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test --filter ToolbarTests 2>&1 | tail -20`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
jj commit -m "style(floating): Sonoma history dropdown and HUD toast" \
  Lokii/Lokii/SearchWindow/RecentSearchDropdownController.swift \
  Lokii/Lokii/FloatingBar/FloatingSearchWindowController.swift \
  Lokii/Lokii/FloatingBar/FloatingSearchWindowController+Search.swift \
  Lokii/Tests/LokiiTests/SonomaConvergenceTests.swift
```

---

### Task 7: 筛选 popover（SwiftUI 原生控件与语义色）

**Files:**
- Modify: `Lokii/Lokii/SearchWindow/FilterPopoverView.swift`
- Modify: `Lokii/Lokii/SearchWindow/FilterPopoverController.swift`（仅当去除背景/尺寸适配需要）
- Test: `Lokii/Tests/LokiiTests/FilterPopoverViewTests.swift`、`FilterPopoverControllerTests.swift`
- Test: `Lokii/Tests/LokiiTests/SonomaConvergenceTests.swift`

**Interfaces:**
- Consumes: `SonomaStyle.Radius`（SwiftUI 侧可用 `CGFloat(SonomaStyle.Radius.card)` 等）、系统语义 Color
- Produces: `FilterPopoverView` 不再有 `popoverBackground` 不透明底；复选框/分段/预设/单位均为原生 SwiftUI 控件

- [ ] **Step 1: 写失败测试**

```swift
func testFilterPopoverUsesNativeControlsAndNoHandPickedBackground() throws {
    let src = try TestFixture.readRepoFile("Lokii/Lokii/SearchWindow/FilterPopoverView.swift")
    XCTAssertFalse(src.contains("Color(red: 0.14, green: 0.145, blue: 0.165)"))
    XCTAssertFalse(src.contains("Color(red: 0.965, green: 0.968, blue: 0.978)"))
    XCTAssertTrue(src.contains("toggleStyle(.checkbox)"))
    XCTAssertTrue(src.contains("Picker("))
    XCTAssertFalse(src.contains("RoundedRectangle(cornerRadius: 14"))
}
```

- [ ] **Step 2: 运行确认失败**

Run: `cd Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test --filter SonomaConvergenceTests 2>&1 | tail -30`
Expected: FAIL。

- [ ] **Step 3: 实现**

按 spec §5.3/§5.4 与 §6.1.6 改 `FilterPopoverView.swift`：
- 删除 `popoverBackground` 计算属性及其 `.background(...)`，让 `NSPopover` 材质透出；保留 320pt 宽与 16pt padding。
- 复选框按钮改 `Toggle(...).toggleStyle(.checkbox)`；胶囊单选/时间预设改 `.buttonStyle(.bordered)` + `.controlSize(.small)` 或 `Picker(.segmented)`；单位菜单改 `Picker(.menu).controlSize(.small)`。
- 卡/组圆角统一 6（输入框/小控件）与 8（分组卡），底色用 `.background(.quaternary)` / `Color(nsColor: .controlBackgroundColor)`，描边用 `Color(nsColor: .separatorColor)`，删除全部 `isDark ? … : …` 与硬编码浅深 RGB/透明度表；字号归并 13 semibold 标题 / 13 正文 / 12 / 11，低于 11 的文字消除（图标 symbol 尺寸不算文字）。
- 不改 `calculateBytes`、`sanitizeNumberString`、`decomposeBytes`、`fileTypeItems` 等逻辑 API。

- [ ] **Step 4: 运行通过**

Run: `cd Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test --filter FilterPopoverViewTests 2>&1 | tail -20`
Run: `cd Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test --filter FilterPopoverControllerTests 2>&1 | tail -20`
Run: `cd Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test --filter SonomaConvergenceTests 2>&1 | tail -20`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
jj commit -m "style(filter): native SwiftUI controls and semantic colors in filter popover" \
  Lokii/Lokii/SearchWindow/FilterPopoverView.swift \
  Lokii/Lokii/SearchWindow/FilterPopoverController.swift \
  Lokii/Tests/LokiiTests/SonomaConvergenceTests.swift
```

---

### Task 8: 主窗口工具栏搜索容器 + 侧边栏

**Files:**
- Modify: `Lokii/Lokii/SearchWindow/SearchWindow.swift`
- Modify: `Lokii/Lokii/SearchWindow/SearchWindowToolbar.swift`
- Modify: `Lokii/Lokii/SearchWindow/SidebarTreeViewController.swift`
- Test: `Lokii/Tests/LokiiTests/SonomaConvergenceTests.swift`
- Test: `Lokii/Tests/LokiiTests/SidebarTreeViewControllerTests.swift`
- Test: `Lokii/Tests/LokiiTests/FilterPopoverControllerTests.swift`（`greaterThanOrEqualToConstant: 360`、`filterButton.isBordered = false` 保留，确保仍通过）

**Interfaces:**
- Consumes: `SonomaStyle.{body,small}`、`SonomaStyle.hoverFill`、`SonomaStyle.selectionTextColor`
- Produces: 搜索框 13pt + 默认焦点环；无 `searchDivider`；toolbar 按钮 `isBordered = true`；侧边栏 `rowSizeStyle = .default`，无手写 `.white`

- [ ] **Step 1: 写失败测试**

`SonomaConvergenceTests` 增加：

```swift
func testMainSearchFieldAndSidebarUseSonomaDefaults() throws {
    let windowSrc = try TestFixture.readRepoFile("Lokii/Lokii/SearchWindow/SearchWindow.swift")
    XCTAssertTrue(windowSrc.contains("SonomaStyle.body()"))
    XCTAssertTrue(windowSrc.contains("focusRingType = .default"))
    XCTAssertFalse(windowSrc.contains("searchDivider"))
    XCTAssertFalse(windowSrc.contains("contentView?.wantsLayer = true"))

    let toolbarSrc = try TestFixture.readRepoFile("Lokii/Lokii/SearchWindow/SearchWindowToolbar.swift")
    XCTAssertTrue(toolbarSrc.contains("pinButton.state = isPinned ? .on : .off"))
    XCTAssertFalse(toolbarSrc.contains("pinButton.isBordered = false"))

    let sidebarSrc = try TestFixture.readRepoFile("Lokii/Lokii/SearchWindow/SidebarTreeViewController.swift")
    XCTAssertFalse(sidebarSrc.contains("outlineView.rowHeight = 24"))
    XCTAssertFalse(sidebarSrc.contains("textColor = .white"))
    XCTAssertTrue(sidebarSrc.contains("rowSizeStyle = .default"))
}
```

`SidebarTreeViewControllerTests`：更新原断言 `anchorCell?.iconImageView.contentTintColor == .controlAccentColor`（约 line 386）为不再强调着色（等于 `.labelColor`/`.secondaryLabelColor` 或 nil，按实现选定并写明）；其余失败断言随新行为更新。

- [ ] **Step 2: 运行确认失败**

Run: `cd Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test --filter SonomaConvergenceTests 2>&1 | tail -30`
Expected: FAIL。

- [ ] **Step 3: 实现**

- `SearchWindow.swift`：`searchField.font = SonomaStyle.body()`；`searchField.focusRingType = .default`；删除 `searchDivider`（属性、创建、约束、addSubview）并用 `matchPathButton.trailingAnchor.constraint(equalTo: filterButton.leadingAnchor, constant: -8)` 替代；`searchField.trailingAnchor … caseSensitivityButton.leadingAnchor, constant: -6` 保留；删除 `window.contentView?.wantsLayer = true`；`configureRecentSearchTrigger()` 不再替换 `searchButtonCell.image`（保留 target/action/tooltip 绑定），去掉自定义 14pt symbol 代码；pin 按钮与 reset 按钮在 toolbar 构建里：`isBordered = true`、保留 `.toolbar` bezel；“视图选项”按钮 `isBordered = true`，`contentTintColor` 保持默认（不手染）；`updatePinButtonState()` 设 `pinButton.state = isPinned ? .on : .off`、`pinButton.image = pin/pin.fill`（13pt regular）、删除 `contentTintColor = isPinned ? .controlAccentColor : .secondaryLabelColor`。
- `SearchWindowToolbar.swift`：`pinButton.isBordered = false` → `true`；reset 按钮 `isBordered = false` → `true`；保留 toolbar item identifiers 与顺序（测试断言顺序）；`showViewOptionsMenu` 定位点仍可用。
- `SidebarTreeViewController.swift`：删除 `outlineView.rowHeight = 24` 与 `intercellSpacing = NSSize(width: 0, height: 2)`，加 `outlineView.rowSizeStyle = .default`（保留 `.sourceList`、`headerView = nil`、`.regular` 选中）；删除“active anchor”逻辑（非选中项不再 semibold/accent 图标），选中态文字用 `.alternateSelectedControlTextColor`（强调）/`.labelColor`（未强调），图标/count/badge 同步语义色，删除所有 `.white`；`badgePillView` 改为纯文本 `.secondaryLabelColor` 11pt（移除 layer 底/圆角）；计数保留 `SonomaStyle.monospacedDigit(11)`。
- `SidebarTreeViewControllerTests` 更新对应断言；`FilterPopoverControllerTests` 里 `greaterThanOrEqualToConstant: 360`、`filterButton.isBordered = false` 不能被破坏（筛选按钮保持无边框自绘）。

- [ ] **Step 4: 运行通过**

Run: `cd Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test --filter SonomaConvergenceTests 2>&1 | tail -20`
Run: `cd Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test --filter SidebarTreeViewControllerTests 2>&1 | tail -20`
Run: `cd Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test --filter FilterPopoverControllerTests 2>&1 | tail -20`
Run: `cd Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test --filter ToolbarTests 2>&1 | tail -20`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
jj commit -m "style(window): Sonoma search field, toolbar buttons and source-list sidebar" \
  Lokii/Lokii/SearchWindow/SearchWindow.swift \
  Lokii/Lokii/SearchWindow/SearchWindowToolbar.swift \
  Lokii/Lokii/SearchWindow/SidebarTreeViewController.swift \
  Lokii/Tests/LokiiTests/SidebarTreeViewControllerTests.swift \
  Lokii/Tests/LokiiTests/SonomaConvergenceTests.swift
```

---

### Task 9: 结果表、底部栏与范围条

**Files:**
- Modify: `Lokii/Lokii/Results/SearchResultsTableViews.swift`
- Modify: `Lokii/Lokii/Results/SearchResultsViewController.swift`
- Modify: `Lokii/Lokii/Results/SearchResultsViewController+Columns.swift`
- Modify: `Lokii/Lokii/Results/SearchResultsViewController+Delegates.swift`
- Modify: `Lokii/Lokii/Results/SearchResultsViewController+BottomBar.swift`
- Modify: `Lokii/Lokii/Results/SearchScopeBarView.swift`
- Test: `Lokii/Tests/LokiiTests/SearchResultsViewControllerTests.swift`
- Test: `Lokii/Tests/LokiiTests/SonomaConvergenceTests.swift`

**Interfaces:**
- Consumes: `SonomaStyle.{body,small,monospacedDigit}`、`SonomaStyle.{selectionTextColor,secondarySelectionTextColor}`、`SonomaStyle.Radius.*`
- Produces: `SearchTableView` 不再重写 `drawBackground`；结果高亮仅加粗；日期用本地化 `.medium`/`.short` 格式化器；`LoadMorePillButton`/`StatusFeedbackCapsuleView` 移除，改标准 `NSButton`（`makeLoadMoreButton` / `makeStatusFeedbackButton` 可在 `+BottomBar.swift` 内实现）；`rebuildButton` 保留 `layer.animation(forKey: "spin")` 旋转 key

- [ ] **Step 1: 写失败测试**

`SonomaConvergenceTests` 增加：

```swift
func testResultTableUsesNativeZebraAndSemanticSelection() throws {
    let tableSrc = try TestFixture.readRepoFile("Lokii/Lokii/Results/SearchResultsTableViews.swift")
    XCTAssertFalse(tableSrc.contains("override func drawBackground(inClipRect"))
    XCTAssertFalse(tableSrc.contains("textColor = .white"))
    XCTAssertFalse(tableSrc.contains("bestMatch(from: [.darkAqua, .aqua])"))
    XCTAssertTrue(tableSrc.contains("alternateSelectedControlTextColor"))
    XCTAssertTrue(tableSrc.contains("SonomaStyle.selectionTextColor"))

    let bottomSrc = try TestFixture.readRepoFile("Lokii/Lokii/Results/SearchResultsViewController+BottomBar.swift")
    XCTAssertFalse(bottomSrc.contains("LoadMorePillButton"))
    XCTAssertFalse(bottomSrc.contains("StatusFeedbackCapsuleView"))
    XCTAssertTrue(bottomSrc.contains("SonomaStyle.small()"))

    let scopeSrc = try TestFixture.readRepoFile("Lokii/Lokii/Results/SearchScopeBarView.swift")
    XCTAssertFalse(scopeSrc.contains("pointingHand"))
    XCTAssertFalse(scopeSrc.contains("class LoadMorePillButton"))
}
```

`SearchResultsViewControllerTests`：`RenderStyle(highlightColor: .controlAccentColor, …)` 相关初始化删去 `highlightColor`（若 Task 实现删除属性），命中仅加粗断言保留/补充；日期断言（若有 `yyyy/M/d`）改本地化格式期望；原有 `rebuildButton.layer?.animation(forKey: "spin")` 断言必须继续通过。

- [ ] **Step 2: 运行确认失败**

Run: `cd Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test --filter SonomaConvergenceTests 2>&1 | tail -30`
Expected: FAIL。

- [ ] **Step 3: 实现**

- `SearchResultsTableViews.swift`：删除 `SearchTableView` 的 `drawBackground(inClipRect:)` 重写（保留类及其余键盘/命中回调）；`SearchHighlightCellView` 文字改语义色：未选中 `.labelColor`/`.secondaryLabelColor`，强调选中 `SonomaStyle.selectionTextColor(true)`/`secondarySelectionTextColor(true)`，未强调选中普通语义色；命中高亮只设 bold 字体，不再设置 `highlightColor`（可保留 `RenderStyle.highlightColor` 字段但不再使用，或删除并同步测试）；删除 `.white` 与 `bestMatch` 分支；离线行改 `.disabledControlTextColor`（选中用 secondarySelectionTextColor）。
- `SearchResultsViewController.swift` / `+Delegates.swift` / `+Columns.swift`：日期格式化器（`SearchResultsViewController.swift` 约 437）改为缓存 `DateFormatter`（`dateStyle = .medium; timeStyle = .short`），删除 `"yyyy/M/d, HH:mm"`；离线单元格 alpha 改语义色；保留密度档位 `[21,24,27,30,33]` 与默认 24/16/13。
- `+BottomBar.swift`：所有字体改 `SonomaStyle.small()`（`pathBar`/多选摘要/状态标签/fdaHint 11）；`LoadMorePillButton` 实例化处改为标准 `NSButton`（`bezelStyle = .push`、`controlSize = .small`、`title` 用 `attributedTitle` 或 `contentTintColor`，加载态 `isEnabled=false`），删除对旧类的引用；`StatusFeedbackCapsuleView` 实例化改为标准 `NSButton`（`.push`/`.rounded` `.small`）+ `NSProgressIndicator(.spinning, .small)`；`rebuildButton` 改为带 `.toolbar` bordered 样式的符号按钮（`isBordered=true`、`bezelStyle = .toolbar`、toolTip/无障碍标签保留），保留 `spin` 动画 key；`fdaHintButton` 改 `.link`/无边框链接样式 11pt、去掉 `InteractiveHintButton` 手型光标（改箭头）。
- `SearchScopeBarView.swift`：删除 `LoadMorePillButton` 类；去掉 `ScopeSegmentButton` 与动作按钮的 `refusesFirstResponder`/`focusRingType = .none`/`.pointingHand`（保留 `addCursorRect` 删除），`draw` 加 hover/pressed `SonomaStyle.hoverFill` 圆角 4；字号 11.5→`SonomaStyle.small()`；offline 徽标改 `exclamationmark.triangle.fill`（11pt）+ 11pt `.secondaryLabelColor` 文本，删除 0.5pt 圆角胶囊；clear 按钮 16pt 图标 + hover 底；chevron 9pt semibold 保留；动作链接 11pt `.controlAccentColor`。
- `SearchResultsEmptyStateViews.swift` 中的 `StatusFeedbackCapsuleView` 定义若存在（约 734-844）：本任务不删除空态文件（Task 10 处理），但若 `+BottomBar.swift` 原引用了空态文件里的 `StatusFeedbackCapsuleView`，先在空态文件中保留或在本任务删除该类定义并同步 Task 10；推荐直接在本任务定位其定义文件（`SearchResultsEmptyStateViews.swift`）删除该类及引用，避免死代码。

- [ ] **Step 4: 运行通过**

Run: `cd Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test --filter SonomaConvergenceTests 2>&1 | tail -20`
Run: `cd Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test --filter SearchResultsViewControllerTests 2>&1 | tail -30`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
jj commit -m "style(results): native zebra, semantic selection text, Sonoma bottom/scope bars" \
  Lokii/Lokii/Results/SearchResultsTableViews.swift \
  Lokii/Lokii/Results/SearchResultsViewController.swift \
  Lokii/Lokii/Results/SearchResultsViewController+Columns.swift \
  Lokii/Lokii/Results/SearchResultsViewController+Delegates.swift \
  Lokii/Lokii/Results/SearchResultsViewController+BottomBar.swift \
  Lokii/Lokii/Results/SearchScopeBarView.swift \
  Lokii/Tests/LokiiTests/SearchResultsViewControllerTests.swift \
  Lokii/Tests/LokiiTests/SonomaConvergenceTests.swift
```

---

### Task 10: 空态与卷横幅

**Files:**
- Modify: `Lokii/Lokii/Results/SearchResultsEmptyStateViews.swift`
- Modify: `Lokii/Lokii/Results/SearchResultsViewController+EmptyState.swift`
- Modify: `Lokii/Lokii/Components/VolumeBannerView.swift`
- Test: `Lokii/Tests/LokiiTests/SonomaConvergenceTests.swift`
- Test: `Lokii/Tests/LokiiTests/SearchResultsViewControllerTests.swift`（空态相关用例若受影响）

**Interfaces:**
- Consumes: `SonomaStyle.FontSize.emptyTitle`、`SonomaStyle.{body,callout,small}`、`SonomaStyle.Radius.{card,button}`、`SonomaStyle.{hoverFill,accentSoftFill}`
- Produces: `EmptyIconBadgeView` 无圆形底/描边、36pt 符号；`SyntaxTipCardView`/`RecentSearchChipView`/`EmptyActionCardView`/`IdleVolumeChipView` 改为 `NSButton` 子类并保留原有回调/属性接口；所有 `.pointingHand` 清零

- [ ] **Step 1: 写失败测试**

```swift
func testEmptyStateAndBannerAreSonomaConverged() throws {
    let emptySources = try TestFixture.readRepoFiles([
        "Lokii/Lokii/Results/SearchResultsEmptyStateViews.swift",
        "Lokii/Lokii/Results/SearchResultsViewController+EmptyState.swift",
    ])
    XCTAssertFalse(emptySources.contains("pointingHand"))
    XCTAssertFalse(emptySources.contains("bestMatch(from: [.darkAqua, .aqua])"))
    XCTAssertFalse(emptySources.contains("class StatusFeedbackCapsuleView"))
    XCTAssertTrue(emptySources.contains("SonomaStyle.FontSize.emptyTitle"))

    let bannerSrc = try TestFixture.readRepoFile("Lokii/Lokii/Components/VolumeBannerView.swift")
    XCTAssertFalse(bannerSrc.contains("pointingHand"))
    XCTAssertFalse(bannerSrc.contains("bezelColor = .controlAccentColor"))
    XCTAssertTrue(bannerSrc.contains("SonomaStyle.body()"))
}
```

- [ ] **Step 2: 运行确认失败**

Run: `cd Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test --filter SonomaConvergenceTests 2>&1 | tail -30`
Expected: FAIL。

- [ ] **Step 3: 实现**

- `SearchResultsEmptyStateViews.swift`：
  - 删除全部 `effectiveAppearance.bestMatch(...)` 与手写 `.white`/dark-light alpha 表，改语义色（`controlBackgroundColor`、`separatorColor`、`quaternaryLabelColor`、`secondaryLabelColor`、`tertiaryLabelColor`、`controlAccentColor`）。
  - `EmptyIconBadgeView` 改裸 SF Symbol 36pt `.light`、`.tertiaryLabelColor`，删除 44pt 圆底与描边。
  - `SyntaxTipCardView`、`RecentSearchChipView`、`EmptyActionCardView`、`IdleVolumeChipView` 父类由 `NSView` 改 `NSButton`（`isBordered=false`、`focusRingType = .default`、保留原有点击回调属性/初始化签名与 `accessibility` 标签），移除手写 `mouseDown`/tracking 光标管理（或改为标准 button target/action），删除所有 `.pointingHand`；外观：圆角 `SonomaStyle.Radius.card`（chip 用 `button` 6）、`controlBackgroundColor` 底 + 1px `separatorColor` 描边、hover 描边 `controlAccentColor.withAlphaComponent(0.45)`、pressed 底 `SonomaStyle.hoverFill`；语法卡高 38、动作卡高 58、图标井 32 圆角 `button` + `hoverFill`、最近搜索 chip 高 28、外置卷 chip 高 26；文字用 `SonomaStyle` 档位（语法标签 12 mono medium、描述 11、chip 标题 12、动作卡标题 13 medium/副标题 11、卷名 12/状态 11）。
  - 只做视觉/基类收敛，不改空态状态机、按钮文案 key 与布局（560pt 列、网格间距保留）。
- `SearchResultsViewController+EmptyState.swift`：标题统一 `SonomaStyle.FontSize.emptyTitle` 17 semibold（把 18/17 分支合并），副标题 `callout()` 12 regular secondary，规则 tag 11、规则名 12 medium，小节标题 11 medium，链接 11pt（无尾随图标、无手型光标，链接色）；`emptyClearRecentButton`/`emptyManageVolumesButton` 改标准链接文本按钮。
- `VolumeBannerView.swift`：文案 `SonomaStyle.body()` 13pt；主按钮保留 `.push` `.small` + `bezelColor` 替换为 `.borderedProminent`? AppKit 侧改用 `bezelColor` 之外：`bezelStyle = .push`、`controlSize = .small`、`bezelColor` 属于废弃 API 按 spec 去掉，改用 `bezelStyle = .rounded` + `contentTintColor = .controlAccentColor`? 选择：主按钮 `NSButton(title:target:action:)` + `bezelStyle = .rounded`、`.controlSize = .small`、`bezelColor = .controlAccentColor` 若测试/外观仍可，优先用 `.push` + `.small` 不设 bezelColor，使用系统默认（或 attributedTitle 白色/强调底）；次按钮标准 `.rounded .small` bordered；关闭按钮标准符号按钮带 hover `hoverFill`；保留 `NonActivatingButton` 的 `refusesFirstResponder = true` 但不设 `focusRingType = .none`；图标 16pt。

- [ ] **Step 4: 运行通过**

Run: `cd Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test --filter SonomaConvergenceTests 2>&1 | tail -20`
Run: `cd Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test --filter SearchResultsViewControllerTests 2>&1 | tail -30`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
jj commit -m "style(empty): Sonoma empty states, native button cards and simplified volume banner" \
  Lokii/Lokii/Results/SearchResultsEmptyStateViews.swift \
  Lokii/Lokii/Results/SearchResultsViewController+EmptyState.swift \
  Lokii/Lokii/Components/VolumeBannerView.swift \
  Lokii/Tests/LokiiTests/SearchResultsViewControllerTests.swift \
  Lokii/Tests/LokiiTests/SonomaConvergenceTests.swift
```

---

### Task 11: 设置窗容器、侧边栏与通用设置组件

**Files:**
- Modify: `Lokii/Lokii/Preferences/PreferencesWindowController.swift`
- Modify: `Lokii/Lokii/Components/SettingsComponents.swift`
- Modify: `Lokii/Lokii/Preferences/PreferencesGeneralPane.swift`
- Modify: `Lokii/Lokii/Preferences/PreferencesPrivacyAndAboutPanes.swift`
- Modify: `Lokii/Lokii/Preferences/PreferencesView.swift`
- Test: `Lokii/Tests/LokiiTests/SonomaConvergenceTests.swift`

**Interfaces:**
- Consumes: `SonomaStyle.Radius`、系统 SwiftUI 语义色
- Produces: `SettingsSegmentedControl` / `SettingsNumberStepper` 不再被使用（可删除或保留未引用？删除，避免死代码）；通用面板使用 `Picker(.segmented)` + 原生 `TextField(.roundedBorder)` + `Stepper`；`PreferencesWindowController.toolbarStyle = .preference`

- [ ] **Step 1: 写失败测试**

```swift
func testPreferencesUseNativeControls() throws {
    let pwc = try TestFixture.readRepoFile("Lokii/Lokii/Preferences/PreferencesWindowController.swift")
    XCTAssertTrue(pwc.contains("toolbarStyle = .preference"))

    let general = try TestFixture.readRepoFile("Lokii/Lokii/Preferences/PreferencesGeneralPane.swift")
    XCTAssertFalse(general.contains("SettingsSegmentedControl"))
    XCTAssertFalse(general.contains("SettingsNumberStepper"))
    XCTAssertTrue(general.contains("pickerStyle(.segmented)"))

    let components = try TestFixture.readRepoFile("Lokii/Lokii/Components/SettingsComponents.swift")
    XCTAssertFalse(components.contains("struct SettingsSegmentedControl"))
    XCTAssertFalse(components.contains("struct SettingsNumberStepper"))
    XCTAssertFalse(components.contains("ThemedSegmentedControl"))
}
```

- [ ] **Step 2: 运行确认失败**

Run: `cd Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test --filter SonomaConvergenceTests 2>&1 | tail -30`
Expected: FAIL。

- [ ] **Step 3: 实现**

- `PreferencesWindowController.swift`：`toolbarStyle = .preference`。
- `SettingsComponents.swift`：删除 `SettingsSegmentedControl` 与 `SettingsNumberStepper` 及内部辅助视图；`SettingsToggleRow` 去掉 `.controlSize(.small)`（保留 `.switch` 与现有标签结构）；`SidebarItemIcon` 仍为彩色圆角方形但颜色固定为页签语义色（见 `PreferencesView.swift` 的 `sidebarItems`：通用灰、索引蓝、隐私绿、关于橙，不随 FDA 状态改色）；`UpdateBadge` 不再自绘红点，改在 `SidebarList` 行使用 `.badge(item.hasBadge ? 1 : 0)`（仅 when hasBadge 设置非零）。
- `PreferencesGeneralPane.swift`：所有 `SettingsSegmentedControl(...)` 替换为 `Picker("", selection: $binding) { ForEach(options) { Text(...).tag(...) } }.pickerStyle(.segmented).labelsHidden().fixedSize()`（窗口模式/外观/语言三处）；`SettingsNumberStepper` 使用处改为 `HStack { TextField("", value: $..., formatter: ...).textFieldStyle(.roundedBorder).frame(width: 64); Stepper("", value: ...).labelsHidden() }`；CLI 状态徽标改 SF Symbol + 11pt secondary 文案；按钮字号/尺寸用 `.bordered` `.controlSize(.regular)`；`CliErrorDetailSheet` 头部关闭钮改系统 sheet 工具栏取消/关闭项或保留内容但用 `.headline` 13pt + 标准关闭按钮样式，日志区 11pt 等宽、`Color(nsColor: .textBackgroundColor)` 圆角 6。
- `PreferencesPrivacyAndAboutPanes.swift`：状态徽标改 `Label` + `checkmark.circle.fill`/`exclamationmark.triangle.fill` `.secondaryLabelColor` 11pt；footer 用 `.caption`；行内按钮 `.controlSize(.regular)`；路径 11pt 常规（数字可等宽）；关于页版本号 11pt `.secondary` 非等宽；信息值 13pt regular。
- `PreferencesView.swift`：`sidebarItems` 颜色固定；保持 `NavigationSplitView`/`List(.sidebar)`/`Form.grouped`。

- [ ] **Step 4: 运行通过 + 构建**

Run: `cd Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test --filter SonomaConvergenceTests 2>&1 | tail -20`
Run: `cd /Users/kumiko/Public/lokii && make 2>&1 | tail -5`
Expected: PASS 且构建成功。

- [ ] **Step 5: 提交**

```bash
jj commit -m "style(settings): preference toolbar, native pickers/steppers and Sonoma status labels" \
  Lokii/Lokii/Preferences/PreferencesWindowController.swift \
  Lokii/Lokii/Components/SettingsComponents.swift \
  Lokii/Lokii/Preferences/PreferencesGeneralPane.swift \
  Lokii/Lokii/Preferences/PreferencesPrivacyAndAboutPanes.swift \
  Lokii/Lokii/Preferences/PreferencesView.swift \
  Lokii/Tests/LokiiTests/SonomaConvergenceTests.swift
```

---

### Task 12: 索引面板行、标签、诊断区与输入/CLI sheet

**Files:**
- Modify: `Lokii/Lokii/Preferences/PreferencesIndexPane.swift`
- Modify: `Lokii/Lokii/Preferences/SettingsPathRow.swift`
- Modify: `Lokii/Lokii/Preferences/ManagedVolumeRows.swift`
- Modify: `Lokii/Lokii/Preferences/IndexPathDiagnosticSection.swift`
- Modify: `Lokii/Lokii/Preferences/IndexInputSheets.swift`
- Modify: `Lokii/Lokii/Preferences/CliIntegrationGuideSheet.swift`
- Modify: `Lokii/Lokii/Preferences/IndexSettings.swift`（如含 `PillTagView`/`AddPillButton` 定义，按其实际位置修改并同步本任务 Files）
- Test: `Lokii/Tests/LokiiTests/SonomaConvergenceTests.swift`

**Interfaces:**
- Consumes: `SonomaStyle.Radius`、`SonomaStyle.FontSize`、系统语义色
- Produces: `PillTagView` 高 20/圆角 5/11pt 常规、`AddPillButton` 使用 `.bordered` `.small`；`SPR`/`MVR` 行路径 11pt 常规、状态 11pt 符号+文本；诊断色条删除

- [ ] **Step 1: 写失败测试**

```swift
func testIndexPreferencesUseSonomaSurfaces() throws {
    let sources = try TestFixture.readRepoFiles([
        "Lokii/Lokii/Preferences/PreferencesIndexPane.swift",
        "Lokii/Lokii/Preferences/SettingsPathRow.swift",
        "Lokii/Lokii/Preferences/ManagedVolumeRows.swift",
        "Lokii/Lokii/Preferences/IndexPathDiagnosticSection.swift",
    ])
    XCTAssertFalse(sources.contains("DashStrokeStyle"))
    XCTAssertFalse(sources.contains("monospacedSystemFont(ofSize: 11"))
    XCTAssertFalse(sources.contains("size: 9"))
    XCTAssertFalse(sources.contains("frame(width: 2.5"))
    XCTAssertTrue(sources.contains("SonomaStyle"))
}
```

- [ ] **Step 2: 运行确认失败**

Run: `cd Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test --filter SonomaConvergenceTests 2>&1 | tail -30`
Expected: FAIL。

- [ ] **Step 3: 实现**

按 spec §6.3.3：
- 先定位 `PillTagView`/`AddPillButton` 所在文件（`grep -rn "struct PillTagView" Lokii/Lokii`），改：去掉等宽字体/虚线 Capsule；高 20、圆角 5、11pt regular、`quaternaryLabelColor` 底；删除 xmark 悬停变红；`AddPillButton` 改 `.buttonStyle(.bordered)` `.controlSize(.small)` 带 `plus`。
- `SettingsPathRow.swift`、`ManagedVolumeRows.swift`：路径 11pt 常规 `.secondaryLabelColor`；状态删 10pt 以下文字与白底胶囊，改 11pt 文本（可带 6pt 圆点或无边框 SF 符号 `.secondaryLabelColor`）；行内操作按钮改 `.link`/`.bordered` 12pt；删除常驻 0.25 opacity xmark 与 hover 变红（标准 hover 显示/次要色）；行高亮底 `controlAccentColor.withAlphaComponent(0.10)` 圆角 5、无 1pt 描边与水平 padding 跳动。
- `IndexPathDiagnosticSection.swift`：搜索框改 `.textFieldStyle(.roundedBorder)` + 标准按钮，删 32pt 自绘双环；删左侧 2.5pt 色条改 SF Symbol 状态图标；标题 12 semibold、规则代码块 11pt 等宽 `Color(nsColor: .controlBackgroundColor)` 圆角 6、命中 chip 圆角 5 常规 11pt；修复按钮 `.controlSize(.regular)`。
- `PreferencesIndexPane.swift`：顶部错误横幅改圆角 8 的 `Label`/行内提示（`Color(nsColor: .controlBackgroundColor)` 或 `.quaternary` 底）；Section “＋”菜单不再 `.menuIndicator(.hidden)`（使用默认 `Menu` 或 `.bordered` 按钮）；去掉 `.padding(.leading, 16)` 手缩进（平级行或 `DisclosureGroup`）；DisclosureGroup label 回归系统默认 `DisclosureGroup("标题")`；底部保存条 padding 收紧 v8-10，Menu/Button 字体交系统（不用 11pt 自绘色）。
- `IndexInputSheets.swift`、`CliIntegrationGuideSheet.swift`：保留 sheet 与字段；去掉自绘关闭头（用 `.toolbar` cancellationAction 或系统 sheet 关闭），`sectionCard` 改 `GroupBox`/分组 Form 语义底，代码块 `Color(nsColor: .controlBackgroundColor)` 圆角 6、11pt 等宽；标题 `.headline`（13）/说明 12；固定宽度保留。

- [ ] **Step 4: 运行通过 + 构建**

Run: `cd Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test --filter SonomaConvergenceTests 2>&1 | tail -20`
Run: `cd /Users/kumiko/Public/lokii && make 2>&1 | tail -5`
Expected: PASS 且构建成功。

- [ ] **Step 5: 提交**

```bash
jj commit -m "style(settings): Sonoma rows, tags, diagnostics and sheets in index preferences" \
  Lokii/Lokii/Preferences/PreferencesIndexPane.swift \
  Lokii/Lokii/Preferences/SettingsPathRow.swift \
  Lokii/Lokii/Preferences/ManagedVolumeRows.swift \
  Lokii/Lokii/Preferences/IndexPathDiagnosticSection.swift \
  Lokii/Lokii/Preferences/IndexInputSheets.swift \
  Lokii/Lokii/Preferences/CliIntegrationGuideSheet.swift \
  Lokii/Lokii/Preferences/IndexSettings.swift \
  Lokii/Tests/LokiiTests/SonomaConvergenceTests.swift
```
（如 `IndexSettings.swift` 无改动则从 commit 路径移除。）

---

### Task 13: 存储工具箱（侧边栏、占位页、大文件面板与 popover）

**Files:**
- Modify: `Lokii/Lokii/Toolkit/ToolkitView.swift`
- Modify: `Lokii/Lokii/Toolkit/ToolkitWindowController.swift`
- Modify: `Lokii/Lokii/Toolkit/LargeFilesPane.swift`
- Modify: `Lokii/Lokii/Toolkit/LargeFilesSupportingViews.swift`
- Modify: `Lokii/Lokii/Toolkit/LargeFilesViewModel.swift`（仅分类颜色）
- Modify: `Lokii/Lokii/Toolkit/VolumeScopePicker.swift`
- Modify: `Lokii/Lokii/Toolkit/ToolkitMinSizePicker.swift`
- Modify: `Lokii/Lokii/Toolkit/ToolkitSection.swift`（仅颜色如需要）
- Test: `Lokii/Tests/LokiiTests/SonomaConvergenceTests.swift`
- Test: `Lokii/Tests/LokiiTests/ToolkitUITests.swift`（滚动/视图结构测试保持通过；若有断言颜色/字号则更新）

**Interfaces:**
- Consumes: `SonomaStyle.Radius`、`SonomaStyle.FontSize`、系统语义色、`ContentUnavailableView`（`#available(macOS 14)`）
- Produces: 大文件表保持 `ScrollView + LazyVStack` 结构（`ToolkitUITests.testLargeFilesListScrollViewHasBoundedViewportAndScrollsAllRows` 依赖）；行 minHeight 44；表头 28；主按钮无 `Capsule`；分类栏 `.regularMaterial` 背景

- [ ] **Step 1: 写失败测试**

```swift
func testToolkitUsesSonomaSurfaces() throws {
    let pane = try TestFixture.readRepoFile("Lokii/Lokii/Toolkit/LargeFilesPane.swift")
    XCTAssertFalse(pane.contains("textBackgroundColor"))
    XCTAssertFalse(pane.contains("clipShape(Capsule())"))
    XCTAssertTrue(pane.contains("windowBackgroundColor"))
    XCTAssertTrue(pane.contains("ContentUnavailableView"))

    let support = try TestFixture.readRepoFile("Lokii/Lokii/Toolkit/LargeFilesSupportingViews.swift")
    XCTAssertFalse(support.contains("minHeight: 54"))
    XCTAssertTrue(support.contains("minHeight: 44"))

    let toolkit = try TestFixture.readRepoFile("Lokii/Lokii/Toolkit/ToolkitView.swift")
    XCTAssertFalse(toolkit.contains("LinearGradient"))
    XCTAssertFalse(toolkit.contains("safeAreaInset(edge: .top)"))
    XCTAssertTrue(toolkit.contains("ContentUnavailableView"))
}
```

- [ ] **Step 2: 运行确认失败**

Run: `cd Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test --filter SonomaConvergenceTests 2>&1 | tail -30`
Expected: FAIL。

- [ ] **Step 3: 实现**

按 spec §6.3.4：
- `ToolkitView.swift`：`ToolkitSquircleIcon` 改扁平语义色（删除 `LinearGradient` 与渐变描边，用 `Color` 参数 + `Color(nsColor: .system*)` 或 SwiftUI 语义色，尺寸 22/圆角 6 保留）；删除侧边栏顶部 Logo `safeAreaInset(edge: .top)` 块；底部“扫描设置”移入侧边栏 `List` 底部 `Section` 普通行（删除自绘底栏与手调黑/白背景；保留打开设置回调）；分组标题用系统 Section 头；徽标用 `.badge` 或 11pt secondary；`ToolkitComingSoonPane` 改 `ContentUnavailableView`（macOS 14+，`#available(macOS 12/13)` 回退 VStack）；根背景改 `.windowBackgroundColor`。
- `LargeFilesPane.swift` / `LargeFilesSupportingViews.swift` / `LargeFilesViewModel.swift`：根背景 `Color(nsColor: .windowBackgroundColor)`；分类栏改 `.background(.regularMaterial)`（或 `NSVisualEffectView` 包装）并保留自定义/或改 `List(.sidebar)` 行选中——若改造成本高，至少：选中态系统高亮（`selectedContentBackgroundColor`/`accentColor` 实底 + 白色文字）、行高 32、圆角 6、去掉手写浅底/加粗换字重；分类图标颜色改 `Color(nsColor: .system*)` 不是手调 RGB；标题 18 bold→`.title3.bold()`（15-17）；过滤条 `VolumeScopePicker`/`ToolkitMinSizePicker` 从 `useInlineStyle: true` 自绘文本按钮改为默认 `.bordered` 按钮（或移入工具栏 `ToolbarItem`，默认实现移入工具栏）；信息按钮 popover 字号改 13/12/11；表头高 28，系统式排序按钮（无 hover 圆角块、无加粗切换，只加 chevron）；行 minHeight 54→44、去每行 `Divider().opacity(0.6)`、hover 底 `quaternaryLabelColor`、复选框改 `Toggle(.checkbox)` 或标准 checkbox 外观、行内操作按钮用标准无边框符号按钮（删自绘圆角底）、文件名 13pt regular、时间 12pt `monospacedDigit`、大小 13pt regular `monospacedDigit`、卷标改 11pt `.secondaryLabelColor` 纯文本；底栏 padding h16/v8、金额 15pt semibold `.labelColor`（非 accent）、主按钮去 `.clipShape(Capsule())` 用原生 `.borderedProminent`、`清空选择` `.bordered`；空态改 `ContentUnavailableView`（`#available(macOS 14)` 回退 VStack），按钮常规尺寸；`insetBanner` 圆角 8 + `.quaternary` 底 + 橙色 SF Symbol。
- `VolumeScopePicker.swift` / `ToolkitMinSizePicker.swift`：popover 内容单选行改 `.pickerStyle(.inline)`/`.radioGroup` 或原生 `Toggle(.checkbox)`，13pt；徽标改 `.secondary` 文本；按钮 `.controlSize(.regular)`；`useInlineStyle` 删或默认 false。
- 保持 `ToolkitUITests` 的滚动视图与生命周期行为：`LargeFilesPane` 仍使用 `ScrollView + LazyVStack`（不要换 SwiftUI `Table`）。

- [ ] **Step 4: 运行通过 + 构建**

Run: `cd Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test --filter SonomaConvergenceTests 2>&1 | tail -20`
Run: `cd Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test --filter ToolkitUITests 2>&1 | tail -30`
Run: `cd /Users/kumiko/Public/lokii && make 2>&1 | tail -5`
Expected: PASS 且构建成功。

- [ ] **Step 5: 提交**

```bash
jj commit -m "style(toolkit): Sonoma sidebar, large-files table metrics and native empty states" \
  Lokii/Lokii/Toolkit/ToolkitView.swift \
  Lokii/Lokii/Toolkit/ToolkitWindowController.swift \
  Lokii/Lokii/Toolkit/LargeFilesPane.swift \
  Lokii/Lokii/Toolkit/LargeFilesSupportingViews.swift \
  Lokii/Lokii/Toolkit/LargeFilesViewModel.swift \
  Lokii/Lokii/Toolkit/VolumeScopePicker.swift \
  Lokii/Lokii/Toolkit/ToolkitMinSizePicker.swift \
  Lokii/Lokii/Toolkit/ToolkitSection.swift \
  Lokii/Tests/LokiiTests/ToolkitUITests.swift \
  Lokii/Tests/LokiiTests/SonomaConvergenceTests.swift
```

---

### Task 14: 余下手绘表面与全局不变量清扫

**Files:**
- Modify: `Lokii/Lokii/KeyboardShortcuts/RecorderCocoa.swift`
- Modify: `Lokii/Lokii/Components/VolumeScanPopoverView.swift`
- Modify: `Lokii/Lokii/Core/FileIconResolver.swift`
- Modify: `Lokii/Lokii/Components/FDAGuideView.swift`
- Modify: `Lokii/Lokii/Components/FDAGuideWindowController.swift`
- Test: `Lokii/Tests/LokiiTests/SonomaConvergenceTests.swift`
- Test: `Lokii/Tests/LokiiTests/ShortcutRecorderTests.swift`（如断言外观/光标则更新）

**Interfaces:**
- Consumes: `SonomaStyle`、系统语义色/材质
- Produces: 全局 `Lokii/Lokii` 无 `.pointingHand`、无 `NSGlassEffectView`、悬浮条源文件无 `.hudWindow`（toast 的 `material = .hudWindow` 在 Floating 文件内允许，测试需按语义判断：悬浮主面板 setup 无 `.hudWindow` 而 toast 有 `.hudWindow`/`.withinWindow`）

- [ ] **Step 1: 写失败测试**

```swift
func testGlobalSonomaInvariants() throws {
    let files = try TestFixture.repoSwiftFilePaths(inDirectory: "Lokii/Lokii")
    for file in files {
        let src = try TestFixture.readRepoFile(file)
        XCTAssertFalse(src.contains("pointingHand"), "\(file) 仍使用手型光标")
        XCTAssertFalse(src.contains("NSGlassEffectView"), "\(file) 仍引用 NSGlassEffectView")
    }

    let recorder = try TestFixture.readRepoFile("Lokii/Lokii/KeyboardShortcuts/RecorderCocoa.swift")
    XCTAssertTrue(recorder.contains("SonomaStyle") || recorder.contains("bezelStyle = .rounded"))

    let scan = try TestFixture.readRepoFile("Lokii/Lokii/Components/VolumeScanPopoverView.swift")
    XCTAssertFalse(scan.contains("size: 10.5"))
    XCTAssertTrue(scan.contains("ProgressView"))

    let icon = try TestFixture.readRepoFile("Lokii/Lokii/Core/FileIconResolver.swift")
    XCTAssertFalse(icon.contains("bestMatch(from: [.darkAqua, .aqua])"))
    XCTAssertTrue(icon.contains("quaternaryLabelColor") || icon.contains("controlBackgroundColor"))

    let fda = try TestFixture.readRepoFile("Lokii/Lokii/Components/FDAGuideView.swift")
    XCTAssertFalse(fda.contains("NSCursor.pointingHand"))
    XCTAssertFalse(fda.contains("shimmer"))
}
```

- [ ] **Step 2: 运行确认失败**

Run: `cd Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test --filter SonomaConvergenceTests 2>&1 | tail -30`
Expected: FAIL。

- [ ] **Step 3: 实现**

- `RecorderCocoa.swift`：录制器外层外观改标准按钮（`.rounded`/`.bordered` 边框、`SonomaStyle.body()` 13pt），删除自绘渐变/描边与 `.pointingHand`；保留录制交互、快捷键捕获与回调。
- `VolumeScanPopoverView.swift`：标题 13 semibold、正文 12/11，全部 ≥11；按钮 `.bordered`/`.borderedProminent`；进度用原生 `ProgressView`；语义色。
- `FileIconResolver.swift`：云盘角标底改 `controlBackgroundColor`/`quaternaryLabelColor`，11pt 文字，删除 `bestMatch` 浅深分支与手写白色底（角标用于 NSImage 绘制；用语义 `NSColor` 动态取色）。
- `FDAGuideView.swift` / `FDAGuideWindowController.swift`：`IndexingFullScreenOverlayView`、右下 FDA 胶囊、进度条按 spec §6.3.5：进度用原生 `NSProgressIndicator` 或语义强调色进度条，删除 shimmer/装饰动画；FDA 胶囊标准按钮样式、11pt 辅助文字、无手型光标（删除 2 处 `NSCursor.pointingHand.push/pop`）；引导窗内文字 `.headline` 13 / `.callout` 12、链接去手型光标改标准 `.link` 按钮或 `.bordered` 小按钮、图标阴影删手写黑阴影；保留拖拽授权流程回调与文案 key。
- 全局搜索确认 `pointingHand` 在 `Lokii/Lokii` 为 0（除测试）；`rg -n "pointingHand" Lokii/Lokii` 无输出。

- [ ] **Step 4: 运行通过 + 构建**

Run: `cd Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test --filter SonomaConvergenceTests 2>&1 | tail -20`
Run: `cd Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test --filter FDAGuideTests 2>&1 | tail -20`
Run: `cd /Users/kumiko/Public/lokii && make 2>&1 | tail -5`
Expected: PASS 且构建成功。

- [ ] **Step 5: 提交**

```bash
jj commit -m "style(misc): Sonoma shortcut recorder, volume scan popover, cloud badges and FDA guide" \
  Lokii/Lokii/KeyboardShortcuts/RecorderCocoa.swift \
  Lokii/Lokii/Components/VolumeScanPopoverView.swift \
  Lokii/Lokii/Core/FileIconResolver.swift \
  Lokii/Lokii/Components/FDAGuideView.swift \
  Lokii/Lokii/Components/FDAGuideWindowController.swift \
  Lokii/Tests/LokiiTests/SonomaConvergenceTests.swift
```

---

### Task 15: 全量测试、隔离实机截图验收与 PR 交付

**Files:**
- Create: `docs/superpowers/screenshots/2026-12-28-sonoma/…`（隔离实机截图存放，不覆盖用户数据；可用临时目录并在交付说明列出）
- No product code changes unless QA finds defects（发现则修复并单独提交）

**Interfaces:**
- Consumes: 前 14 个任务全部产出
- Produces: 全量 `swift test` 通过、`make` 产物可用、截图核对清单通过、PR 已创建

- [ ] **Step 1: 全量单测**

Run: `cd /Users/kumiko/Public/lokii/Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test 2>&1 | tail -40`
Expected: 全部测试 PASS（若个别无关 Rust/网络用例因环境失败，记录并区分；与本改动相关用例必须全绿）。
可选：`cd /Users/kumiko/Public/lokii && cargo test --workspace --target aarch64-apple-darwin 2>&1 | tail -20`（未改 Rust，应通过）。

- [ ] **Step 2: 隔离实机启动与截图**

```bash
TMP_HOME="$(mktemp -d /private/var/folders/h3/_4182_9j46l_8lcsypm5s0b00000gn/T/opencode/lokii-home.XXXXXX)"
mkdir -p "$TMP_HOME/.config/lokii" "$TMP_HOME/sample"
printf 'hello sonoma\n' > "$TMP_HOME/sample/Report.pdf"
CFFIXED_USER_HOME="$TMP_HOME" HOME="$TMP_HOME" \
  /Users/kumiko/Public/lokii/output/Lokii.app/Contents/MacOS/Lokii &
```
（按需写入临时 config.toml 仅索引 `$TMP_HOME/sample`；不触碰真实 `~/.config/lokii` 和 `/Applications/Lokii.app`。核对进程路径/构建时间确认运行的是刚构建产物。）
用 `swift` 小脚本或 `screencapture -l <CGWindowID>` 截取：悬浮条收起/结果展开（浅色+深色）、筛选条展开、历史下拉、toast、标准窗口空态/结果列表（选中与失焦、离线）、筛选 popover、范围条/底部栏、设置窗四页、工具箱大文件空/列表、快捷键录制器、卷扫描 popover、FDA 引导。逐项对照 spec §7 检查（无胶囊圆角/白边/硬编码白字/手型光标/低于 11pt 文字，浅色深色可读）。发现缺陷则修复、重测并提交 `fix(ui): …`。

- [ ] **Step 3: 交付：fork + push + PR**

```bash
cd /Users/kumiko/Public/lokii
gh repo view Fujiwara-Chika/lokii >/dev/null 2>&1 || gh repo fork huangy7/lokii --clone=false
git remote get-url fork >/dev/null 2>&1 || git remote add fork https://github.com/Fujiwara-Chika/lokii.git
jj bookmark create sonoma-ui -r @-  # 指向包含全部提交的最后一个变更（如 @ 为空则用 @-）
jj git push --remote fork --bookmark sonoma-ui
gh pr create --repo huangy7/lokii --head Fujiwara-Chika:sonoma-ui \
  --title "style(ui): converge to native macOS Sonoma look" \
  --body "Implements docs/superpowers/specs/2026-12-28-sonoma-native-ui-design.md. Phases: floating bar/overlays, main window/results/empty, settings/toolkit. Tests: swift test; make build; see screenshots."
```
（上游台账只读，PR 需维护者合并；本地 `main` 与分支保持可追溯，不覆盖用户 `/Applications/Lokii.app`。）
