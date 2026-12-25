#!/usr/bin/env bash
set -euo pipefail

# Lokii 外置盘 / 群晖 NAS 模拟环境管理脚本
# 所有模拟资产与沙盒配置均隔离在 /tmp/lokii-vol-sim，不触碰真实 ~/.config/lokii。

SIM_ROOT="/tmp/lokii-vol-sim"
SIM_CONFIG_DIR="${SIM_ROOT}/config"
SSD_NAME="LokiiMockSSD"
SSD_IMAGE="${SIM_ROOT}/${SSD_NAME}.sparsebundle"
SSD_MOUNT="/Volumes/${SSD_NAME}"
USB_NAME="LokiiUSB"
USB_IMAGE="${SIM_ROOT}/${USB_NAME}.sparsebundle"
USB_MOUNT="/Volumes/${USB_NAME}"
NAS_NAME="SynologyNAS"
NAS_ROOT_DIR="${SIM_ROOT}/nas_root"
NAS_SHARE_DIR="${NAS_ROOT_DIR}/${NAS_NAME}"
NAS_MOUNT="/Volumes/${NAS_NAME}"
NAS_PORT_FILE="${SIM_ROOT}/webdav.port"
NAS_PID_FILE="${SIM_ROOT}/webdav.pid"
NAS_LOG_FILE="${SIM_ROOT}/webdav.log"
NAS_MODE_FILE="${SIM_ROOT}/webdav_mode.json"
NAS_SERVER_SCRIPT="${SIM_ROOT}/webdav_server.py"
DEFAULT_APP="output/Lokii.app"

usage() {
    cat <<EOF
用法: $0 <命令> [参数]

命令:
  up                                创建并挂载全部模拟卷 (${SSD_MOUNT} / ${USB_MOUNT} / ${NAS_MOUNT})
  offline [ssd|usb|nas|all]         卸载指定模拟卷（默认 all）以验证离线状态
  online  [ssd|usb|nas|all]         重新挂载指定模拟卷（默认 all）以验证恢复在线
  nas-mode normal                   正常无密码秒连（若服务已停，沿用原端口自动拉起）
  nas-mode slow [seconds]           慢连接模式（默认 4 秒延迟，如 slow 15 可测 10 秒超时）
  nas-mode auth [user] [pass]       Basic 密码认证模式（默认 admin / lokii123，测原生登录窗）
  nas-mode stop                     仅停止 WebDAV 服务进程（保留端口，模拟 NAS 关机/断网）
  status                            查看模拟卷挂载状态与 WebDAV 服务状态
  launch [app_path]                 使用隔离配置 LOKII_CONFIG_DIR 启动 Lokii（默认 ${DEFAULT_APP}）
  down                              卸载全部模拟卷、停止 WebDAV 服务并清理 ${SIM_ROOT}
EOF
}

is_mounted() {
    local target="$1"
    mount | grep -Fq " on ${target} ("
}

pick_free_port() {
    python3 - <<'PY'
import socket
with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
    s.bind(("127.0.0.1", 0))
    print(s.getsockname()[1])
PY
}

