# 核心界面 Sonoma 质感打磨规范（2026-12-30）

## 目标
在既有 Sonoma 收敛基础上，只重做两个核心表面：悬浮搜索条（收起/展开/筛选条）与主窗口顶部工具栏 + 空态，解决“平、散、粗糙”与控件尺度不统一。设置页与工具箱冻结，不动。

## 尺度规范
- 间距只用 4 / 8 / 12 / 16 / 20 / 24。
- 字号档位：20 regular（悬浮输入）、17 semibold（空态标题）、14.5/12.5（悬浮结果名/副行）、13 regular/medium/semibold（正文与控件）、12 regular/medium（辅助文字与内联按钮字形）、11 regular/medium（分组标题与脚注）。
- 控件高度：内联模式按钮 28×22，筛选触发按钮 32×24，悬浮筛选胶囊 26 / 主操作 28，历史与外置卷胶囊 28，空态语法卡 40；点击热区不小于 28×24。
- SF Symbol：工具栏/内联图标 13pt medium，悬浮搜索图标 18pt medium，清除图标 16pt regular；不使用字重过细的图标。
- 圆角：控件 6，卡片/胶囊 8，悬浮面板 12（continuous）。仅最外层做一次圆角裁剪。
- 强调色：激活态 = 强调色文字 + 12% 强调色底；选中/锁定 = 实心强调色底 + `alternateSelectedControlTextColor`；不常驻强调色描边。
- 材质与边：悬浮面板 `.popover` + 1px `separatorColor` 发丝内描边（仅一层）；卡片用 `quaternaryLabelColor` 无边框填充，hover 10% 强调色，pressed 16%；全部动态语义色，禁止手写浅/深分叉。

## 具体调整
### 悬浮条
- 新增 1px 语义发丝边（贴着连续圆角，1 物理像素），提升深浅背景下轮廓；保留单层裁剪与抗锯齿。
- 搜索图标 18 medium；右侧模式按钮统一 28×22、12pt 字形、圆角 6；筛选按钮 32×24、图标 13 medium；移除模式区竖分隔线，用 8pt 间距区分。
- 展开按钮 24×24、图标 13 medium；保持 58pt 收起高度、20pt 输入文字、3.5pt 光学居中补偿。
- 悬浮筛选胶囊 26pt 高、圆角 6、12pt medium；scope 胶囊 26pt、圆角 6、13pt medium。

### 主窗口
- 工具栏搜索框 13pt / 28pt 高；内联模式按钮与筛选按钮复用同一 28×22 / 32×24 尺寸与 12pt 字形；视图选项按钮改用 `ellipsis.circle` 符号，不再渲染本地化成“大小”的字形。
- 空态内容列保持 560pt（窄窗单行胶囊裁剪测试约束）；标题 17 semibold、副标题 12、分组标题 11 semibold secondary；语法卡 40pt 高、语法 12.5 mono medium、描述 12 regular；历史/外置卷胶囊高 28、标题 12、状态 11；卡片/胶囊无边框填充，hover 10% 强调色。
- 结果表与面包屑保持现有 Sonoma 行为。

## 验收
- `FloatingSearchBarTests`、`ToolbarTests`、`SonomaConvergenceTests`、`SearchResultsViewControllerTests` 通过。
- 实机隔离截图核对：深色/浅色悬浮条收起与展开结果、主窗口空态与结果列表；量测悬浮条文字墨迹中心与栏中线误差 ≤ 1pt，边缘无毛刺。
- 重新打包 App / DMG 并替换 `/Applications/Lokii.app`，推送 PR。
