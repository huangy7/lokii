# Lokii 全界面 Sonoma 原生收敛 设计文档

日期：2026-12-28
状态：待用户确认

## 1. 意图与原因

Lokii 定位为原生 macOS 文件搜索工具，当前代码里的界面分两套语汇：

- 标准窗口骨架（统一工具栏、source-list 侧边栏、fullWidth 结果表、设置页 `NavigationSplitView + Form.grouped`）基本是 AppKit / SwiftUI 原生的。
- 悬浮搜索条及其浮层、结果行细节、空态卡片、搜索框内联按钮、筛选 popover、设置与工具箱中的若干控件，是按 macOS 26 的 Liquid Glass 语汇手绘或降级实现的：29/24pt 胶囊圆角、白色镜面描边、实心强调色胶囊选中、自绘分段控件/步进器/复选框/假表格、固定纯黑 toast 等。

用户在本机 macOS 14.6.1 Sonoma 上使用 Lokii 0.2.6，希望整套界面读起来像一只 Sonoma 原生应用，而不是“在 Sonoma 上降级的 26 液态玻璃”。本次改动只改视觉与控件实现方式，不改功能、信息架构与双形态模型。

## 2. 目标、非目标、反目标

**目标**

- 主窗口、悬浮条、历史下拉、筛选 popover、toast、空态、设置窗、存储工具箱全部采用 Sonoma 原生惯例：系统材质、语义色、系统字号档位、系统控件样式、固定且克制的圆角体系。
- 删除手绘的白色高光/镜面边、手写浅色深色分叉、手写 `.white` 选中文字、无焦点的自绘交互控件、手型光标按钮、无意义的缩放弹跳动效。
- 双形态（标准窗口 / 悬浮搜索条）、搜索语法、快捷键、密度调节、跨分类选择、CLI/更新等所有功能保持不变。
- 改动后 `make` 可产出可运行 debug app，相关单测更新并通过，可在 Sonoma 实机截图验收。

**非目标**

- 不改 Rust 核心、索引格式、配置格式、搜索算法、快捷键绑定、URL scheme。
- 不做 Spotlight / Finder 式交互重构（用户已否决方案 C）：悬浮条仍是独立浮动面板，结果仍是双行文件条，标准窗口仍保留左侧目录树与底部面包屑。
- 不引入设计系统库、不引第三方 UI 依赖。
- 不重写设置/工具箱的信息架构（页签、分区、表单行归属不变）。

**反目标（出现即算失败）**

- 任何界面再次出现 24–29pt 的全胶囊面板圆角、白色/黑色手调描边高光、120ms 缩放脉冲、自绘复选框、自绘分段控件。
- 视觉改动破坏键盘焦点、点击区域或现有交互测试覆盖的行为（如搜索框输入不被按钮抢焦点、结果行双击/回车、跨分类勾选保持）。
- 选中态文字在非蓝色强调色、石墨色、提高对比度下不可读（即再次使用硬编码 `.white`）。

## 3. 约束

- 平台：macOS 13+ 部署目标，实际验收基线为本机 macOS 14.6.1 Sonoma；Swift 5.9 工具链、SwiftUI + AppKit 混用现状保留。
- 仓库为纯 Git 克隆（上游 `huangy7/lokii`，本地 `/Users/kumiko/Public/lokii`）；按用户规则以 `jj git init --colocate` 接管本地版本控制。
- 现有测试与旧视觉数值耦合（`FloatingSearchBarTests` 断言 29/24 圆角、`SearchResultsViewControllerTests` 断言行高档位、`CaseSensitivityTests` 读取 `InlinePillButton.swift` 源码文本）；改动必须同步更新这些测试或保留它们断言的源码结构约定。
- 构建依赖 SwiftPM 拉取 Sparkle 2.10.0（本次构建已成功拉取并编译）；仓库当前 main 的 `NSGlassEffectView` 分支在本机 Xcode 16.2 / SDK 15.2 上编译失败，本次一并移除。

## 4. 方案对比与选择