write_webdav_server() {
    mkdir -p "${SIM_ROOT}"
    cat > "${NAS_SERVER_SCRIPT}" <<'PY'
#!/usr/bin/env python3
"""轻量只读 WebDAV 服务（纯标准库），供本地挂载模拟群晖 NAS 网络卷。"""

import base64
import email.utils
import http.server
import json
import mimetypes
import os
import posixpath
import sys
import threading
import time
import urllib.parse
import xml.etree.ElementTree as ET
from xml.sax.saxutils import escape

ROOT_DIR = ""
MODE_FILE = ""
SLOW_LOCK = threading.Lock()
LAST_SLOW_HANDSHAKE = 0.0
LAST_MODE_MTIME = 0.0


def load_mode():
    if not MODE_FILE or not os.path.exists(MODE_FILE):
        return {"mode": "normal"}
    try:
        with open(MODE_FILE, "r", encoding="utf-8") as f:
            data = json.load(f)
            if isinstance(data, dict):
                return data
    except (OSError, ValueError):
        pass
    return {"mode": "normal"}


def format_http_date(ts: float) -> str:
    return email.utils.formatdate(ts, usegmt=True)


def make_href(rel_path: str, is_dir: bool) -> str:
    if not rel_path or rel_path == ".":
        return "/"
    parts = [urllib.parse.quote(p, safe="") for p in rel_path.split("/") if p]
    href = "/" + "/".join(parts)
    if is_dir and not href.endswith("/"):
        href += "/"
    return href


def propfind_response_xml(href: str, full_path: str) -> str:
    st = os.stat(full_path)
    is_dir = os.path.isdir(full_path)
    name = os.path.basename(full_path.rstrip("/")) if href != "/" else "SynologyNAS"
    modified = format_http_date(st.st_mtime)
    etag = f'"{int(st.st_mtime)}-{st.st_size}"'
    res_type = "<D:collection/>" if is_dir else ""
    extra = ""
    if not is_dir:
        ctype = mimetypes.guess_type(name)[0] or "application/octet-stream"
        extra = (
            f"<D:getcontentlength>{st.st_size}</D:getcontentlength>"
            f"<D:getcontenttype>{escape(ctype)}</D:getcontenttype>"
        )
    return (
        "<D:response>"
        f"<D:href>{escape(href)}</D:href>"
        "<D:propstat>"
        "<D:prop>"
        f"<D:displayname>{escape(name)}</D:displayname>"
        f"<D:resourcetype>{res_type}</D:resourcetype>"
        f"<D:getlastmodified>{escape(modified)}</D:getlastmodified>"
        f"<D:getetag>{escape(etag)}</D:getetag>"
        f"{extra}"
        "</D:prop>"
        "<D:status>HTTP/1.1 200 OK</D:status>"
        "</D:propstat>"
        "</D:response>"
    )


class ReadOnlyWebDAVHandler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt, *args):
        sys.stderr.write("[webdav] " + (fmt % args) + "\n")
        sys.stderr.flush()

    def _resolve_path(self):
        parsed = urllib.parse.urlsplit(self.path)
        decoded = urllib.parse.unquote(parsed.path)
        normalized = posixpath.normpath(decoded)
        if not normalized.startswith("/"):
            normalized = "/" + normalized
        rel = normalized.lstrip("/")
        full = os.path.realpath(os.path.join(ROOT_DIR, rel))
        root_real = os.path.realpath(ROOT_DIR)
        if full != root_real and not full.startswith(root_real + os.sep):
            return None, None
        return rel, full

    def _read_request_body(self):
        te = (self.headers.get("Transfer-Encoding") or "").lower()
        if "chunked" in te:
            chunks = []
            while True:
                line = self.rfile.readline()
                if not line:
                    break
                size_str = line.split(b";", 1)[0].strip()
                if not size_str:
                    break
                size = int(size_str, 16)
                if size == 0:
                    while True:
                        trailer = self.rfile.readline()
                        if trailer in (b"\r\n", b"\n", b""):
                            break
                    break
                chunks.append(self.rfile.read(size))
                self.rfile.read(2)  # trailing CRLF
            return b"".join(chunks)
        content_len = int(self.headers.get("Content-Length") or "0")
        return self.rfile.read(content_len) if content_len > 0 else b""

    def _send_empty(self, code: int, headers=None):
        self.send_response(code)
        if headers:
            for k, v in headers.items():
                self.send_header(k, v)
        self.send_header("Content-Length", "0")
        self.end_headers()

    def _apply_mode_gate(self) -> bool:
        """按 webdav_mode.json 动态模拟慢连接延迟与 HTTP Basic 鉴权。返回 False 表示已发送响应。"""
        cfg = load_mode()
        mode = cfg.get("mode", "normal")
        if mode == "slow":
            delay = float(cfg.get("delay", 4.0))
            if delay > 0 and self.command == "OPTIONS":
                should_delay = False
                global LAST_SLOW_HANDSHAKE, LAST_MODE_MTIME
                try:
                    mode_mtime = os.path.getmtime(MODE_FILE) if MODE_FILE else 0.0
                except OSError:
                    mode_mtime = 0.0
                with SLOW_LOCK:
                    now = time.monotonic()
                    if mode_mtime != LAST_MODE_MTIME:
                        LAST_MODE_MTIME = mode_mtime
                        LAST_SLOW_HANDSHAKE = 0.0
                    # 单次 WebDAV 挂载会连发多条 OPTIONS/PROPFIND；仅对握手首包注入一次延迟，
                    # 确保 `slow N` 的真实挂载耗时贴近 N 秒而非成倍叠加。
                    if now - LAST_SLOW_HANDSHAKE >= delay + 2.0:
                        LAST_SLOW_HANDSHAKE = now
                        should_delay = True
                if should_delay:
                    time.sleep(delay)
            return True
        if mode == "auth":
            expected_user = str(cfg.get("user", "admin"))
            expected_pass = str(cfg.get("password", "lokii123"))
            auth_header = self.headers.get("Authorization") or ""
            authorized = False
            if auth_header.startswith("Basic "):
                try:
                    raw = base64.b64decode(auth_header[6:].strip()).decode("utf-8")
                    if ":" in raw:
                        user, password = raw.split(":", 1)
                        authorized = (user == expected_user and password == expected_pass)
                except (ValueError, UnicodeDecodeError):
                    authorized = False
            if not authorized:
                self._read_request_body()
                self._send_empty(
                    401,
                    {
                        "WWW-Authenticate": 'Basic realm="SynologyNAS"',
                        "DAV": "1, 2",
                    },
                )
                return False
        return True

    def do_OPTIONS(self):
        if not self._apply_mode_gate():
            return
        self._read_request_body()
        self._send_empty(
            200,
            {
                "DAV": "1, 2",
                "MS-Author-Via": "DAV",
                "Allow": "OPTIONS, GET, HEAD, PROPFIND",
                "Accept-Ranges": "bytes",
            },
        )

    def do_PROPFIND(self):
        if not self._apply_mode_gate():
            return
        body_in = self._read_request_body()
        rel, full = self._resolve_path()
        if full is None or not os.path.exists(full):
            self._send_empty(404)
            return

        if body_in:
            try:
                ET.fromstring(body_in)
            except ET.ParseError:
                pass

        depth = (self.headers.get("Depth") or "1").strip().lower()
        is_dir = os.path.isdir(full)
        responses = [propfind_response_xml(make_href(rel, is_dir), full)]

        if is_dir and depth != "0":
            try:
                entries = sorted(os.listdir(full))
            except OSError:
                entries = []
            for entry in entries:
                child_full = os.path.join(full, entry)
                child_rel = f"{rel}/{entry}" if rel else entry
                if os.path.exists(child_full):
                    responses.append(
                        propfind_response_xml(
                            make_href(child_rel, os.path.isdir(child_full)),
                            child_full,
                        )
                    )

        payload = (
            '<?xml version="1.0" encoding="utf-8"?>'
            '<D:multistatus xmlns:D="DAV:">'
            + "".join(responses)
            + "</D:multistatus>"
        ).encode("utf-8")

        self.send_response(207, "Multi-Status")
        self.send_header("Content-Type", 'application/xml; charset="utf-8"')
        self.send_header("DAV", "1, 2")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    def _serve_file(self, send_body: bool):
        if not self._apply_mode_gate():
            return
        rel, full = self._resolve_path()
        if full is None or not os.path.exists(full):
            self._send_empty(404)
            return
        if os.path.isdir(full):
            self._send_empty(200, {"Content-Type": "text/plain; charset=utf-8"})
            return
        st = os.stat(full)
        ctype = mimetypes.guess_type(full)[0] or "application/octet-stream"
        self.send_response(200)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(st.st_size))
        self.send_header("Last-Modified", format_http_date(st.st_mtime))
        self.send_header("ETag", f'"{int(st.st_mtime)}-{st.st_size}"')
        self.send_header("Accept-Ranges", "bytes")
        self.end_headers()
        if send_body:
            with open(full, "rb") as f:
                while True:
                    chunk = f.read(65536)
                    if not chunk:
                        break
                    self.wfile.write(chunk)

    def do_HEAD(self):
        self._serve_file(send_body=False)

    def do_GET(self):
        self._serve_file(send_body=True)


