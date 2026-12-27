#!/usr/bin/env python3
"""跨平台校验 Sparkle appcast.xml 清单与更新归档包的 Ed25519 签名。"""

from __future__ import annotations

import base64
import binascii
import os
import plistlib
import re
import shutil
import subprocess
import sys
import tempfile
import xml.etree.ElementTree as ET
from pathlib import Path

SPARKLE_NS = "http://www.andymatuschak.org/xml-namespaces/sparkle"
ED25519_SPKI_PREFIX = bytes.fromhex("302a300506032b6570032100")
SWIFT_VERIFY_SNIPPET = """
import Foundation
import CryptoKit

let args = CommandLine.arguments
let archiveData = try Data(contentsOf: URL(fileURLWithPath: args[1]))
guard let sig = Data(base64Encoded: args[2]),
      let pub = Data(base64Encoded: args[3]) else {
    exit(2)
}
let key = try Curve25519.Signing.PublicKey(rawRepresentation: pub)
exit(key.isValidSignature(sig, for: archiveData) ? 0 : 1)
"""


class ValidationError(Exception):
    """更新清单或签名校验失败异常。"""


def require(condition: bool, message: str) -> None:
    """断言校验条件成立，否则抛出 ValidationError。"""
    if not condition:
        raise ValidationError(message)


def numeric_token_key(version: str) -> list[tuple[int, int, str]]:
    """将版本串拆分为数字感知排序键，匹配 Foundation .numeric 语义。"""
    tokens: list[tuple[int, int, str]] = []
    for chunk in re.findall(r"\d+|\D+", version):
        if chunk.isdigit():
            tokens.append((0, int(chunk), ""))
        else:
            tokens.append((1, 0, chunk))
    return tokens


def load_public_key(key_or_plist: str) -> bytes:
    """从 Base64 公钥字符串或 Info.plist 文件加载 32 字节 Ed25519 公钥。"""
    candidate = Path(key_or_plist)
    if candidate.is_file():
        with candidate.open("rb") as handle:
            plist_data = plistlib.load(handle)
        raw_key = plist_data.get("SUPublicEDKey")
        require(isinstance(raw_key, str) and bool(raw_key), "Missing SUPublicEDKey in Info.plist")
    elif key_or_plist.endswith(".plist"):
        raise ValidationError(f"Missing plist file: {key_or_plist}")
    else:
        raw_key = key_or_plist

    try:
        public_data = base64.b64decode(raw_key, validate=True)
    except (ValueError, binascii.Error) as exc:
        raise ValidationError("Invalid base64 public key") from exc
    require(len(public_data) == 32, "Invalid public key length")
    return public_data


def find_openssl3() -> str | None:
    """查找支持 Ed25519 `-rawin` 验签的 OpenSSL 3 / 1.1.1+ 可执行文件。"""
    candidates = [
        shutil.which("openssl"),
        "/opt/homebrew/opt/openssl@3/bin/openssl",
        "/usr/local/opt/openssl@3/bin/openssl",
    ]
    for binary in candidates:
        if not binary or not os.path.isfile(binary):
            continue
        probe = subprocess.run([binary, "version"], capture_output=True, text=True, check=False)
        if probe.returncode == 0 and probe.stdout.startswith(("OpenSSL 3.", "OpenSSL 1.1.1")):
            return binary
    return None