| 方案 | 内容 | 取舍 | 结论 |
|---|---|---|---|
| A. 只改悬浮条与浮层 | 仅把 14/15 的悬浮条降级路径换成 Sonoma 材质、圆角、字号、选中态；主窗口/设置不动 | 范围小、风险低；但标准窗口空态与设置/工具箱中同样的手绘控件仍在，违和感只消掉一半 | 未选 |
| **B. 全界面 Sonoma 原生收敛** | A + 主窗口结果行/空态/搜索框按钮/筛选 popover + 设置与工具箱里“重画系统已有控件”的部分换回原生控件与语义色/字号 | 三个区域都要动，测试面较大；但全局一致，顺带修掉不可 Tab 到达、禁用焦点环等无障碍问题，可分三阶段落地、独立回退 | **已选** |
| C. B + Spotlight/Finder 式结构重塑 | 再把悬浮条改成 Spotlight 式输入面板、结果行压到 40–44pt，标准窗口 Finders 化 | 最“原生”，但改掉 Lokii 双行结果条等识别度，回归面最大 | 未选 |

## 5. 统一设计语言（Sonoma 规则）

以下规则对所有区域生效；实现时先建共享 token/工具，再逐区替换，禁止各处重新发明数值。

### 5.1 圆角阶梯

| token | 值 | 用途 |
|---|---|---|
| `radiusControl` | 5 | 内联小按钮、筛选胶囊、scope token、下拉行选中 |
| `radiusButton` | 6 | 小按钮/令牌、悬浮条无边框按钮悬停底 |
| `radiusCard` | 8 | 空态卡片、chip、banner、表格内小控件 |
| `radiusHUD` | 10 | toast |
| `radiusPanel` | 12（continuous） | 悬浮搜索条面板（收起/展开统一固定）、历史下拉 |

- 删除收起 29 / 展开 24 圆角及运行时圆角形变；10、12 以外的旧圆角（13、14、16、9.5、7.5、6.5、4.5、22 等）按上表归并。
- 系统绘制的控件（`NSButton`、`NSPopover`、`NSWindow`、`NSBox.separator` 等）圆角由 AppKit 决定，不再叠加自绘层。

### 5.2 材质与描边

- 悬浮搜索条与历史下拉在所有系统版本统一使用 `NSVisualEffectView`，`material = .popover`，`blendingMode = .behindWindow`，`state = .active`。移除 `.hudWindow`。
- 删除 `NSGlassEffectView` 分支（`FloatingSearchWindowController`、`RecentSearchDropdownController` 各一处）。原因：本机工具链为 Xcode 16.2 / macOS 15.2 SDK，仓库当前 main 因 `NSGlassEffectView` 在本地无法编译；且本次视觉方向统一为 Sonoma，不再需要 26 的液态玻璃实现。
- 删除：`FloatingBarSpecularRimView`、`RecentSearchDropdownRimView`、历史下拉浅色模式的 46% 白色蒙层、所有手写白色/黑色透明度边框表。
- toast：`NSVisualEffectView(material: .hudWindow, blendingMode: .withinWindow)`，圆角 10，文字 `.labelColor`。
- 半透明面板内容不再自己画不透明底色；`NSPopover` 内（筛选 popover）内容透明，让系统材质透出。
- 需要分隔时只用 `NSBox.separator` / `separatorColor`（1px 逻辑线，不手调 0.45 透明度）。

### 5.3 语义色

- 文本：`.labelColor`、`.secondaryLabelColor`、`.tertiaryLabelColor`、`.quaternaryLabelColor`；强调（key 窗口）选中态文字用 `.alternateSelectedControlTextColor`，选中态次要文字同色 0.8 透明度（用 `withAlphaComponent` 于语义色）；未强调（非 key 窗口）选中态恢复 `.labelColor` / `.secondaryLabelColor`，不得在白字落浅灰底。离线选中行仍保持可读（用 `.secondaryLabelColor`，不用 `.disabledControlTextColor`）。
- 选中底：`selectedContentBackgroundColor` / `unemphasizedSelectedContentBackgroundColor`；强调色仅用于 `.controlAccentColor` 表示激活/链接/主操作。
- 移除所有 `effectiveAppearance.bestMatch([.darkAqua, .aqua])` 手写浅深分叉和 `NSColor.white` 选中文字。
- 状态指示用 SF Symbol + 语义色（`checkmark.circle.fill` / `exclamationmark.triangle.fill` / `xmark.circle.fill`），文字回落 `.secondaryLabelColor`，不再用彩色圆点 + 彩色文字 + 白底胶囊。
- 图标底色只用系统语义色（`.systemBlue` 等或 SwiftUI `.blue` 等）或模板单色，不再手调 RGB 渐变。
- 强调色只以系统语义形式出现，允许 `controlAccentColor.withAlphaComponent(0.14)` 这类单一强调色浅底，禁止再维护成对的浅/深两套透明度表。

### 5.4 字号阶梯（正文不出现低于 11pt 的文字）