class ThreadingWebDAVServer(http.server.ThreadingHTTPServer):
    allow_reuse_address = True


def main():
    global ROOT_DIR, MODE_FILE
    port = int(sys.argv[1])
    ROOT_DIR = sys.argv[2]
    MODE_FILE = sys.argv[3] if len(sys.argv) > 3 else ""
    server = ThreadingWebDAVServer(("127.0.0.1", port), ReadOnlyWebDAVHandler)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
PY
    chmod +x "${NAS_SERVER_SCRIPT}"
}

populate_nas_fixtures() {
    mkdir -p "${NAS_SHARE_DIR}/Backup/2025" \
             "${NAS_SHARE_DIR}/SynologyPhotos/2026" \
             "${NAS_SHARE_DIR}/SharedDocs"
    printf 'mock synology financial report 2025\n' > "${NAS_SHARE_DIR}/Backup/2025/财务报表.xlsx"
    printf 'mock synology travel photo\n' > "${NAS_SHARE_DIR}/SynologyPhotos/2026/旅行.jpg"
    printf 'mock synology contract template\n' > "${NAS_SHARE_DIR}/SharedDocs/合同模板.pdf"
}

populate_ssd_fixtures() {
    mkdir -p "${SSD_MOUNT}/Backup/2025" \
             "${SSD_MOUNT}/Projects/Design" \
             "${SSD_MOUNT}/Media"
    printf 'mock ssd financial report 2025\n' > "${SSD_MOUNT}/Backup/2025/财务报表.xlsx"
    printf '<svg xmlns="http://www.w3.org/2000/svg"></svg>\n' > "${SSD_MOUNT}/Projects/Design/logo.svg"
    printf 'mock 4k video payload\n' > "${SSD_MOUNT}/Media/demo_4k.mov"
    printf '# LokiiMockSSD\n' > "${SSD_MOUNT}/README.md"
}

