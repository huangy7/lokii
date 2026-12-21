#!/usr/bin/env bash
set -euo pipefail

bundle="${1:?应用路径不能为空}"
architecture="${2:?架构不能为空}"
case "$architecture" in arm64|x86_64) ;; *) exit 1 ;; esac
plist="$bundle/Contents/Info.plist"
read_plist() { /usr/libexec/PlistBuddy -c "Print :$1" "$plist"; }
public_key="$(read_plist SUPublicEDKey)"
[[ $(printf '%s' "$public_key" | base64 --decode | wc -c | tr -d ' ') == 32 ]]
[[ $(read_plist SUFeedURL) == "https://huangy7.github.io/lokii/updates/$architecture.xml" ]]
[[ $(read_plist SUAllowsAutomaticUpdates) == false ]]
[[ $(read_plist SUAutomaticallyUpdate) == false ]]
[[ $(read_plist SUEnableAutomaticChecks) == true ]]
[[ $(read_plist SUVerifyUpdateBeforeExtraction) == true ]]
[[ $(read_plist SUUpdateCheckInterval) == 86400 ]]
[[ $(read_plist LSMinimumSystemVersion) == 13.0 ]]
[[ -n "$(read_plist NSAppleEventsUsageDescription)" ]]
[[ -n "$(read_plist NSDesktopFolderUsageDescription)" ]]
[[ -n "$(read_plist NSDocumentsFolderUsageDescription)" ]]
[[ -n "$(read_plist NSDownloadsFolderUsageDescription)" ]]
entitlements_xml="$(codesign -d --entitlements - --xml "$bundle" 2>/dev/null || true)"
apple_events_entitlement="$(plutil -extract 'com\.apple\.security\.automation\.apple-events' raw -o - - <<<"$entitlements_xml" 2>/dev/null || true)"
if [[ "$apple_events_entitlement" != true ]]; then
    printf '[FAIL] 缺少 com.apple.security.automation.apple-events entitlement\n' >&2
    exit 1
fi
framework="$bundle/Contents/Frameworks/Sparkle.framework"
[[ -L "$framework/Versions/Current" ]]
[[ -x "$framework/Sparkle" ]]
[[ -x "$framework/Versions/Current/Autoupdate" ]]
[[ -x "$framework/Versions/Current/Updater.app/Contents/MacOS/Updater" ]]
lipo "$bundle/Contents/MacOS/Lokii" -verify_arch "$architecture"
lipo "$framework/Sparkle" -verify_arch "$architecture"
lipo "$bundle/Contents/Helpers/lokii" -verify_arch "$architecture"
otool -L "$bundle/Contents/MacOS/Lokii" | grep -q '@rpath/Sparkle.framework/'
otool -l "$bundle/Contents/MacOS/Lokii" | grep -q '@executable_path/../Frameworks'

# 验证 Mach-O 头 LC_BUILD_VERSION sdk 未被 ld-prime 降级为 minos (13.0)
macho_sdk="$(otool -l "$bundle/Contents/MacOS/Lokii" | awk '/cmd LC_BUILD_VERSION/{flag=1} flag && /sdk/{print $2; exit}')"
macho_sdk_major="${macho_sdk%%.*}"
if [[ -z "$macho_sdk_major" || "$macho_sdk_major" -lt 14 ]]; then
    printf '[FAIL] Mach-O LC_BUILD_VERSION sdk (%s) 低于 14.0，存在 Ventura 降级风险！\n' "$macho_sdk" >&2
    exit 1
fi

# 验证主程序签名 Designated Requirement 不依赖易变的 cdhash，确保 TCC 完全磁盘访问权限在跨版本更新后持久留存
dr_output="$(codesign -d -r- "$bundle" 2>&1)"
if printf '%s' "$dr_output" | grep -q '# designated => cdhash'; then
    printf '[FAIL] 主程序 Designated Requirement 仍回退至易变的 cdhash，会导致跨版本升级丢失完全磁盘访问权限！\n' >&2
    printf '       实际 DR: %s\n' "$dr_output" >&2
    exit 1
fi

codesign --verify --deep --strict "$bundle"
printf '更新包结构与签名检查通过：%s\n' "$architecture"
