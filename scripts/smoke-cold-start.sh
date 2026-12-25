#!/usr/bin/env bash
set -euo pipefail

APP_PATH="${1:-output/Lokii.app}"
APP_BIN="${APP_PATH}/Contents/MacOS/Lokii"
CLI_BIN="${APP_PATH}/Contents/Helpers/lokii"

if [[ ! -x "${APP_BIN}" ]]; then
    echo "错误: 找不到可执行主程序 ${APP_BIN}" >&2
    exit 1
fi
if [[ ! -x "${CLI_BIN}" ]]; then
    echo "错误: 找不到内置 CLI ${CLI_BIN}" >&2
    exit 1
fi

TMP_ROOT="$(mktemp -d "${TMPDIR:-/tmp}/lokii-cold-smoke.XXXXXX")"
CFG_DIR="${TMP_ROOT}/cfg"
DATA_DIR="${TMP_ROOT}/data"
SOCK_PATH="${CFG_DIR}/query.sock"
OUT_LOG="${TMP_ROOT}/stdout.log"
ERR_LOG="${TMP_ROOT}/stderr.log"
APP_PID=""

cleanup() {
    if [[ -n "${APP_PID}" ]] && kill -0 "${APP_PID}" 2>/dev/null; then
        kill -TERM "${APP_PID}" 2>/dev/null || true
        for _ in $(seq 1 20); do
            if ! kill -0 "${APP_PID}" 2>/dev/null; then
                break
            fi
            sleep 0.1
        done
        if kill -0 "${APP_PID}" 2>/dev/null; then
            kill -KILL "${APP_PID}" 2>/dev/null || true
        fi
        wait "${APP_PID}" 2>/dev/null || true
    fi
    rm -rf "${TMP_ROOT}"
}
trap cleanup EXIT

mkdir -p "${CFG_DIR}" "${DATA_DIR}"
printf 'lokii cold start smoke probe\n' > "${DATA_DIR}/lokii_cold_start_probe.txt"

cat > "${CFG_DIR}/config.toml" <<EOF
[general]
language = "zh-Hans"
dock_icon_mode = "never"
show_menu_bar_icon = false
hide_results_when_empty = true

[index]
index_paths = ["${DATA_DIR}"]
index_apps = false
include_hidden = false
exclude_sensitive = true
exclude = []
exclude_globs = []
exclude_paths = []
EOF

LOKII_CONFIG_DIR="${CFG_DIR}" "${APP_BIN}" >"${OUT_LOG}" 2>"${ERR_LOG}" &
APP_PID=$!

# 等待 query.sock 就绪且可响应隔离目录检索（最多 15 秒）
PROBE_OK=0
for _ in $(seq 1 75); do
    if ! kill -0 "${APP_PID}" 2>/dev/null; then
        echo "错误: Lokii 进程在就绪前退出 (pid=${APP_PID})" >&2
        cat "${OUT_LOG}" "${ERR_LOG}" >&2 || true
        exit 1
    fi
    if [[ -S "${SOCK_PATH}" ]]; then
        QUERY_OUT="$(LOKII_CONFIG_DIR="${CFG_DIR}" "${CLI_BIN}" search --json lokii_cold_start_probe 2>/dev/null || true)"
        if echo "${QUERY_OUT}" | grep -q "lokii_cold_start_probe.txt"; then
            PROBE_OK=1
            break
        fi
    fi
    sleep 0.2
done

if [[ "${PROBE_OK}" -ne 1 ]]; then
    echo "错误: 等待 15s 后仍未通过 query.sock 命中探针文件" >&2
    cat "${OUT_LOG}" "${ERR_LOG}" >&2 || true
    exit 1
fi

# 确认就绪后继续稳定存活 5 秒，无崩溃退出
sleep 5
if ! kill -0 "${APP_PID}" 2>/dev/null; then
    echo "错误: Lokii 在探针命中后的 5s 存活观察期内退出" >&2
    cat "${OUT_LOG}" "${ERR_LOG}" >&2 || true
    exit 1
fi

echo "冷启动隔离存活冒烟通过: ${APP_PATH} (pid=${APP_PID}, sock=${SOCK_PATH})"