populate_usb_fixtures() {
    mkdir -p "${USB_MOUNT}/Backup/2025" \
             "${USB_MOUNT}/CameraRAW" \
             "${USB_MOUNT}/Firmware"
    printf 'mock usb financial report 2025\n' > "${USB_MOUNT}/Backup/2025/财务报表.xlsx"
    printf 'mock raw image payload\n' > "${USB_MOUNT}/CameraRAW/IMG_2026_001.dng"
    printf 'mock firmware binary\n' > "${USB_MOUNT}/Firmware/camera_update_v3.bin"
    printf '# LokiiUSB (no event journal)\n' > "${USB_MOUNT}/README.md"
}

is_webdav_running() {
    [[ -f "${NAS_PID_FILE}" ]] || return 1
    local pid
    pid="$(cat "${NAS_PID_FILE}" 2>/dev/null || true)"
    [[ -n "${pid}" ]] && kill -0 "${pid}" 2>/dev/null
}

start_webdav() {
    local prev_hash=""
    if [[ -f "${NAS_SERVER_SCRIPT}" ]]; then
        prev_hash="$(cksum "${NAS_SERVER_SCRIPT}" | awk '{print $1":"$2}')"
    fi
    write_webdav_server
    local new_hash
    new_hash="$(cksum "${NAS_SERVER_SCRIPT}" | awk '{print $1":"$2}')"
    populate_nas_fixtures
    if [[ ! -f "${NAS_MODE_FILE}" ]]; then
        printf '{"mode":"normal"}\n' > "${NAS_MODE_FILE}"
    fi
    # 若服务端脚本内容变更（例如更新了模拟逻辑），保留原端口自动重启以保证已持久化 mount_url 不变
    if is_webdav_running && [[ "${prev_hash}" != "${new_hash}" ]]; then
        stop_webdav
    fi
    if is_webdav_running && [[ -f "${NAS_PORT_FILE}" ]]; then
        return 0
    fi
    local port
    if [[ -f "${NAS_PORT_FILE}" ]]; then
        port="$(cat "${NAS_PORT_FILE}")"
    else
        port="$(pick_free_port)"
        echo "${port}" > "${NAS_PORT_FILE}"
    fi
    nohup python3 "${NAS_SERVER_SCRIPT}" "${port}" "${NAS_ROOT_DIR}" "${NAS_MODE_FILE}" >"${NAS_LOG_FILE}" 2>&1 &
    echo $! > "${NAS_PID_FILE}"

    for _ in $(seq 1 30); do
        if ! is_webdav_running; then
            echo "错误: WebDAV 服务进程已退出（可能端口 ${port} 被占用），请查看 ${NAS_LOG_FILE}" >&2
            exit 1
        fi
        if python3 -c "import socket; s=socket.create_connection(('127.0.0.1', ${port}), 0.2); s.close()" 2>/dev/null; then
            return 0
        fi
        sleep 0.1
    done
    echo "错误: WebDAV 服务启动超时，请查看 ${NAS_LOG_FILE}" >&2
    exit 1
}

