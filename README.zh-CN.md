<p align="center">
  <img src="assets/icon.png" width="96" height="96" alt="Lokii Icon">
</p>

<h1 align="center">Lokii</h1>

<p align="center">
  <b>极致轻量、亚毫秒级响应的 macOS 原生即时文件搜索工具 —— 专属于 Mac 的 “Everything” 体验</b>
</p>

<p align="center">
  <b>简体中文</b> | <a href="README.md"><b>English</b></a>
</p>

<p align="center">
  <a href="https://github.com/huangy7/lokii/releases/latest"><b>下载 macOS 版（支持 Apple Silicon 与 Intel）</b></a>
</p>

<p align="center">
  <a href="https://github.com/huangy7/lokii/releases/latest"><img src="https://img.shields.io/github/v/release/huangy7/lokii?style=flat-square&label=latest" alt="最新版本"></a>
  <a href="LICENSE"><img src="https://img.shields.io/github/license/huangy7/lokii?style=flat-square" alt="License"></a>
  <img src="https://img.shields.io/badge/platform-macOS%2013%2B-blue?style=flat-square" alt="Platform">
  <a href="https://github.com/huangy7/lokii/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/huangy7/lokii/ci.yml?branch=main&style=flat-square&label=CI" alt="CI"></a>
  <a href="https://github.com/huangy7/lokii/releases"><img src="https://img.shields.io/github/downloads/huangy7/lokii/total?style=flat-square&color=success" alt="Downloads"></a>
  <img src="https://komarev.com/ghpvc/?username=huangy7-lokii&label=Views&color=0071e3&style=flat-square" alt="Views">
</p>

<p align="center">
  <img src="assets/screenshot-main.png" alt="Lokii 即时搜索主界面" width="880">
</p>

Lokii 是一款专为 Mac 用户与开发者打造的原生即时文件搜索利器，为你带来类似 Windows 下 Everything 般极速、轻巧的文件检索体验。它基于高性能 Rust v7 内存映射（`mmap`）索引核心（`lokii-core`），通过 UniFFI 桥接至纯原生 Swift/AppKit 双形态界面（标准双栏窗口与液态玻璃悬浮搜索条），在百万级文件规模下覆盖本地磁盘、外置磁盘与网络卷，保持极低闲置内存占用、亚毫秒级输入即检索响应与 FSEvents 实时增量同步。

## 视频演示

https://github.com/user-attachments/assets/5fc63fa8-5f57-492e-861e-dc051cbc4e4f

## 安装方式

### 方式一：Homebrew 安装（推荐）

通过官方 Tap 安装 Lokii Cask：

```bash
brew tap huangy7/tap
brew install --cask lokii
```

或使用单行命令：

```bash
brew install --cask huangy7/tap/lokii
```

### 方式二：直接下载 DMG 镜像

