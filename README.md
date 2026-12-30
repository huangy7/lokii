<p align="center">
  <img src="assets/icon.png" width="96" height="96" alt="Lokii Icon">
</p>

<h1 align="center">Lokii</h1>

<p align="center">
  <b>Ultra-fast, lightweight native macOS instant file search tool — like Everything for Mac</b>
</p>

<p align="center">
  <a href="README.zh-CN.md"><b>简体中文</b></a> | <b>English</b>
</p>

<p align="center">
  <a href="https://github.com/huangy7/lokii/releases/latest"><b>Download for macOS (Apple Silicon & Intel)</b></a>
</p>

<p align="center">
  <a href="https://github.com/huangy7/lokii/releases/latest"><img src="https://img.shields.io/github/v/release/huangy7/lokii?style=flat-square&label=latest" alt="Latest release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/github/license/huangy7/lokii?style=flat-square" alt="License"></a>
  <img src="https://img.shields.io/badge/platform-macOS%2013%2B-blue?style=flat-square" alt="Platform">
  <a href="https://github.com/huangy7/lokii/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/huangy7/lokii/ci.yml?branch=main&style=flat-square&label=CI" alt="CI"></a>
  <a href="https://github.com/huangy7/lokii/releases"><img src="https://img.shields.io/github/downloads/huangy7/lokii/total?style=flat-square&color=success" alt="Downloads"></a>
  <img src="https://komarev.com/ghpvc/?username=huangy7-lokii&label=Views&color=0071e3&style=flat-square" alt="Views">
</p>

<p align="center">
  <img src="assets/screenshot-main.png" alt="Lokii instant search window" width="880">
</p>

Lokii is a native macOS instant file search tool engineered for developer-grade speed and desktop ergonomics — bringing the lightning-fast "Everything" file search experience to macOS. Powered by a Rust v7 memory-mapped (`mmap`) index core (`lokii-core`) bridged to a native Swift/AppKit dual-mode UI via UniFFI (Standard Window and Liquid Glass Floating Search Bar), Lokii delivers sub-millisecond search across millions of files on local disks, external drives, and network shares with ultra-low idle memory and real-time FSEvents synchronization.

## Demo

https://github.com/user-attachments/assets/5fc63fa8-5f57-492e-861e-dc051cbc4e4f

## Installation

### Homebrew (Recommended)

Install Lokii via Homebrew Cask from the official tap:

```bash
brew tap huangy7/tap
brew install --cask lokii
```

Or run directly in a single command:

```bash
brew install --cask huangy7/tap/lokii
```

### Direct Download