write_mode_json() {
    local mode="$1"
    shift || true
    mkdir -p "${SIM_ROOT}"
    python3 - "${NAS_MODE_FILE}" "${mode}" "$@" <<'PY'
import json, sys
path, mode = sys.argv[1], sys.argv[2]
payload = {"mode": mode}
if mode == "slow":
    payload["delay"] = float(sys.argv[3]) if len(sys.argv) > 3 else 4.0
elif mode == "auth":
    payload["user"] = sys.argv[3] if len(sys.argv) > 3 else "admin"
    payload["password"] = sys.argv[4] if len(sys.argv) > 4 else "lokii123"
with open(path, "w", encoding="utf-8") as f:
    json.dump(payload, f)
    f.write("\n")
PY
}

cmd_nas_mode() {
    local mode="${1:-}"
    case "${mode}" in
        normal)
            write_mode_json normal
            start_webdav
            echo "NAS 模式已切换: normal (无密码秒连, port=$(cat "${NAS_PORT_FILE}"))"
            ;;
        slow)
            local delay="${2:-4}"
            write_mode_json slow "${delay}"
            start_webdav
            echo "NAS 模式已切换: slow (每次请求延迟 ${delay}s, port=$(cat "${NAS_PORT_FILE}"))"
            ;;
        auth)
            local user="${2:-admin}"
            local pass="${3:-lokii123}"
            write_mode_json auth "${user}" "${pass}"
            start_webdav
            echo "NAS 模式已切换: auth (账号=${user}, 密码=${pass}, port=$(cat "${NAS_PORT_FILE}"))"
            ;;
        stop)
            stop_webdav
            echo "NAS 服务已停止（保留原端口 $(cat "${NAS_PORT_FILE}" 2>/dev/null || echo unknown)，模拟断网/关机）"
            ;;
        *)
            usage
            exit 1
            ;;
    esac
}

stop_webdav() {
    if [[ -f "${NAS_PID_FILE}" ]]; then
        local pid
        pid="$(cat "${NAS_PID_FILE}" 2>/dev/null || true)"
        if [[ -n "${pid}" ]] && kill -0 "${pid}" 2>/dev/null; then
            kill "${pid}" 2>/dev/null || true
            for _ in $(seq 1 20); do
                kill -0 "${pid}" 2>/dev/null || break
                sleep 0.1
            done
        fi
        rm -f "${NAS_PID_FILE}"
    fi
}