| 角色 | 字号/字重 | 示例 |
|---|---|---|
| 空态标题 | 17 semibold（`.title2` 等） | 所有空态统一，不再 17/18 混用 |
| 主标题/正文强调 | 13 semibold（`.headline`） | 面板标题、行标题 |
| 正文/控件 | 13 regular / medium（`systemFontSize`） | 结果文件名、设置行、菜单项 |
| 次级正文 | 12 regular（`.callout`） | 说明、路径、日期、描述 |
| 辅助 | 11 regular / medium（`smallSystemFontSize`） | 状态栏、时间戳、卷标/徽标、脚注、分组标题 |
| 微型 | 不设 10pt 文字档；仅在确有装饰计数需要时可用 10 medium，正文、元数据标签、可操作文案一律不低于 11 | |

- 所有可见文字不低于 11pt；卷标、状态徽标、路径标签等元数据用 11pt，不再降到 10pt。

- 搜索框主窗口 13pt；悬浮条搜索输入 17pt（大输入场景）；悬浮结果行文件名 13pt、副行 11pt；历史下拉行 13pt（菜单字体）；toast 13pt；底部栏 11pt。
- 数字列/大小/日期用 `monospacedDigitSystemFont`；等宽字体只用于代码与命令片段，不再用于路径标签、版本号、标签 token。
- 日期改本地化格式（`dateStyle = .medium`、`timeStyle = .short`）。

### 5.5 控件与交互

- 凡 AppKit / SwiftUI 已有对应控件（分段、步进、复选框、按钮、菜单、表格选中、侧栏选中、空态）一律换回原生控件；自绘只保留原生确无对应的外形（如悬浮条整体面板、scope 面包屑、语法提示卡）。
- 自绘可点击视图必须继承 `NSButton` 或提供完整按钮语义（`acceptsFirstResponder`、焦点环、空格/回车触发、accessibility role），不再用裸 `NSView + mouseDown`。
- 删除所有控件的 `NSCursor.pointingHand`；按钮、可点卡片、链接按钮的光标全部保持系统箭头（原生 macOS 按钮不改光标）。
- 焦点策略：搜索输入栏内的模式按钮与筛选触发按钮保留 `refusesFirstResponder` / 点击不抢焦点，保证连续键入不被打断；其余转换为标准 `NSButton` 的控件（范围条分段、加载更多、状态反馈、FDA 提示、空态卡片等）正常参与键盘焦点循环，点击后按系统行为移动焦点，不自动把焦点塞回搜索框。主搜索输入框恢复系统焦点环。
- 删除 120ms 缩放脉冲、状态胶囊弹簧等装饰动效；`NSProgressIndicator`/原生按钮按压反馈替代。
- 选中行不再加粗字号（加粗只用于搜索命中高亮）；命中高亮统一为“加粗字重”，不再使用强调色改文字颜色。

### 5.6 版本策略

- 界面在所有系统版本上使用同一套 Sonoma 视觉，删除全部 `if #available(macOS 26.0, *)` 的 `NSGlassEffectView` 分支与 `glassEffectViewRef`，恢复仓库在 Xcode 16.2 / macOS 15.2 SDK 上的可编译性。

## 6. 分区改动明细

### 阶段 1：悬浮搜索条与浮层（优先级最高）

文件：`FloatingBar/*`、`App/WindowPresentationMode.swift`、`Components/InlinePillButton.swift`、`Components/FloatingScopePillView.swift`、`Components/{CaseSensitivity,FuzzyMode,RegexMode,MatchPath}Button.swift`、`SearchWindow/RecentSearchDropdownController.swift`、`SearchWindow/FilterPopover*`。

1. **面板几何与材质**
   - `FloatingSearchBarLayout.cornerRadius(for:filterBarExpanded:)` 恒返回 12；删除 `collapsedCornerRadius`/`expandedCornerRadius` 双值及调用处的形变逻辑。
   - `inputBarHeight` 58 → 48；`rowHeight` 54 → 44；`filterStripHeight` 38 → 36；`filterOnlyBottomPadding` 6、`bodyTopPadding` 6、`bodyBottomPadding` 8 保留。`maxVisibleRows` 7、面板宽度 580 保留。
   - 悬浮条材质统一为 `NSVisualEffectView(.popover, .behindWindow, .active)`；删除 `NSGlassEffectView` 分支与 `glassEffectViewRef`；移除 `FloatingBarSpecularRimView` 与 `fallbackSpecularRimView`。保留 `FloatingBarReduceTransparencyBackingView` 的 `windowBackgroundColor` 降级与圆角 12。
   - 窗口仍为 borderless `NSPanel` + 连续圆角裁剪（不改窗口类型，避免拖拽与动画回归）。
