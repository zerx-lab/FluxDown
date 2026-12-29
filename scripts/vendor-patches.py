#!/usr/bin/env python3
"""third_party/<crate> = crates.io 发布版原样源码 + third_party/patches/<crate>/*.patch。

副本不手改：改动一律落成补丁，升级上游时在新版本原样源码上按序重放，冲突只出现在
单个补丁里；CI 用 `check` 保证副本与「原样 + 补丁」逐字节一致。

    python3 scripts/vendor-patches.py check <crate>            # 副本漂移检查（CI）
    python3 scripts/vendor-patches.py sync <crate> [<version>] # 在新（或当前）版本上重放补丁并写回副本
    python3 scripts/vendor-patches.py continue <workdir>       # 解决冲突后继续 sync
    python3 scripts/vendor-patches.py refresh <crate>          # 副本已按补丁改好后，把最后一个补丁更新为副本现状

补丁格式：首行 `Subject: <标题>`，空行后可写说明，再接 `git diff` 输出（a/ b/ 前缀，路径相对 crate 根）。
新增补丁：在副本里改完，`refresh <crate> --new NNNN-name "标题"` 把「副本 − 现有补丁结果」存成新补丁。
"""

from __future__ import annotations

import argparse
import io
import json
import shutil
import subprocess
import sys
import tarfile
import tempfile
import re
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
# crates.io 包里有、副本不保留的文件。
IGNORED = {".cargo-ok", "Cargo.lock", ".cargo_vcs_info.json"}
# 解决冲突时编辑器 / rust-analyzer 会在工作目录跑 cargo,生成锁文件与 target/;不得进入补丁。
BUILD_OUTPUTS = ("/Cargo.lock", "/target/")
STATE = "vendor-state.json"


def vendored(crate: str) -> Path:
    return ROOT / "third_party" / crate


def patch_dir(crate: str) -> Path:
    return ROOT / "third_party" / "patches" / crate


def patches(crate: str) -> list[Path]:
    return sorted(patch_dir(crate).glob("*.patch"))


def current_version(crate: str) -> str:
    manifest = (vendored(crate) / "Cargo.toml").read_text(encoding="utf-8")
    match = re.search(r'(?ms)^\[package\]\s.*?^version\s*=\s*"([^"]+)"', manifest)
    if match is None:
        sys.exit(f"vendor-patches: third_party/{crate}/Cargo.toml 缺少 [package] version")
    return match.group(1)


def git(cwd: Path, *args: str, check: bool = True) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["git", "-c", "core.autocrlf=false", "-c", "user.name=vendor", "-c", "user.email=vendor@localhost", *args],
        cwd=cwd,
        check=check,
        text=True,
        capture_output=True,
    )


def fetch_pristine(crate: str, version: str, dest: Path) -> None:
    """优先用本机 cargo 缓存，没有就从 static.crates.io 下载 .crate 包。"""
    cached = sorted((Path.home() / ".cargo" / "registry" / "src").glob(f"*/{crate}-{version}"))
    if cached:
        # crate 包里的文件时间统一是 2006 年：保留它，升级后大小没变的文件会被 git 当成未改动而漏提交。
        shutil.copytree(cached[0], dest, ignore=shutil.ignore_patterns(*IGNORED), copy_function=shutil.copy)
        return
    url = f"https://static.crates.io/crates/{crate}/{crate}-{version}.crate"
    with urllib.request.urlopen(url, timeout=60) as response:
        data = response.read()
    prefix = f"{crate}-{version}/"
    dest.mkdir(parents=True)
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as archive:
        for member in archive.getmembers():
            if not member.name.startswith(prefix) or not member.isfile():
                continue
            rel = member.name.removeprefix(prefix)
            if rel in IGNORED:
                continue
            target = dest / rel
            target.parent.mkdir(parents=True, exist_ok=True)
            source = archive.extractfile(member)
            if source is None:
                sys.exit(f"vendor-patches: 无法读取 {member.name}")
            target.write_bytes(source.read())