Download the prebuilt `.dmg` disk image for your Mac architecture from the [Releases page](https://github.com/huangy7/lokii/releases/latest):

| Architecture / Platform | Compatible Devices | Package (.dmg) |
| :--- | :--- | :--- |
| **Apple Silicon** | Mac with Apple Silicon (M1 / M2 / M3 / M4) | [Lokii-arm64.dmg](https://github.com/huangy7/lokii/releases/latest/download/Lokii-arm64.dmg) |
| **Intel** | Mac with Intel Core processors | [Lokii-x86_64.dmg](https://github.com/huangy7/lokii/releases/latest/download/Lokii-x86_64.dmg) |

Open the downloaded `.dmg` and drag `Lokii.app` into your `Applications` folder.

## Features

| Feature | Description |
| :--- | :--- |
| **Instant As-You-Type Search** | Sub-millisecond to single-digit-ms response across millions of files via a v7 segmented read-only mmap index, static upper-bound pruning, and parallel search pipeline — the pure Rust index core takes ~6 MB idle mmap RSS even on 4M entries, keeping the full desktop app lightweight (typically tens to ~100 MB without growing linearly with file count). |
| **Dual Window Modes (`⌘⇧M`)** | Hot-switch with preserved query context between the borderless **Liquid Glass Floating Search Bar** (auto-collapses when empty, inline filter pills) and the **Standard Window** (directory distribution tree sidebar, customizable columns, clickable bottom breadcrumb bar), both sharing a **Liquid Glass Search History** dropdown with keyboard recall. |
| **Multi-Mode Engine, Match Path & CJK/Pinyin** | Substring, wildcard (`*`, `?`), inline/locked regex (`/.../`), jump-character fuzzy matching, smart case sensitivity (`Aa` Auto/On/Off), toggleable **Match Path** (`/` pill, with `~` home expansion and system folder aliases), OR (`\|`), exact phrases (`"..."`), exclusion (`!`), mixed Chinese Pinyin, and bidirectional Simplified/Traditional CJK matching. |
| **Storage Toolbox, Filters & Large File Cleanup** | Built-in **Storage Toolbox** featuring a zero-disk-read **Large File Cleanup** panel (8-category size breakdown, per-volume & min-size filters, persistent cross-category selection, bidirectional sorting, Quick Look), plus visual filter popover (`⌥F`), inline syntax (`ext:`, `type:`, `size:`, `mtime:`, `in:`), global Top-K sorting, and cloud-only (`SF_DATALESS`) deletion warnings. |
| **External Drives, NAS & Offline Search** | Per-volume sharded indexing for external drives and SMB/network shares with offline cached search when disconnected; real-time FSEvents watching on network volumes (enabled by default), per-volume manual index refresh with live progress from the menu bar and main window, per-volume scheduled rescan policies, unified status banners, and `getattrlistbulk` batch scan acceleration. |
| **FSEvents, Incremental Overlay & Adaptive Debounce (Cache v7)** | Native file-level FSEvents stream with checkpointed offline delta replay, inode-based directory rename tracking, zero-overhead incremental overlay on top of read-only v7 mmap snapshots (no full index rebuild on routine edits), 3-tier adaptive debounce (15ms fast lane / 500ms burst / noisy-dir backoff), and incremental scope diff updates. |
| **Cloud Drives, Exclusion Rules & Path Inspector** | Opt-in toggles for iCloud Drive and `~/Library/CloudStorage` with zero-download `SF_DATALESS` protection, shallow `.app` and document/media package indexing, filename/wildcard exclusion rules (e.g., `*.tmp`), plus a drag-and-drop **Path Inspector** in Settings to diagnose excluded paths with one-click fixes. |
| **Keyboard-First Workflow, CLI & Auto-Updates** | Global shortcut (`⌘⇧Space`), Quick Look (`Space`, with Up/Down arrow file switching while the preview panel is focused), `Enter` to reveal in Finder, `⌘C` to copy path, `⌘⌥⌫` Delete Immediately (with permanent-delete fallback when Trash fails on network/external volumes), configurable default sort order, custom default terminal, menu bar icon visibility toggle, dynamic Dock icon policy (`When Open` / `Always` / `Never`), signed in-app auto-updates, and the standalone `lokii` CLI. |

## Search Syntax

| Query Example | Behavior |
| :--- | :--- |
| `cpfa` / `项目方案` | Chinese Pinyin (initials, full, or mixed) and bidirectional Simplified/Traditional CJK matching |
| `src/main.rs` / `~/Desktop/` | Full-path matching and directory browsing with **Match Path** (`/`) enabled (supports `~` home expansion and system folder aliases) |
| `in:Downloads` | Restrict results to a directory scope |
| `ext:pdf,png` / `type:code` | Filter by extension(s) or preset category (`doc`, `code`, `image`, `media`, `archive`, `folder`) |
| `size:>100m` / `size:10m..500m` | File size filter (pure `size:` queries auto-sort largest first) |
| `mtime:<7d` / `mtime:>90d` / `mtime:2026-01..2026-06` | Modified time filter (`mtime:` or `modified:`) |
| `foo \| bar` / `"exact phrase"` / `!backup` | OR union, exact phrase, and exclusion |
| `/^IMG_\d+\.png$/` / `*.swift` | Inline regex sugar and wildcards |

## Command-Line Tool (CLI)

Lokii includes a standalone native CLI tool `lokii` that communicates directly with the running application over a local Unix domain socket (`~/.config/lokii/query.sock`), sharing the in-memory inverted index for instant terminal searches with zero cold-start overhead.

Install it with one click from **Settings → General → Terminal & Integration** to `/usr/local/bin/lokii`, or invoke it directly from the app bundle:

```bash
# 1. Basic search (supports substring, Pinyin, and CJK simplified/traditional interop)
lokii search "documentation"
lokii search "kfgf"

# 2. Full-path matching (-p / --match-path) and extension/size/mtime filters
lokii search -p "src/main.rs"
lokii search "ext:pdf,md size:>1m mtime:<30d"

# 3. Exclude offline external/network volume results and limit output count
lokii search --online-only -n 20 "report"

# 4. Structured JSON / JSONL / Pagination envelope output
lokii search --json --mode fuzzy "lokii"
lokii search --format envelope --sort path_asc --limit 100 "ext:rs"
lokii search --format envelope --cursor "<nextCursor>" --limit 100 "ext:rs"

# 5. Directory scoping (cwd-aware replacement for find) & full streaming export
lokii search --in . --count
lokii search --in ./src ext:rs --all -0 | xargs -0 wc -l
lokii search --in . "size:>10mb" --all --jsonl -o large_files.jsonl

# 6. Alfred Workflow integration (each item includes variables.lokii_url for one-click Open URL handoff)
lokii search --alfred "query"

# 7. Hand off to Lokii window with query and pre-selected path via lokii:// URL Scheme
lokii open --window standard --select "/path/to/report.pdf" "report"
lokii open --window floating --mode fuzzy "lokii"
```

### URL Scheme Handoff (`lokii://`)

External launchers and Shortcuts can hand off search context directly into Lokii via `lokii://search?...`:

- `q`: Search query (when omitted while `select` is provided, defaults to the file name; when both are omitted, activates and focuses the window)
- `select`: Optional full path to highlight and scroll into view once results load
- `window`: Optional `standard` or `floating` one-shot window target override without altering your saved default presentation mode
- `mode` / `case` / `match_path` / `sort`: Optional search mode (`auto|substring|wildcard|regex|fuzzy`), case sensitivity (`auto|sensitive|insensitive`), full-path matching (`1|0`), and sort order (e.g. `size_desc`)

For example: `lokii://search?q=report&select=%2FUsers%2Fme%2Freport.pdf&window=standard`. `lokii search --alfred` also attaches this link in each item's `variables.lokii_url` so an Alfred Open URL `{var:lokii_url}` action can jump straight to the standard window.

### Background Startup (`--background`)

Enabling **Launch at Login** in Settings starts Lokii silently in the background when you sign in, while manual launches still open search.

For custom startup scripts or keeping the index service warm for the `lokii` CLI without showing the search window, pass `--background` (`-n` keeps repeated invocations silent when Lokii is already running):

```bash
open -g -n -a Lokii --args --background
```

`launchd` LaunchAgents can invoke `/Applications/Lokii.app/Contents/MacOS/Lokii --background` directly. Avoid enabling both Launch at Login and a custom login script simultaneously.

## Why Lokii?

macOS comes with powerful system search tools, yet developers and power users consistently miss the simplicity and raw speed of Windows tools like voidtools Everything. Lokii was built to fill that gap.

### Lokii vs. Spotlight

- **Instant Filename Indexing**: Spotlight is designed for comprehensive metadata, email, and deep content indexing. In contrast, Lokii focuses exclusively on blazing-fast file and folder name indexing, avoiding heavy background disk thrashing and indexing delays.
- **Deep Directory, External & NAS Visibility**: Spotlight frequently excludes or delays indexing hidden directories, nested developer folders (`node_modules`, `target`, `.git`, `.venv`), external drives, and network shares. Lokii tracks local and network volumes via FSEvents and indexes external/network drives in dedicated shards with per-volume manual refresh and offline search support.
- **Developer Query Modes, CJK & Disk Cleanup**: Lokii natively supports wildcards, inline `/regex/`, path scopes (`in:`), `size:` and `mtime:` global Top-K sorting for finding large stale files, plus mixed Chinese Pinyin and bidirectional Simplified/Traditional CJK matching.

### Lokii vs. Raycast & Alfred

- **Dedicated High-Performance Architecture**: While Raycast and Alfred are versatile productivity launchers, their file search commands rely under the hood on macOS's built-in Spotlight metadata service. When Spotlight has not indexed a file or is struggling with load, launcher file search inherits the exact same delay.
- **Dual-Mode Ergonomics & Ultra-Lightweight Footprint**: Lokii's Rust v7 mmap index core holds 4M entries in ~6 MB idle mmap RSS so the index itself adds almost no heap overhead, keeping the full macOS app lightweight (typically tens to ~100 MB even across millions of files). Use the **Liquid Glass Floating Search Bar** for quick launch-and-dismiss lookups, or press `⌘⇧M` to expand into the **Standard Window** for directory tree filtering and Storage Toolbox cleanup.

## Privacy

Lokii runs 100% locally on your Mac. There are no user accounts, no telemetry, no tracking, and zero outbound network connections. Your filenames, directory structures, and search queries never leave your device.

## Build from Source

### Prerequisites

- macOS 13.0+
- Rust stable (2021 edition)
- Xcode 15+ (Swift 5.9+)

### Compiling and Running

```bash
# 1. Clone the repository
git clone https://github.com/huangy7/lokii.git
cd lokii

# 2. Build the app (generates UniFFI bindings & compiles Swift app)
make

# 3. Launch debug app
open output/Lokii.app
```

### Packaging DMG

To create a distributable `.app` and `.dmg`:

```bash
# Build for Apple Silicon (arm64)
make package ARCH=arm64

# Build for Intel (x86_64)
make package ARCH=x86_64
```

Output disk images will be generated in `output/Lokii-<arch>.dmg`.

## Community

- **GitHub Discussions**: [Ask questions, share workflows, and discuss ideas](https://github.com/huangy7/lokii/discussions)
- **Issue Tracker**: [Report bugs or submit feature requests](https://github.com/huangy7/lokii/issues)

## Contributing

Contributions, bug reports, and suggestions are welcome! Please check out [CONTRIBUTING.md](CONTRIBUTING.md) for details on setting up your local development environment and submitting pull requests.

## Contributors

<p align="center">
  <a href="https://github.com/huangy7/lokii/graphs/contributors">
    <img src="https://contrib.rocks/image?repo=huangy7/lokii&max=100" alt="Contributors" />
  </a>
</p>

## License

Released under the [MIT](LICENSE) License.

---

<p align="center">
  Developed and maintained by <a href="https://github.com/huangy7">huangy7</a>
</p>