2. **输入栏**
   - 搜索输入 20pt → 17pt；输入框高 30 → 28；左侧图标 19pt → 16pt（框 22）；leading 18 → 16。
   - 保留 `NSSearchField` 去边框、自绘清除按钮与取消搜索按钮 cell 的现有逻辑（悬浮条是键盘优先输入，不自带系统搜索按钮）；清除按钮改 16pt 图标、20×20 命中区。
   - 4 个内联模式按钮：命中框 26×20、圆角 5、文本 11pt medium；off = `.secondaryLabelColor` 文本无底，hover = `.quaternaryLabelColor` 底，autoActive = 强调色文本 + 强调色 0.12 底，locked = `.controlAccentColor` 底 + `.alternateSelectedControlTextColor` 文本；disabled 斜线用 `.tertiaryLabelColor` 1.0pt；删除 `pulse()` 与 `alphaValue = 0.72` 整体压暗（用状态色表达）。
   - `FilterTriggerButton` 38×22 → 32×22，圆角 5，状态色同内联按钮；计数文本 11pt medium。
   - 模式分隔线改 `separatorColor` 全不透明 1×16；删除整组按钮的 0.72 alpha。
   - 放大镜预览图标 28×28 圆角 7 → 20×20 原生 20pt 文件图标，不再手切圆角。
3. **内联筛选条与 scope token**
   - `FloatingGlassPillButton` 保留绘制类但降级为 Sonoma 小控件：高 25 → 22、圆角 5、文本 11pt medium、水平内边距 8；prominent 主操作高 28 → 28、圆角 6、文本 13pt semibold、实心强调色底 + `.alternateSelectedControlTextColor`；其余状态用 off/hover/active 三态（见 5.3），删除 0.75pt 描边与两套透明度表。
   - 筛选条 spacing 5 → 6、横向 inset 16 → 12。
   - `FloatingScopePillView`：高 26 → 22、圆角 13 → 5、文本 12pt medium、清除符号 10pt；底色 `controlAccentColor` 0.14，文字 `.labelColor`，离线 `.secondaryLabelColor`。
4. **悬浮结果列表**
   - 行高 44；单元格 leading 20 → 12，图标 32 → 24，间距 12 → 10。
   - 字体：文件名 14.5 → 13pt regular/semibold（命中加粗），副行/路径 12.5/12 → 11pt regular，卷标 11 → 11pt medium。
   - 选中态：`FloatingGlassRowView` 不再画 44–50pt 实心胶囊；改为 inset(dx: 8, dy: 1)、圆角 6 的圆角选中块，key 窗口用 `selectedContentBackgroundColor`，非 key 用 `unemphasizedSelectedContentBackgroundColor`；`interiorBackgroundStyle` 随选中返回 `.emphasized`（未强调时 `.normal`），强调态文字用 `.alternateSelectedControlTextColor`（主）与同色 0.8（副），未强调态回到 `.labelColor`/`.secondaryLabelColor`，删除全部 `.white` 手写值。
   - 卷标胶囊高 22 → 18、圆角 6 → 4、底色 `quaternaryLabelColor`（选中态 `alternateSelectedControlTextColor` 0.18），11pt medium。
   - 离线条目压暗从整视图 `alphaValue = 0.55` 改为文字 `.tertiaryLabelColor`、图标降饱和/同色处理（保留选中态可读）。
   - 匹配高亮改加粗字重，不改变文字颜色（删除浅色/深色分叉）。
5. **历史下拉**
   - 圆角 16 → 12；删除 `RecentSearchDropdownRimView` 与浅色 46% 白蒙层；`.popover` 材质保留。
   - 选中/悬停：行圆角 5、水平 inset 4；键盘选中用 `selectedContentBackgroundColor` + `.alternateSelectedControlTextColor`，悬停用 `unemphasizedSelectedContentBackgroundColor`。
   - 分组标题 11pt semibold `.secondaryLabelColor`；清空按钮 11pt regular `.secondaryLabelColor`，悬停 `.labelColor` + `quaternaryLabelColor` 圆角 5 底；行高 24 保留。