def subject(patch: Path) -> str:
    first = patch.read_text(encoding="utf-8").splitlines()[0]
    if not first.startswith("Subject: "):
        sys.exit(f"vendor-patches: {patch} 首行必须是 `Subject: <标题>`")
    return first.removeprefix("Subject: ")


def message(patch: Path) -> str:
    """补丁头（diff 之前的说明），去掉 `Subject: ` 前缀后作为提交说明。"""
    head = patch.read_text(encoding="utf-8").split("\ndiff --git ", 1)[0]
    return head.removeprefix("Subject: ").strip() + "\n"


def init_workdir(crate: str, version: str) -> Path:
    work = Path(tempfile.mkdtemp(prefix=f"vendor-{crate}-"))
    tree = work / crate
    fetch_pristine(crate, version, tree)
    git(tree, "init", "-q")
    # This repository is disposable; background maintenance races its removal.
    git(tree, "config", "maintenance.auto", "false")
    (tree / ".git" / "info" / "exclude").write_text("\n".join(BUILD_OUTPUTS) + "\n", encoding="utf-8")
    git(tree, "add", "-A")
    git(tree, "commit", "-q", "-m", f"{crate} {version} (crates.io)")
    return tree


def apply_from(tree: Path, crate: str, names: list[str], start: int) -> bool:
    """从第 start 个补丁起按序应用并逐个提交；冲突时保留 .rej 并记录断点。"""
    for index in range(start, len(names)):
        patch = patch_dir(crate) / names[index]
        result = git(tree, "apply", "--whitespace=nowarn", str(patch), check=False)
        if result.returncode != 0:
            git(tree, "apply", "--reject", "--whitespace=nowarn", str(patch), check=False)
            (tree / ".git" / STATE).write_text(
                json.dumps({"crate": crate, "patches": names, "next": index}), encoding="utf-8"
            )
            print(result.stderr, file=sys.stderr)
            print(
                f"vendor-patches: {names[index]} 冲突。到 {tree} 解决（*.rej 列出未应用的片段，"
                f"解决后删除 .rej），然后运行：python3 scripts/vendor-patches.py continue {tree}",
                file=sys.stderr,
            )
            return False
        git(tree, "add", "-A")
        git(tree, "commit", "-q", "-m", message(patch))
    return True


def export(tree: Path, crate: str, names: list[str]) -> None:
    """把工作区逐个补丁提交写回补丁文件，并用最终树替换副本。"""
    commits = git(tree, "rev-list", "--reverse", "HEAD").stdout.split()[1:]
    if len(commits) != len(names):
        sys.exit(f"vendor-patches: 提交数 {len(commits)} 与补丁数 {len(names)} 不一致")
    patch_dir(crate).mkdir(parents=True, exist_ok=True)
    for name, commit in zip(names, commits):
        body = git(tree, "log", "-1", "--format=%B", commit).stdout.strip()
        diff = git(tree, "diff", "--binary", "--full-index", f"{commit}~1", commit).stdout
        (patch_dir(crate) / name).write_text(f"Subject: {body}\n\n{diff}", encoding="utf-8")
    target = vendored(crate)
    if target.exists():
        shutil.rmtree(target)
    base_ignore = shutil.ignore_patterns(".git", *IGNORED)

    def ignore(directory: str, names: list[str]) -> set[str]:
        skipped = set(base_ignore(directory, names))
        if Path(directory) == tree and "target" in names:
            skipped.add("target")
        return skipped

    shutil.copytree(tree, target, ignore=ignore)
    print(f"vendor-patches: 已写回 {target.relative_to(ROOT)} 与 {len(names)} 个补丁")


def tree_files(path: Path) -> dict[str, bytes]:
    return {
        str(file.relative_to(path)): file.read_bytes()
        for file in path.rglob("*")
        if file.is_file() and ".git" not in file.relative_to(path).parts and file.name not in IGNORED
    }