def verify_ed25519_signature(archive_path: Path, signature: bytes, public_data: bytes) -> None:
    """使用 cryptography、OpenSSL 3 或 macOS CryptoKit 校验归档 Ed25519 签名。"""
    try:
        from cryptography.exceptions import InvalidSignature
        from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PublicKey
    except ImportError:
        Ed25519PublicKey = None  # type: ignore[assignment]
        InvalidSignature = Exception  # type: ignore[assignment,misc]

    if Ed25519PublicKey is not None:
        key = Ed25519PublicKey.from_public_bytes(public_data)
        try:
            key.verify(signature, archive_path.read_bytes())
        except InvalidSignature as exc:
            raise ValidationError("Invalid archive signature") from exc
        return

    openssl_bin = find_openssl3()
    if openssl_bin is not None:
        spki_b64 = base64.b64encode(ED25519_SPKI_PREFIX + public_data).decode("ascii")
        pem_lines = [spki_b64[i : i + 64] for i in range(0, len(spki_b64), 64)]
        pem_body = "-----BEGIN PUBLIC KEY-----\n" + "\n".join(pem_lines) + "\n-----END PUBLIC KEY-----\n"
        with tempfile.TemporaryDirectory() as tmp_dir:
            tmp_path = Path(tmp_dir)
            pem_file = tmp_path / "pub.pem"
            sig_file = tmp_path / "archive.sig"
            pem_file.write_text(pem_body, encoding="ascii")
            sig_file.write_bytes(signature)
            res = subprocess.run(
                [
                    openssl_bin,
                    "pkeyutl",
                    "-verify",
                    "-pubin",
                    "-inkey",
                    str(pem_file),
                    "-rawin",
                    "-in",
                    str(archive_path),
                    "-sigfile",
                    str(sig_file),
                ],
                capture_output=True,
                text=True,
                check=False,
            )
            require(res.returncode == 0, "Invalid archive signature")
        return

    swift_bin = shutil.which("swift")
    if swift_bin is not None:
        res = subprocess.run(
            [
                swift_bin,
                "-",
                str(archive_path),
                base64.b64encode(signature).decode("ascii"),
                base64.b64encode(public_data).decode("ascii"),
            ],
            input=SWIFT_VERIFY_SNIPPET,
            capture_output=True,
            text=True,
            check=False,
        )
        require(res.returncode == 0, "Invalid archive signature")
        return

    raise ValidationError("No supported Ed25519 verification backend (need cryptography, OpenSSL 3+, or Swift CryptoKit)")


def validate_feed(argv: list[str]) -> str:
    """校验更新清单字段约束、防回退版本号与归档数字签名，返回架构名。"""
    require(
        len(argv) == 6,
        "Usage: verify-update-feed.py <feed> <archive> <public-key-or-plist> <version> <architecture>",
    )
    feed_path = Path(argv[1])
    archive_path = Path(argv[2])
    key_or_plist = argv[3]
    version = argv[4]
    architecture = argv[5]

    public_data = load_public_key(key_or_plist)

    try:
        tree = ET.parse(feed_path)
    except ET.ParseError as exc:
        raise ValidationError(f"Malformed XML feed: {exc}") from exc
    root = tree.getroot()

    items = root.findall("./channel/item")
    require(bool(items), "Empty update feed")

    target_key = numeric_token_key(version)
    for candidate in items:
        candidate_version = candidate.findtext(f"{{{SPARKLE_NS}}}version")
        if candidate_version is not None:
            require(
                numeric_token_key(candidate_version) <= target_key,
                "Refusing to publish an older release",
            )

    require(archive_path.name == f"Lokii-{version}-{architecture}.zip", "Incorrect architecture filename")
    expected_url = f"https://github.com/huangy7/lokii/releases/download/v{version}/{archive_path.name}"

    matching = []
    for item in items:
        enclosure = item.find("enclosure")
        if enclosure is not None and enclosure.attrib.get("url") == expected_url:
            matching.append(item)
    require(len(matching) == 1, "Missing or duplicate current update")

    item = matching[0]
    enclosure = item.find("enclosure")
    require(enclosure is not None, "Missing update signature")

    encoded_signature = enclosure.attrib.get(f"{{{SPARKLE_NS}}}edSignature")
    require(bool(encoded_signature), "Missing update signature")
    try:
        signature = base64.b64decode(encoded_signature or "", validate=True)
    except (ValueError, binascii.Error) as exc:
        raise ValidationError("Missing update signature") from exc
    require(len(signature) == 64, "Missing update signature")

    require(enclosure.attrib.get("length") == str(archive_path.stat().st_size), "Incorrect archive length")
    verify_ed25519_signature(archive_path, signature, public_data)

    require(item.findtext(f"{{{SPARKLE_NS}}}shortVersionString") == version, "Incorrect version")
    require(item.findtext(f"{{{SPARKLE_NS}}}version") == version, "Incorrect build version")
    require(item.findtext(f"{{{SPARKLE_NS}}}minimumSystemVersion") == "13.0", "Incorrect system requirement")
    require(not root.findall(f".//{{{SPARKLE_NS}}}deltas"), "Delta updates are disabled")

    return architecture


def main() -> int:
    try:
        architecture = validate_feed(sys.argv)
    except ValidationError as exc:
        print(f"更新清单检查失败：{exc}", file=sys.stderr)
        return 1
    except OSError as exc:
        print(f"更新清单检查失败：{exc}", file=sys.stderr)
        return 1
    print(f"更新清单和更新包签名检查通过：{architecture}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