6. **筛选 popover（SwiftUI）**
   - 删除 `popoverBackground` 的不透明深/浅底色，让 `NSPopover` 材质透出。
   - 复选框改 `Toggle(...).toggleStyle(.checkbox)`；单选胶囊/时间预设改 `.buttonStyle(.bordered)` + `.controlSize(.small)` 或系统 `Picker(.segmented)`；单位菜单改 `Picker(.menu).controlSize(.small)`。
   - 卡片底色/描边改语义色（`.background(.quaternary)` / `Color(nsColor: .separatorColor)`），圆角 8 → 6（输入框/组）、卡片 8；字号归并到 13/11；删除手写 dark/light 分支。
7. **toast**
   - `NSVisualEffectView(.hudWindow, .withinWindow)` 圆角 10、文字 13pt regular `.labelColor`、padding 水平 12 垂直 7；淡入淡出保留。

### 阶段 2：标准窗口、结果区、空态、底部/范围条

文件：`SearchWindow/SearchWindow.swift`、`SearchWindowToolbar.swift`、`SidebarTreeViewController.swift`、`Results/*`、`Components/InlinePillButton.swift`、`Components/VolumeBannerView.swift`。

1. **工具栏与搜索容器**
   - 搜索框 14pt → 13pt；恢复系统焦点环（`focusRingType = .default`）；高 28 保留。
   - 放大镜点击历史的挂钩保留，但去掉自定义 14pt 放大镜图标替换，使用系统默认字形与尺寸。
   - 4 个模式按钮与筛选按钮复用阶段 1 的 Sonoma 小按钮调色板（圆角 5、11pt、语义态），删除 `searchDivider` 的 NSBox 竖线，改为 8pt 间距分隔；容器宽度与按钮命中区（28×20，点击不抢焦点）不变。
   - 钉住与视图选项按钮：从无边框自绘改为带 `.toolbar` 边框样式的标准工具栏按钮；钉住用 `state = .on` + `pin.fill` 表达，不再手染强调色；视图选项保留菜单但按钮走标准悬停/按压底。
   - 删除 `window.contentView?.wantsLayer = true`。
2. **侧边栏**
   - 不再手写 `rowHeight = 24` 与 `intercellSpacing = 2`，改用 `rowSizeStyle = .default`（由系统给 Sonoma 行高与间距）；`style = .sourceList` 保留。
   - 删除硬编码 `.white` 选中色与“当前锚点”加粗/强调色图标态，仅保留系统选中高亮；离线状态用 `.secondaryLabelColor`/`.tertiaryLabelColor`。
   - 行尾状态徽标（`badgePillView` 填充胶囊、10pt）改为纯 `.secondaryLabelColor` 11pt 文本或 SF 状态符号；计数 11pt `monospacedDigit` 保留。
3. **结果表**
   - 删除 `SearchTableView.drawBackground` 自绘斑马纹覆盖，交还 `NSTableView` 原生隔行背景；`style = .fullWidth`、`rowHeights = [21,24,27,30,33]`、图标与密度功能保留。
   - 命中高亮改加粗字重，不再用 `.controlAccentColor` 改文字颜色；强调选中行文字用 `.alternateSelectedControlTextColor`（主）与同色 0.8（副），未强调（非 key 窗口）选中行回到 `.labelColor`/`.secondaryLabelColor`，删除全部 `.white`/浅深分支。
   - 日期列改用本地化 `.medium` 日期 + `.short` 时间格式化器并缓存。
   - 离线行由整视图/文本 `alphaValue = 0.55` 改为 `.disabledControlTextColor`（图标同步降级）；若行同时处于选中态则用 `.secondaryLabelColor` / 强调态 `.alternateSelectedControlTextColor`，保证可读。
4. **底部栏**
   - `pathBar`/多选摘要/状态标签/`fdaHintButton` 字号统一 11pt（小系统字号）；路径栏 `.standard` 样式、`.separator` 分隔、状态 label 右对齐保留。
   - `LoadMorePillButton` 替换为标准 `NSButton`（`.rounded`、`.controlSize = .small`，强调色标题/或 `.bordered`），删除自绘层、9.5 圆角与手型光标。
   - `StatusFeedbackCapsuleView` 替换为小号标准按钮（`.rounded`/`.inline`）+ 原生 `NSProgressIndicator` 旋转态；不再裸 `NSView + mouseDown`。
   - 重建按钮改为标准无边框/工具样式符号按钮（标准悬停底与可访问名称），旋转反馈用 `NSProgressIndicator` 或保留现有旋转但按钮外观原生。
   - `fdaHintButton` 改 `.link` 风格（链接色、无手型光标、11pt）。路径离线压暗如保留 alpha 需限制在路径控件并记录为已知折中。