def cmd_check(crate: str) -> int:
    names = [patch.name for patch in patches(crate)]
    tree = init_workdir(crate, current_version(crate))
    try:
        if not apply_from(tree, crate, names, 0):
            return 1
        expected, actual = tree_files(tree), tree_files(vendored(crate))
        drift = sorted(
            name for name in expected.keys() | actual.keys() if expected.get(name) != actual.get(name)
        )
        if drift:
            print(
                f"vendor-patches: third_party/{crate} 与「crates.io 原样 + 补丁」不一致：",
                *drift,
                "改动须落成补丁（见 scripts/vendor-patches.py refresh）。",
                sep="\n  ",
                file=sys.stderr,
            )
            return 1
        print(f"vendor-patches: third_party/{crate} = {current_version(crate)} + {len(names)} 个补丁")
        return 0
    finally:
        shutil.rmtree(tree.parent)


def cmd_sync(crate: str, version: str | None) -> int:
    names = [patch.name for patch in patches(crate)]
    tree = init_workdir(crate, version or current_version(crate))
    if not apply_from(tree, crate, names, 0):
        return 1
    export(tree, crate, names)
    shutil.rmtree(tree.parent)
    return 0


def cmd_continue(tree: Path) -> int:
    state_file = tree / ".git" / STATE
    state = json.loads(state_file.read_text(encoding="utf-8"))
    crate, names, index = state["crate"], state["patches"], state["next"]
    rejects = [str(path.relative_to(tree)) for path in tree.rglob("*.rej")]
    if rejects:
        print("vendor-patches: 仍有未处理的 .rej：", *rejects, sep="\n  ", file=sys.stderr)
        return 1
    git(tree, "add", "-A")
    git(tree, "commit", "-q", "-m", message(patch_dir(crate) / names[index]))
    state_file.unlink()
    if not apply_from(tree, crate, names, index + 1):
        return 1
    export(tree, crate, names)
    shutil.rmtree(tree.parent)
    return 0


def cmd_refresh(crate: str, new: tuple[str, str] | None) -> int:
    names = [patch.name for patch in patches(crate)]
    if new is None and not names:
        sys.exit("vendor-patches: 没有补丁可刷新，新增请用 --new")
    keep = names if new else names[:-1]
    tree = init_workdir(crate, current_version(crate))
    try:
        if not apply_from(tree, crate, keep, 0):
            return 1
        for file in tree.rglob("*"):
            if file.is_file() and ".git" not in file.relative_to(tree).parts:
                file.unlink()
        shutil.copytree(vendored(crate), tree, dirs_exist_ok=True)
        git(tree, "add", "-A")
        if new:
            name, title = new
            names.append(f"{name}.patch")
            commit_message = title
        else:
            commit_message = message(patch_dir(crate) / names[-1])
        git(tree, "commit", "-q", "--allow-empty", "-m", commit_message)
        export(tree, crate, names)
        return 0
    finally:
        shutil.rmtree(tree.parent)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="command", required=True)
    sub.add_parser("check").add_argument("crate")
    sync = sub.add_parser("sync")
    sync.add_argument("crate")
    sync.add_argument("version", nargs="?")
    sub.add_parser("continue").add_argument("workdir", type=Path)
    refresh = sub.add_parser("refresh")
    refresh.add_argument("crate")
    refresh.add_argument("--new", nargs=2, metavar=("NAME", "TITLE"))
    args = parser.parse_args()
    if args.command == "check":
        return cmd_check(args.crate)
    if args.command == "sync":
        return cmd_sync(args.crate, args.version)
    if args.command == "continue":
        return cmd_continue(args.workdir)
    return cmd_refresh(args.crate, tuple(args.new) if args.new else None)


if __name__ == "__main__":
    sys.exit(main())
