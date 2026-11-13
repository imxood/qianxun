"""真实局域网端点加载器（本文件不含任何真实地址，可入库）。

解析顺序：环境变量 QX_GATEWAY / QX_MOBILE_ACCESS / ... > <repo>/.local/dev-endpoints.json > 占位默认值。
真实端点只记录在 `.local/`（gitignore，见 `.local/servers.md`），绝不入库 —— 本仓库开源。
"""
import json
import os
from pathlib import Path

_REPO = Path(__file__).resolve().parents[2]
_LOCAL_FILE = _REPO / ".local" / "dev-endpoints.json"

_PLACEHOLDERS = {
    "gateway": "http://192.168.1.9:23090",
    "mobile_access": "https://192.168.1.9:3443",
    "probe_http": "http://192.168.1.9:8898",
    "apk_download": "http://192.168.1.9:8899",
    "lan_host": "192.168.1.9",
    "lan_host_secondary": "192.0.2.30",
}


def _load_local() -> dict:
    try:
        return json.loads(_LOCAL_FILE.read_text(encoding="utf-8"))
    except OSError:
        return {}


def endpoint(key: str) -> str:
    env = os.environ.get("QX_" + key.upper())
    if env:
        return env
    return _load_local().get(key) or _PLACEHOLDERS[key]


GATEWAY = endpoint("gateway")
MOBILE_ACCESS = endpoint("mobile_access")
PROBE_HTTP = endpoint("probe_http")
APK_DOWNLOAD = endpoint("apk_download")
LAN_HOST = endpoint("lan_host")
LAN_HOST_SECONDARY = endpoint("lan_host_secondary")