5. **范围条**
   - 分段按钮改为可聚焦（移除 `refusesFirstResponder`、`focusRingType = .none`），增加标准悬停（`quaternaryLabelColor` 圆角 4 底）与按压态；字号 11.5 → 11；删除手型光标。
   - 离线徽标改 SF Symbol `exclamationmark.triangle.fill` + 11pt `.secondaryLabelColor` 文本，删除 0.5pt 描边胶囊。
   - 清除按钮 16pt 图标、标准悬停底；动作链接 11pt `.controlAccentColor`；chevron 保持 9pt semibold。
6. **空态**
   - 标题统一 17pt semibold；副标题 12pt regular `.secondaryLabelColor`；小节标题 11pt medium；规则 tag 11、规则名 12 medium；链接 11pt（无尾随图标、无手型光标，`.linkColor` 或强调色）。
   - `EmptyIconBadgeView` 删除 44pt 圆形底与描边，改为 36pt SF Symbol（`.light` 字重）`.tertiaryLabelColor`，无浅深分叉。
   - 四类可点卡片/芯片（`SyntaxTipCardView`、`RecentSearchChipView`、`EmptyActionCardView`、`IdleVolumeChipView`）改为 `NSButton` 子类以继承悬停/按压/焦点/无障碍：统一圆角 8（chip 6）、1px `separatorColor` 描边（或纯底）、`controlBackgroundColor` 底；悬停描边 `controlAccentColor` 0.45、按压底 `.quaternaryLabelColor`；删除手写透明度表、浅深分叉与手型光标。
   - 尺寸：语法卡高 38 保留；空态动作卡高 58 保留、图标井 32 圆角 6 用 `quaternaryLabelColor`；最近搜索 chip 高 28；外置卷 chip 高 26。
   - 560pt 居中内容列与 2 列网格布局保留；`emptyClearRecentButton`/`emptyManageVolumesButton` 改标准链接文本按钮 11pt。
7. **卷横幅**
   - 文案 12 → 13pt；按钮字号交还 `.small` 系统按钮（11pt），主按钮保留 `.push` + `.small`，次按钮改标准 `NSButton`（`.rounded`/`.push` `.small`），关闭按钮改标准符号按钮并带悬停底。
   - 保留 `NonActivatingButton` 的“不抢搜索焦点”行为（`refusesFirstResponder`），但不再额外设 `focusRingType = .none`；主按钮不再使用废弃的 `bezelColor` 写法。

### 阶段 3：设置窗与存储工具箱

文件：`Preferences/*`、`Components/SettingsComponents.swift`、`Components/FDAGuideView.swift`、`Components/FDAGuideWindowController.swift`、`Components/VolumeScanPopoverView.swift`、`Core/FileIconResolver.swift`、`KeyboardShortcuts/RecorderCocoa.swift`、`Toolkit/*`。

1. **设置窗容器**
   - `PreferencesWindowController.toolbarStyle` 改为 `.preference`；`NavigationSplitView` + `.listStyle(.sidebar)` 保留。
   - `SidebarItemIcon` 保留系统设置风格的彩色圆角方形图标，但颜色固定为每个页签的语义色（通用灰、索引蓝、隐私绿、关于橙），不再随 FDA 状态改色；更新徽标用 SwiftUI `.badge(1)` 替代自绘红点。
2. **通用面板与设置组件**
   - `SettingsSegmentedControl` 全部替换为 `Picker(...).pickerStyle(.segmented)`（窗口模式、外观、语言）。
   - `SettingsNumberStepper` 替换为 `TextField`（`.roundedBorder`）+ 原生 `Stepper`；焦点环交系统。
   - `SettingsToggleRow` 保留 `.switch`，尺寸交系统默认（移除 `.small`），行结构保留现有 HStack 或改 `LabeledContent`（不强制）。
   - CLI 状态徽标改 SF Symbol + 11pt 状态文本；CLI 行字号 11/13，按钮用 `.bordered` `.controlSize(.regular)`。
   - 关于页：版本号非等宽 11pt `.secondary`；信息值 13pt regular。
   - 隐私页状态徽标改符号 + `.secondaryLabelColor` 文本；footer 用 `.caption`；行内按钮 `.controlSize(.regular)`；路径 11pt 常规字体（数字可等宽）。