mount_ssd() {
    mkdir -p "${SIM_ROOT}"
    if [[ ! -d "${SSD_IMAGE}" ]]; then
        echo "创建模拟外置盘 ${SSD_IMAGE} ..."
        hdiutil create -quiet -type SPARSEBUNDLE -fs APFS -size 64m -volname "${SSD_NAME}" "${SSD_IMAGE}"
    fi
    if ! is_mounted "${SSD_MOUNT}"; then
        hdiutil attach -quiet "${SSD_IMAGE}"
    fi
    if [[ ! -f "${SSD_MOUNT}/README.md" ]]; then
        populate_ssd_fixtures
    fi
    echo "模拟外置盘已在线: ${SSD_MOUNT}"
}

unmount_ssd() {
    if is_mounted "${SSD_MOUNT}"; then
        hdiutil detach -quiet "${SSD_MOUNT}" || hdiutil detach -force -quiet "${SSD_MOUNT}"
        echo "模拟外置盘已离线: ${SSD_MOUNT}"
    else
        echo "模拟外置盘本就处于离线状态: ${SSD_MOUNT}"
    fi
}

mount_usb() {
    mkdir -p "${SIM_ROOT}"
    if [[ ! -d "${USB_IMAGE}" ]]; then
        echo "创建模拟无事件日志外置盘 ${USB_IMAGE} ..."
        hdiutil create -quiet -type SPARSEBUNDLE -fs APFS -size 64m -volname "${USB_NAME}" "${USB_IMAGE}"
    fi
    if ! is_mounted "${USB_MOUNT}"; then
        # -nobrowse 会阻止 fseventsd 为该卷记录事件日志，用于验证无事件日志外置盘降级为手动/定时重扫
        hdiutil attach -quiet -nobrowse "${USB_IMAGE}"
    fi
    if [[ ! -f "${USB_MOUNT}/README.md" ]]; then
        populate_usb_fixtures
    fi
    echo "模拟无事件日志外置盘已在线: ${USB_MOUNT}"
}

unmount_usb() {
    if is_mounted "${USB_MOUNT}"; then
        hdiutil detach -quiet "${USB_MOUNT}" || hdiutil detach -force -quiet "${USB_MOUNT}"
        echo "模拟无事件日志外置盘已离线: ${USB_MOUNT}"
    else
        echo "模拟无事件日志外置盘本就处于离线状态: ${USB_MOUNT}"
    fi
}

mount_nas() {
    start_webdav
    local port
    port="$(cat "${NAS_PORT_FILE}")"
    if is_mounted "${NAS_MOUNT}"; then
        echo "模拟群晖 NAS 已在线: ${NAS_MOUNT}"
        return 0
    fi

    # 优先使用 mount_webdav 直挂（若 /Volumes 允许创建目录）；否则回退至 NetFS mount volume 由系统自动创建挂载点
    if mkdir -p "${NAS_MOUNT}" 2>/dev/null; then
        if mount_webdav -S -o rdonly "http://127.0.0.1:${port}/${NAS_NAME}" "${NAS_MOUNT}" 2>/dev/null \
           || mount_webdav -S "http://127.0.0.1:${port}/${NAS_NAME}" "${NAS_MOUNT}"; then
            echo "模拟群晖 NAS 已在线: ${NAS_MOUNT} (port=${port})"
            return 0
        fi
    fi

    local url="http://127.0.0.1:${port}/${NAS_NAME}"
    osascript -e "mount volume \"${url}\"" >/dev/null
    for _ in $(seq 1 40); do
        if is_mounted "${NAS_MOUNT}"; then
            echo "模拟群晖 NAS 已在线: ${NAS_MOUNT} (port=${port})"
            return 0
        fi
        sleep 0.2
    done
    echo "错误: 未能在 ${NAS_MOUNT} 看到挂载的 WebDAV 卷，请检查 ${NAS_LOG_FILE}" >&2
    mount | grep -i webdav || true
    exit 1
}

