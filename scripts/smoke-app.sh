#!/usr/bin/env bash
set -euo pipefail

# 校验构建产出的 Lokii.app 完整性、版本号一致性、代码签名以及内置 CLI 可执行性。
bundle="${1:?用法: ./scripts/smoke-app.sh <Lokii.app 路径> <arm64|x86_64>}"
architecture="${2:?用法: ./scripts/smoke-app.sh <Lokii.app 路径> <arm64|x86_64>}"
case "$architecture" in
    arm64|x86_64) ;;
    *)
        printf '[FAIL] 不支持的架构: %s（仅支持 arm64 或 x86_64）\n' "$architecture" >&2
        exit 1
        ;;
esac

repo_root="$(cd "$(dirname "$0")/.." && pwd)"

# 1. 复用现有签名、架构、entitlements 与 Sparkle 框架完整性检查
bash "$repo_root/scripts/verify-update-bundle.sh" "$bundle" "$architecture"

# 2. 检查关键图标资源束存在且非空
for rel in "Contents/Resources/Assets.car" "Contents/Resources/Lokii.icns"; do
    if [[ ! -s "$bundle/$rel" ]]; then
        printf '[FAIL] 缺少或为空的关键资源文件: %s\n' "$bundle/$rel" >&2
        exit 1
    fi
done

# 3. 校验 Info.plist 版本号与 lokii-core/Cargo.toml 保持一致
cargo_version="$(grep -m1 '^version = ' "$repo_root/lokii-core/Cargo.toml" | cut -d '"' -f2)"
plist_version="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$bundle/Contents/Info.plist")"
if [[ "$plist_version" != "$cargo_version" ]]; then
    printf '[FAIL] 版本号不一致：Info.plist=%s, Cargo.toml=%s\n' "$plist_version" "$cargo_version" >&2
    exit 1
fi

# 4. 校验内置 CLI 二进制可正常启动并输出用法
host_arch="$(uname -m)"
cli_bin="$bundle/Contents/Helpers/lokii"
if [[ "$architecture" == "$host_arch" ]]; then
    cli_help="$("$cli_bin" --help 2>&1 || true)"
else
    cli_help="$(arch -"$architecture" "$cli_bin" --help 2>&1 || true)"
fi
if ! printf '%s\n' "$cli_help" | grep -q '^usage:' \
    || ! printf '%s\n' "$cli_help" | grep -q 'lokii search' \
    || ! printf '%s\n' "$cli_help" | grep -q 'lokii open'; then
    printf '[FAIL] 内置 CLI --help 输出异常:\n%s\n' "$cli_help" >&2
    exit 1
fi

printf 'App 产物冒烟检查通过：%s (%s, v%s)\n' "$bundle" "$architecture" "$plist_version"