3. **索引面板与行组件**
   - `PillTagView`：去掉等宽字体与虚线胶囊；改高 20、圆角 5、11pt regular、`quaternaryLabelColor` 底；删除 xmark 悬停变红。`AddPillButton` 改标准 `.bordered` `.small` 按钮（`plus` + 文案）。
   - `SPR`/`MVR` 行：路径 11pt regular `.secondaryLabelColor`（不再等宽）；状态用 6pt 圆点或不带边框的 SF Symbol + 11pt `.secondaryLabelColor` 文本（删除 10pt 以下文字与白底胶囊）；行内操作按钮改 `.link`/`.bordered` 12pt，删除 9–10.5pt 微型按钮与 0.25 透明度常驻 xmark；删除 hover 变红的删除色；行高亮底 `controlAccentColor` 0.10 + 无边框（不再 1pt 描边 + 水平 padding 跳动）。
   - `IndexPathDiagnosticSection`：搜索框改 `.textFieldStyle(.roundedBorder)` + 标准按钮，删除 32pt 自绘双环焦点框；诊断结果左侧 2.5pt 色条删除，改 SF Symbol 状态图标 + 12pt semibold 标题；规则代码块用 `textBackgroundColor` 或 `quaternaryLabelColor` 不透明感底色、11pt 等宽；命中 chip 改圆角 5、11pt 常规字体。
   - 索引输入/自定义重扫 sheet 与 CLI 集成 sheet：保留 sheet 形式与字段，去掉手绘标题栏/关闭钮，用系统 sheet（`.toolbar` 取消/确认或保留底部标准按钮）；`sectionCard` 改 `GroupBox` 或分组 `Form` 语义底；代码块 `controlBackgroundColor` 圆角 6、11pt 等宽；固定宽度 340/380/440/540 保留。
   - 索引面板顶部错误横幅：圆角 0 橙底改成 `Label` + `controlBackgroundColor`/`.quaternary` 圆角 8 行内提示，或直接用标准 alert（三处 `.alert` 已原生保留）；Section 的“＋”菜单不再隐藏菜单箭头。
4. **工具箱**
   - 侧边栏：保留 `NavigationSplitView` 与 `.listStyle(.sidebar)`；自绘渐变图标改与设置页一致的扁平语义色圆角方形；删除顶部 Logo 头部；“扫描设置”从自绘底栏移入侧边栏底部 `Section` 普通行（或保留但标准 `.plain` 行样式）；“即将推出”/大小徽标用 `.badge` 或 11pt secondary。
   - `ToolkitComingSoonPane` 改 `ContentUnavailableView`（`#available(macOS 14)`，13 用简化 VStack 回退）；根背景 `textBackgroundColor` → `.windowBackgroundColor`。
   - 大文件面板：根背景 `windowBackgroundColor`；分类栏保留 200pt 宽但改 `.regularMaterial` 背景 + 原生 `List(selection:)` `.listStyle(.sidebar)` 行（选中系统高亮，不靠加粗/换色）；分类图标保留但用扁平语义色；标题 18 bold → `.title3.bold()`；卷范围与最小体积两个自绘“工具栏文字按钮”移入 `.toolbar` 的标准 `Menu`/`Picker` 项（或保留 inline 分支但用系统 `.bordered` 按钮，默认采用移入工具栏）；表头 28pt 高、系统式排序（加粗 + 系统 chevron，无 hover 方块）；行 minHeight 54 → 44、去掉每行重分隔线、悬停底色语义化、复选框改 `Toggle(.checkbox)` 样式、行内操作按钮改标准无边框符号按钮（去掉自绘圆角底）、文件名 13pt regular（选中高亮由行承担）、时间 12pt `monospacedDigit`、大小 13pt regular `monospacedDigit`、卷标改 11pt `.secondaryLabelColor` 纯文本、hover 背景语义化。
   - 底栏 padding 收紧到 h16/v8（约 40pt 高）；金额 15pt semibold `.labelColor`（不再强调色）；主按钮去掉 `.clipShape(Capsule())`，用原生 `.borderedProminent` 常规圆角；`清空选择` 标准 bordered；两处空态改 `ContentUnavailableView`（或回退视图），不再 `.small` 按钮堆叠；`insetBanner` 圆角 8、`quaternaryLabelColor` 底 + 橙色 SF Symbol。
   - 体积范围 / 最小体积 popover：单选列表改 `.pickerStyle(.inline)`/`.radioGroup` 或原生 Toggle 行，13pt；徽标改 secondary 文本；按钮 `.controlSize(.regular)`。