unmount_nas() {
    local matched
    matched="$(mount | awk -v name="${NAS_NAME}" '$0 ~ "on /Volumes/" name "(-[0-9]+)? " {print $3}' | head -n 1 || true)"
    if [[ -n "${matched}" ]]; then
        umount "${matched}" 2>/dev/null || diskutil unmount force "${matched}" >/dev/null 2>&1 || umount -f "${matched}"
        echo "模拟群晖 NAS 已离线: ${matched}"
    elif is_mounted "${NAS_MOUNT}"; then
        umount "${NAS_MOUNT}" 2>/dev/null || diskutil unmount force "${NAS_MOUNT}" >/dev/null 2>&1 || umount -f "${NAS_MOUNT}"
        echo "模拟群晖 NAS 已离线: ${NAS_MOUNT}"
    else
        echo "模拟群晖 NAS 本就处于离线状态: ${NAS_MOUNT}"
    fi
}

print_status() {
    echo "=== Lokii 模拟卷状态 ==="
    if is_mounted "${SSD_MOUNT}"; then
        echo "SSD (${SSD_MOUNT}): 在线"
    else
        echo "SSD (${SSD_MOUNT}): 离线"
    fi
    if is_mounted "${USB_MOUNT}"; then
        echo "USB (${USB_MOUNT}, nobrowse 无事件日志): 在线"
    else
        echo "USB (${USB_MOUNT}, nobrowse 无事件日志): 离线"
    fi
    if is_mounted "${NAS_MOUNT}"; then
        echo "NAS (${NAS_MOUNT}): 在线"
    else
        echo "NAS (${NAS_MOUNT}): 离线"
    fi
    if is_webdav_running; then
        local mode_desc="normal"
        if [[ -f "${NAS_MODE_FILE}" ]]; then
            mode_desc="$(cat "${NAS_MODE_FILE}")"
        fi
        echo "WebDAV 服务: 运行中 (pid=$(cat "${NAS_PID_FILE}"), port=$(cat "${NAS_PORT_FILE}" 2>/dev/null || echo unknown), mode=${mode_desc})"
    else
        echo "WebDAV 服务: 未运行"
    fi
    echo "隔离配置目录: ${SIM_CONFIG_DIR}"
}

cmd_launch() {
    local app_path="${1:-${DEFAULT_APP}}"
    if [[ ! -d "${app_path}" ]]; then
        echo "错误: 找不到应用包 ${app_path}" >&2
        exit 1
    fi
    mkdir -p "${SIM_CONFIG_DIR}"
    echo "注意: Lokii 使用 ~/.config/lokii/lokii.lock 单实例锁，请先退出当前日常运行的 Lokii。"
    echo "启动隔离沙盒实例: LOKII_CONFIG_DIR=${SIM_CONFIG_DIR} ${app_path}"
    open --env "LOKII_CONFIG_DIR=${SIM_CONFIG_DIR}" "${app_path}"
}

cmd="${1:-}"
target="${2:-all}"

case "${cmd}" in
    up)
        mkdir -p "${SIM_CONFIG_DIR}"
        mount_ssd
        mount_usb
        mount_nas
        print_status
        ;;
    offline)
        case "${target}" in
            ssd) unmount_ssd ;;
            usb) unmount_usb ;;
            nas) unmount_nas ;;
            all) unmount_nas; unmount_usb; unmount_ssd ;;
            *) usage; exit 1 ;;
        esac
        ;;
    online)
        case "${target}" in
            ssd) mount_ssd ;;
            usb) mount_usb ;;
            nas) mount_nas ;;
            all) mount_ssd; mount_usb; mount_nas ;;
            *) usage; exit 1 ;;
        esac
        ;;
    nas-mode)
        shift || true
        cmd_nas_mode "$@"
        ;;
    status)
        print_status
        ;;
    launch)
        cmd_launch "${2:-${DEFAULT_APP}}"
        ;;
    down)
        unmount_nas
        unmount_usb
        unmount_ssd
        stop_webdav
        rm -rf "${SIM_ROOT}"
        echo "已清理模拟环境: ${SIM_ROOT}"
        ;;
    *)
        usage
        exit 1
        ;;
esac