在 [Releases 页面](https://github.com/huangy7/lokii/releases/latest) 获取适合你 Mac 芯片架构的最新安装包：

| 芯片架构 / 平台 | 适用机型 | 安装包（.dmg） |
| :--- | :--- | :--- |
| **Apple Silicon** | 搭载 Apple Silicon 芯片的 Mac（M1 / M2 / M3 / M4 系列） | [Lokii-arm64.dmg](https://github.com/huangy7/lokii/releases/latest/download/Lokii-arm64.dmg) |
| **Intel 芯片** | 搭载 Intel Core 处理器的 Mac 机型 | [Lokii-x86_64.dmg](https://github.com/huangy7/lokii/releases/latest/download/Lokii-x86_64.dmg) |

下载后打开 `.dmg` 镜像，将 `Lokii.app` 拖入 `Applications`（应用程序）目录即可。

## 核心功能

| 功能 | 说明 |
| :--- | :--- |
| **亚毫秒级即时检索** | 输入即出结果，依托 v7 分段只读内存映射索引、静态上界剪枝与并发检索管线，在百万级文件规模下保持亚毫秒至数毫秒响应与热启动秒查；纯 Rust 索引核心在 400 万条目下闲置 mmap 仅约 6 MB，整机桌面应用稳定保持轻量占用（通常数十至百 MB 内，不随文件量线性膨胀）。 |
| **双窗口形态热切换（`⌘⇧M`）** | 支持无标题栏**液态玻璃悬浮搜索条**（空输入自动收折、内联筛选胶囊）与**标准窗口**（目录分布侧栏、自定义结果列、可点击底栏面包屑）间携带查询上下文无缝切换，双形态共用**液态玻璃搜索历史下拉框**，支持键盘回填与单条/一键清理。 |
| **全模态引擎、路径匹配与拼音/CJK** | 支持子串、通配符（`*`, `?`）、行内/锁定正则（`/.../`）、跳字模糊匹配、智能大小写（`Aa` 自动/开/关）、可切换**完整路径匹配**（`/` 胶囊，支持 `~` 家目录展开与中英系统目录别名）、或查询（`\|`）、精确词组（`"..."`）、排除（`!`），以及中文混拼与简繁汉字双向透明互搜。 |
| **空间工具箱、筛选与大文件清理** | 内置可扩展**空间工具箱**，提供纯内存零磁盘读取的**大文件清理**面板（八分类体积分布、按卷与体积下限筛选、跨分类持久勾选、多列双向排序与快速查看）；配合过滤浮层（`⌥F`）与内联语法（`ext:`、`type:`、`size:`、`mtime:`、`in:`）实现全量分片 Top-K 排序，删除前自动校验并警示仅云端占位文件（`SF_DATALESS`）。 |
| **外置磁盘、NAS 与离线检索** | 外置盘与 SMB/网络卷按独立分片索引，断开后保留离线缓存可搜；默认开启网络卷 FSEvents 实时监听，并支持菜单栏与主界面按卷手动刷新索引及查看实时进度，配合按卷定时重扫策略、统一状态提示条与 `getattrlistbulk` 批量加速扫盘。 |
| **FSEvents 增量覆盖层与自适应防抖（Cache v7）** | 原生文件级 FSEvents 事件流配合检查点离线回放与 inode 目录重命名追踪；在只读 v7 mmap 索引之上叠加零开销增量覆盖层，日常增删改免全表重建；内置三级自适应防抖（轻量 15ms 快车道、突发 500ms 合并与高频目录动态降频），调整索引范围时走增量差分更新。 |
| **本机云盘、排除规则与路径排查** | 按需开启 iCloud 云盘与 `~/Library/CloudStorage`，内置 `SF_DATALESS` 零下载保护及文档/媒体包浅层索引；支持按文件名与通配符（如 `*.tmp`）配置索引排除规则，设置页提供拖拽式**路径排查**精确定位未收录原因并一键穿透修复。 |
| **全键盘操作流、CLI 与自动更新** | 全局快捷键（`⌘⇧Space`）、`Space` 快速查看（聚焦预览面板时直接上下键切文件）、`Enter` 访达定位、`⌘C` 拷贝路径、`⌘⌥⌫` 立即删除（支持网络卷废纸篓失败回退永久删除）；支持自定义默认排序、默认终端、菜单栏图标显隐与动态程序坞图标策略、签名应用内自动更新及独立 `lokii` 命令行工具。 |

## 搜索语法速查

| 语法示例 | 说明 |
| :--- | :--- |
| `cpfa` / `项目方案` | 中文拼音（首字母、全拼、混拼）与简繁汉字双向透明互搜 |
| `src/main.rs` / `~/Desktop/` | 开启**完整路径匹配**（`/`）后按完整路径与目录匹配，支持 `~` 家目录展开与中英系统目录别名 |
| `in:Downloads` | 限定在指定目录作用域内检索 |
| `ext:pdf,png` / `type:code` | 按扩展名或预设分类筛选（`doc`、`code`、`image`、`media`、`archive`、`folder`） |
| `size:>100m` / `size:10m..500m` | 按文件大小过滤（纯 `size:` 查询自动按体积从大到小排序） |
| `mtime:<7d` / `mtime:>90d` / `mtime:2026-01..2026-06` | 按修改时间过滤（支持 `mtime:` 与 `modified:`） |
| `foo \| bar` / `"exact phrase"` / `!backup` | 管道符或查询、引号精确词组与 `!` 排除条件 |
| `/^IMG_\d+\.png$/` / `*.swift` | 行内正则语法糖与通配符匹配 |

## 命令行工具（CLI）

Lokii 提供原生独立命令行工具 `lokii`，直接通过本地套接字（`~/.config/lokii/query.sock`）复用常驻应用的内存倒排索引，实现零冷启动开销的秒级终端检索。

可在 **设置 → 通用 → 终端与集成** 中一键安装至 `/usr/local/bin/lokii`，或直接调用打包内组件：

```bash
# 1. 基础检索（支持子串、拼音与简繁互搜）
lokii search "开发规范"
lokii search "kfgf"

# 2. 完整路径匹配（-p / --match-path）与扩展名、体积、修改时间组合过滤
lokii search -p "src/main.rs"
lokii search "ext:pdf,md size:>1m mtime:<30d"

# 3. 仅搜索在线卷并限制返回条数
lokii search --online-only -n 20 "report"

# 4. 结构化 JSON / 排序 / 游标分页输出
lokii search --json --mode fuzzy "lokii"
lokii search --format envelope --sort path_asc --limit 100 "ext:rs"
lokii search --format envelope --cursor "<nextCursor>" --limit 100 "ext:rs"

# 5. 基于当前工作目录限域与流式全量导出（替代 find）
lokii search --in . --count
lokii search --in ./src ext:rs --all -0 | xargs -0 wc -l
lokii search --in . "size:>10mb" --all --jsonl -o large_files.jsonl

# 6. Alfred Workflow 格式接入（每条结果自动附带 variables.lokii_url 供 Open URL 一键接力主窗）
lokii search --alfred "query"

# 7. 经由 lokii:// URL Scheme 唤起窗口并自动高亮定位指定路径
lokii open --window standard --select "/path/to/report.pdf" "report"
lokii open --window floating --mode fuzzy "lokii"
```

### URL Scheme 外部接力（`lokii://`）

支持通过 `lokii://search?...` 从外部启动器或快捷指令直达 Lokii 窗口并延续搜索上下文：

- `q`：搜索关键词（省略但提供 `select` 时自动取文件名检索；均省略时仅唤醒聚焦）
- `select`：可选完整路径，结果返回后自动高亮并居中滚动定位该行
- `window`：可选 `standard` 或 `floating`，作为一次性窗口形态覆盖（不修改设置中的默认偏好）
- `mode` / `case` / `match_path` / `sort`：可选检索模式（`auto|substring|wildcard|regex|fuzzy`）、大小写策略（`auto|sensitive|insensitive`）、完整路径匹配（`1|0`）与排序方式（如 `size_desc`）

例如：`lokii://search?q=report&select=%2FUsers%2Fme%2Freport.pdf&window=standard`；`lokii search --alfred` 也会在每条结果的 `variables.lokii_url` 中附带该接力链接，在 Alfred Workflow 中配置 Open URL `{var:lokii_url}` 即可切换至标准窗口继续筛选或清理。

### 后台静默启动（`--background`）

在设置中开启「登录时自动启动」后，Lokii 会在登录 macOS 时默认在后台静默启动；平时手动打开应用仍会正常显示搜索窗口。

如需在自定义启动脚本、自动化工作流或为 `lokii` CLI 预热后台索引服务时静默拉起，可传入 `--background`（其中 `-n` 可确保在 Lokii 已运行时重复调用也不会唤醒既有窗口）：

```bash
open -g -n -a Lokii --args --background
```

若使用 `launchd` LaunchAgent，可直接调用 `/Applications/Lokii.app/Contents/MacOS/Lokii --background`。请勿同时开启「登录时自动启动」与自定义登录脚本，以免并发拉起冲突。

## 为什么选择 Lokii？

macOS 自带了强大的聚焦搜索（Spotlight），但对于开发者和重度电脑用户来说，始终缺少类似 Windows 平台下 voidtools Everything 那种“纯粹、极速、无缝”的文件查找体验。Lokii 正是为此而生。

### Lokii 与 Spotlight 对比

- **专注文件名即时检索**：Spotlight 侧重全盘内容索引、邮件与网络信息聚合，后台持续建立大容量元数据索引，有时会产生较高的磁盘和 CPU 开销。Lokii 专注于文件名与路径检索，采用轻量级内存倒排索引，无后台过度写入，检索近乎零等待。
- **深层代码目录、外置盘与 NAS 全覆盖**：Spotlight 常常对隐藏目录、开发构建产物（如 `node_modules`、`target`、`.git`、`.venv`）、外置磁盘或网络共享存在延迟收录或排除策略。Lokii 借助 FSEvents 实时监听本地与网络卷变更，并为外置盘与 NAS 提供独立分片、按卷手动刷新与离线检索能力。
- **极客搜索语法、中文拼音与大文件清理**：原生支持通配符、行内 `/regex/`、作用域过滤（`in:`）、`size:` / `mtime:` 全局排序找大文件，深度集成汉字混拼与简繁双向互搜，无需繁琐命令即可精准定位。

### Lokii 与 Raycast / Alfred 对比

- **底层引擎的根本差异**：Raycast 和 Alfred 是功能丰富的一站式启动器（Launcher），但它们的文件搜索底层大多依赖系统 Spotlight 的元数据服务。若系统索引尚未建立或处于卡顿状态，启动器内的文件检索同样会受到牵连。
- **双形态交互与极致轻量**：Lokii 的 Rust v7 内存映射索引核心在 400 万条目下闲置 mmap 仅约 6 MB，索引本体几乎不占额外堆内存，使完整桌面应用在百万级文件规模下仍保持轻量占用（通常数十至百 MB 内）。日常随手用**液态玻璃悬浮搜索条**秒搜秒走，需要精细筛选、看目录树或打开空间工具箱批量清理大文件时按 `⌘⇧M` 瞬间展开为**标准窗口**。

## 隐私与安全

Lokii 100% 运行在您的本地 Mac 上。没有任何用户账号体系，没有遥测（Telemetry），不发送任何网络请求。您的文件名、磁盘结构与搜索记录永远不会离开您的设备。

## 从源码构建

### 环境要求

- macOS 13.0+
- Rust stable（2021 edition）
- Xcode 15+（Swift 5.9+）

### 编译与运行

```bash
# 1. 克隆代码仓库
git clone https://github.com/huangy7/lokii.git
cd lokii

# 2. 一键编译应用（自动生成 UniFFI 桥接并编译 Swift 前端）
make

# 3. 运行调试版应用
open output/Lokii.app
```

### 打包 DMG 安装镜像

通过 Makefile 一键构建独立发布的 `.app` 和 `.dmg`：

```bash
# 构建 Apple Silicon 架构版本 (arm64)
make package ARCH=arm64

# 构建 Intel 架构版本 (x86_64)
make package ARCH=x86_64
```

构建输出路径位于 `output/Lokii-<arch>.dmg`。

## 社区交流

- **GitHub Discussions 讨论区**：[交流使用心得、探讨功能规划与问题答疑](https://github.com/huangy7/lokii/discussions)
- **Issue 反馈**：[提交 Bug 报告或功能改进建议](https://github.com/huangy7/lokii/issues)

## 参与贡献

欢迎提交代码、提出改进建议或反馈问题！请参阅 [CONTRIBUTING.md](CONTRIBUTING.md) 了解本地开发环境搭建与 Pull Request 规范。

## 贡献者

<p align="center">
  <a href="https://github.com/huangy7/lokii/graphs/contributors">
    <img src="https://contrib.rocks/image?repo=huangy7/lokii&max=100" alt="Contributors" />
  </a>
</p>

## 许可

基于 [MIT](LICENSE) 开源许可协议发布。

---

<p align="center">
  由 <a href="https://github.com/huangy7">huangy7</a> 开发与维护
</p>