5. **其余手绘表面（一并收敛，不留例外）**
   - `KeyboardShortcuts/RecorderCocoa.swift`：录制器按钮改标准边框样式（`.rounded`/`.bordered`、系统字号 13pt），删除自绘外观与手型光标。
   - `Components/VolumeScanPopoverView.swift`：所有文字 ≥ 11pt（标题 13 semibold、正文 12/11），按钮用标准 `.bordered`/`.borderedProminent`，进度用原生 `ProgressView`。
   - `Core/FileIconResolver.swift`：云盘图标角标改系统语义底（`controlBackgroundColor`/`quaternaryLabelColor`）与 11pt 文本，删除手写浅/深白色底。
   - `Components/FDAGuideView.swift` 内的 `IndexingFullScreenOverlayView`、右下 FDA 胶囊、shimmer 进度条：进度改原生 `NSProgressIndicator`（或语义强调色进度条，不再用 shimmer 装饰），FDA 胶囊改标准按钮样式（11pt 辅助文字、无手型光标），覆盖层背景用系统材质/语义色。
   - 快捷录制器、卷扫描 popover、FDA 引导窗/覆盖层加入实机截图清单。

## 7. 测试、验证与验收

**单测更新**

- `FloatingSearchBarTests`：圆角断言改 12（收起/展开/筛选条展开统一）；行高相关用新的 44 常量；布局高度断言同步（输入栏 48、行高 44、筛选条 36）。
- `SearchResultsViewControllerTests`：密度行高档位保留（未改）；新增/更新选中文字语义色与命中仅加粗的断言；日期格式化相关断言随本地化格式更新。
- `CaseSensitivityTests` 中读取 `InlinePillButton.swift` 的源码约定测试：按新实现结构同步预期，保持其防止回归的目的。
- 新增少量针对 token 的测试（圆角面板固定 12、悬浮条用系统材质枚举、无 `.hudWindow` 主面板等可按源码/属性断言）。

**实机验收（必须截图核对）**

- 用隔离环境启动 debug app（`CFFIXED_USER_HOME`/`HOME` 指向临时目录，避免与已安装且正在运行的 Lokii 争用 socket/index/配置），`make` 构建产物 `output/Lokii.app`。
- 核对构建标签与实际进程是刚构建的产物。
- 截图清单：悬浮条收起态（浅色/深色各一）、悬浮条结果展开态（含选中行与窗口失焦态）、内联筛选条展开态、历史下拉、筛选 popover、toast、标准窗口空态、标准窗口结果列表（选中/未选中/离线/失焦）、范围条、底部栏、设置窗（通用/索引/隐私/关于）、工具箱（大文件空态与列表）、快捷键录制器、卷扫描 popover、FDA 引导窗/覆盖层。若隔离环境无索引，准备一个临时小目录作为索引源并写入临时配置，不触碰用户真实配置。
- 对照检查项：无 24/29 胶囊圆角与白边；无硬编码白字；无手型光标按钮；字号不低于 11pt（装饰计数除外）；键盘焦点可见；浅色/深色都通过对比度。
- 运行 `make` 构建通过；运行 Rust + Swift 单测（至少 `cd Lokii && LOKII_RUST_TARGET=aarch64-apple-darwin swift test`；如环境允许跑 `make test`）。构建前如 Sparkle 拉取卡住，清理 `.build` 克隆缓存后重试。

## 8. 交付与版本控制

- `jj git init --colocate` 接管仓库；以 `sonoma-ui` 分支/bookmark 分阶段提交（每阶段独立可回退）。
- 完成后按用户默认交付流程：推送分支到用户 fork（`Fujiwara-Chika/lokii`，现上游权限为只读），向上游 `huangy7/lokii` 新建 PR；上游合并需维护者操作，本地保持分支与 `main` 同步。
- 不覆盖 `/Applications/Lokii.app` 运行实例；交付可手动替换的构建产物与截图说明。

## 9. 留给构建者的决定

- 悬浮条材质若 `.popover` 在浅色桌面背景下对比度不足，可改 `.headerView` 或 `.underWindowBackground`，但必须保持无手绘边框与同一 12pt 几何。
- 大文件面板是否将自绘表彻底换成 SwiftUI `Table`：默认保留现有结构做原生样式收敛（为保住跨分类勾选与 hover 操作），若实现中发现 `Table` 能等成本保留交互可另行提出。
- 空态卡片的三态精确透明度、分类栏是否换 `List(selection:)` 的切口位置，由构建者结合测试与渲染效果决定，但不得违反第 5 节语义色/字号/圆角规则。
- 测试中若有额外断言与新字体/圆角/材质耦合，按新规范更新并在 PR 中说明。
