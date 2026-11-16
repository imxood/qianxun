"""qx-server 公网部署脚本（编译 → 上传 → 备份替换 → 重启 → 验收）。

**铁律：必须先在本地编译好 release 产物，再传到公网服务器**——服务器上不装工具链、不现场编译，
避免出现「服务器上跑的是谁编译的什么版本」这种不可追溯状态。

用法（仓库根目录执行）：

    python -X utf8 scripts/deploy_qx_server.py --host <relay-host> [--user root]
                                                 [--public-host <domain>]
                                                 [--device-token dv_xxx]   # 可选：附带验收 fleet

参数也可以走环境变量：
    QX_RELAY_HOST / QX_RELAY_USER / QX_RELAY_DIR / QX_RELAY_DATA / QX_PUBLIC_HOST / QX_DEVICE_TOKEN

默认走占位域名（开源仓库不含真实端点），见 .local/servers.md 的「脱敏映射表」。
"""

import argparse
import os
import shlex
import shutil
import subprocess
import sys
import time

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TAURI_DIR = os.path.join(REPO_ROOT, "src-tauri")
TARGET = "x86_64-unknown-linux-gnu"
BIN_NAME = "qx-server"
BIN_LOCAL = os.path.join(TAURI_DIR, "target", TARGET, "release", BIN_NAME)


def log(*a):
    print(*a, flush=True)


def find_zig():
    """cargo-zigbuild 需要 zig：优先 ZIG 环境变量，其次 PATH，最后 pip 的 ziglang 包。"""
    cand = []
    if os.environ.get("ZIG"):
        cand.append(os.environ["ZIG"])
    which = shutil.which("zig")
    if which:
        cand.append(which)
    try:
        import ziglang  # pip install ziglang

        cand.append(os.path.join(os.path.dirname(ziglang.__file__), "zig.exe"))
        cand.append(os.path.join(os.path.dirname(ziglang.__file__), "zig"))
    except Exception:
        pass
    for c in cand:
        if c and os.path.exists(c):
            return c
    return None


def run(cmd, cwd=None, timeout=3600, env=None):
    log("RUN:", " ".join(str(c) for c in cmd), "| cwd=", cwd)
    r = subprocess.run(cmd, cwd=cwd, capture_output=True, text=True,
                       encoding="utf-8", errors="replace", timeout=timeout, env=env)
    log("rc=", r.returncode)
    out = (r.stdout or "") + (r.stderr or "")
    if out.strip():
        log(out[-2000:])
    return r.returncode, out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--host", default=os.environ.get("QX_RELAY_HOST", "relay.example.com"))
    ap.add_argument("--user", default=os.environ.get("QX_RELAY_USER", "root"))
    ap.add_argument("--dir", dest="remote_dir", default=os.environ.get("QX_RELAY_DIR", "/develop/qx-server"))
    ap.add_argument("--data", dest="remote_data", default=os.environ.get("QX_RELAY_DATA", "/var/lib/qx-server"))
    ap.add_argument("--public-host", default=os.environ.get("QX_PUBLIC_HOST", "qx.example.com"))
    ap.add_argument("--device-token", default=os.environ.get("QX_DEVICE_TOKEN", ""))
    ap.add_argument("--skip-build", action="store_true", help="跳过编译（用已有 release 产物，仅建议复验时用）")
    args = ap.parse_args()

    target = f"{args.user}@{args.host}"
    log("== 目标:", target, "| 部署目录:", args.remote_dir)

    # 1) 工具链自检 + 本地编译（铁律：不传未编译产物）
    env = dict(os.environ)
    zig = find_zig()
    if not zig:
        log("✗ 找不到 zig（cargo-zigbuild 需要）：装 `pip install ziglang` 或设 ZIG 环境变量")
        return 2
    log("zig =", zig)
    env["ZIG"] = zig
    env["PATH"] = os.path.dirname(zig) + os.pathsep + env.get("PATH", "")
    os.environ["PATH"] = os.path.dirname(zig) + os.pathsep + os.environ.get("PATH", "")

    if not args.skip_build:
        rc, _ = run([zig, "version"])
        if rc != 0:
            return 2
        rc, _ = run(["cargo", "zigbuild", "--release", "-p", BIN_NAME, "--target", TARGET],
                    cwd=TAURI_DIR, timeout=3600, env=env)
        if rc != 0:
            log("✗ 编译失败，未上传任何东西")
            return 2
    if not os.path.exists(BIN_LOCAL):
        log("✗ 找不到编译产物:", BIN_LOCAL)
        return 2
    log("产物:", BIN_LOCAL, os.path.getsize(BIN_LOCAL), "bytes")

    # 2) 上传（先传 .new，不覆盖在跑的二进制）
    remote_new = f"{args.remote_dir}/{BIN_NAME}.new"
    rc, _ = run(["scp", "-q", "-o", "BatchMode=yes", BIN_LOCAL, f"{target}:{remote_new}"], timeout=600)
    if rc != 0:
        return 3

    # 3) 服务器端：DB 快照 → 备份二进制 → 替换 → 重启 → 回环验收（失败自动回滚）
    stamp = time.strftime("%Y%m%d-%H%M%S")
    db_snap = f"{args.remote_dir}/backup/qx-db-{stamp}.db"
    old_bin = f"{args.remote_dir}/backup/{BIN_NAME}-{stamp}"
    remote_cmd = (
        "set -e; "
        f"mkdir -p {args.remote_dir}/backup; "
        f"python3 -c 'import sqlite3;s=sqlite3.connect(\"{args.remote_data}/qx.db\");"
        f"d=sqlite3.connect(\"{db_snap}\");s.backup(d);d.close();s.close()'; "
        f"cp -a {args.remote_dir}/{BIN_NAME} {old_bin}; "
        f"install -m 0755 -o root -g root {remote_new} {args.remote_dir}/{BIN_NAME}; "
        f"rm -f {remote_new}; "
        f"sha256sum {args.remote_dir}/{BIN_NAME}; "
        "if ! (systemctl restart qx-server; sleep 3; systemctl is-active qx-server "
        "&& curl -fsS --max-time 5 http://127.0.0.1:23100/healthz >/dev/null); then "
        f"install -m 0755 -o root -g root {old_bin} {args.remote_dir}/{BIN_NAME}; "
        "systemctl restart qx-server; sleep 2; echo ROLLED_BACK_TO_PREV; exit 4; fi; "
        "echo -n 'loopback healthz: '; curl -fsS --max-time 5 http://127.0.0.1:23100/healthz; echo; "
        f"echo {stamp} > {args.remote_dir}/backup/last-deploy-stamp"
    )
    rc, _ = run(["ssh", "-o", "BatchMode=yes", target,
                 "bash -lc " + shlex.quote(remote_cmd)], timeout=600)
    if rc != 0:
        log("✗ 服务器端替换/重启失败（已自动回滚到备份二进制；DB 快照在", db_snap, "）")
        return 4

    # 4) 公网验收（healthz 正文应含本次构建 commit）
    rc, out = run(["curl", "-fsS", "--max-time", "8",
                   f"https://{args.public_host}/healthz"], timeout=120)
    log("public /healthz ->", rc, out.strip())
    if args.device_token:
        rc, out = run(["curl", "-fsS", "--max-time", "8",
                       f"https://{args.public_host}/api/fleet?token={args.device_token}"], timeout=120)
        log("public /api/fleet ->", rc, out.strip()[:200])
    log("完成。备份文件名：", f"{BIN_NAME}-{stamp}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
