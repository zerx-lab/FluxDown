#!/usr/bin/env python3
"""为已发布版本补写 AI 双语发布说明（.github/workflows/release-notes-backfill.yml 调用）。

AI 改写曾因 token 失效静默回退，v0.6.4 起多个版本发出去的是 git-cliff 原文（无
`<!-- fluxdown:lang:zh/en -->` 区块）。本脚本找出这些版本并替换其说明，安装说明头部原样保留。

  plan  [--tags "v0.6.9 v0.6.10-rc.1"]   输出矩阵 JSON（stdout），清单另写入 $GITHUB_STEP_SUMMARY。
        留空 = 全部缺双语说明的已发布版本。
        每项含 tag / since（与 release.yml changes job 同一基线规则）/ date（发布日期）/ component。
        按版本升序、同版本 rc 在稳定版之前——稳定版生成时会读取已补好的 rc 说明作素材。
  apply --tag vX --notes RELEASE_NOTES.md --backup DIR
        备份原 body 到 DIR/<tag>.md，以「原头部 + 新说明」覆盖 release body。
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
from pathlib import Path

from release_publish import HEADER_RE, header_attrs

TAG_RE = re.compile(r"^v(\d+)\.(\d+)\.(\d+)(?:-rc\.(\d+))?$")
LANG_RE = re.compile(r"<!--\s*fluxdown:lang:zh\s*-->")
# 与 release.yml「Describe release scope」步骤同口径
LABELS = {
    "app": "桌面客户端（Windows / macOS / Linux）",
    "server": "Headless 服务器（含 Web 控制台 / Docker / NAS 套件）",
    "cli": "命令行工具 CLI",
    "mobile": "Android 移动端",
    "ios": "iOS 侧载包（未签名 IPA）",
    "extension": "浏览器扩展（Chrome / Firefox / Edge）",
}
PRERELEASE_EXTENSION = (
    "浏览器扩展预览包（Chrome / Edge 解压加载、Firefox 未签名，仅附于本 release，不推送商店）"
)


def run(*args: str) -> str:
    return subprocess.run(args, check=True, text=True, capture_output=True).stdout


def sort_key(tag: str) -> tuple[int, int, int, int, int]:
    match = TAG_RE.match(tag)
    if not match:
        raise ValueError(f"不是版本 tag：{tag}")
    major, minor, patch, rc = match.groups()
    # 同一 X.Y.Z：rc.N 在前（0, N），稳定版在后（1, 0）
    return (int(major), int(minor), int(patch), 0 if rc else 1, int(rc or 0))


def since_of(tag: str) -> str:
    """变更基线：预览版取上一个任意版本 tag，稳定版跳过 rc 取上一个稳定版；首个版本为空。"""
    args = ["git", "describe", "--tags", "--abbrev=0", "--match", "v[0-9]*"]
    if "-" not in tag:
        args += ["--exclude", "v*-*"]
    result = subprocess.run([*args, f"{tag}^"], text=True, capture_output=True)
    return result.stdout.strip() if result.returncode == 0 else ""


def component_of(tag: str, body: str) -> str:
    present = header_attrs(body).get("components", "").split(",")
    labels = [
        PRERELEASE_EXTENSION if name == "extension" and "-" in tag else LABELS[name]
        for name in LABELS
        if name in present
    ]
    scope = "、".join(labels) or "FluxDown 各组件"
    return f"FluxDown 统一发布，本次包含：{scope}"


def plan(tags: list[str]) -> list[dict[str, str]]:
    releases = json.loads(
        run("gh", "release", "list", "--limit", "500", "--json", "tagName,isDraft,publishedAt")
    )
    published = {r["tagName"]: r for r in releases if not r["isDraft"] and TAG_RE.match(r["tagName"])}
    if tags:
        unknown = [t for t in tags if t not in published]
        if unknown:
            raise SystemExit(f"不是已发布的版本 release：{' '.join(unknown)}")
        candidates = tags
    else:
        candidates = list(published)
    items = []
    for tag in sorted(set(candidates), key=sort_key):
        body = run("gh", "release", "view", tag, "--json", "body", "-q", ".body")
        if not tags and LANG_RE.search(body):
            continue
        items.append(
            {
                "tag": tag,
                "since": since_of(tag),
                "date": published[tag]["publishedAt"][:10],
                "component": component_of(tag, body),
            }
        )
    return items


def apply(tag: str, notes_path: Path, backup_dir: Path) -> None:
    notes = notes_path.read_text(encoding="utf-8").strip()
    if not LANG_RE.search(notes):
        raise SystemExit(f"{tag}: 新说明缺少双语标记，拒绝覆盖")
    body = run("gh", "release", "view", tag, "--json", "body", "-q", ".body")
    backup_dir.mkdir(parents=True, exist_ok=True)
    (backup_dir / f"{tag}.md").write_text(body, encoding="utf-8")
    header = HEADER_RE.search(body)
    new_body = (header.group(0) if header else "") + notes + "\n"
    new_path = backup_dir / f"{tag}.new.md"
    new_path.write_text(new_body, encoding="utf-8")
    run("gh", "release", "edit", tag, "--notes-file", str(new_path))
    print(f"{tag}: release notes replaced (backup {backup_dir / f'{tag}.md'})")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = parser.add_subparsers(dest="cmd", required=True)
    p_plan = sub.add_parser("plan")
    p_plan.add_argument("--tags", default="")
    p_apply = sub.add_parser("apply")
    p_apply.add_argument("--tag", required=True)
    p_apply.add_argument("--notes", type=Path, required=True)
    p_apply.add_argument("--backup", type=Path, required=True)
    args = parser.parse_args()
    if args.cmd == "apply":
        apply(args.tag, args.notes, args.backup)
        return 0
    items = plan(args.tags.split())
    print(json.dumps(items, ensure_ascii=False))
    summary = os.environ.get("GITHUB_STEP_SUMMARY")
    if summary:
        lines = [f"- {i['tag']}（基线 {i['since'] or '全部历史'}，{i['date']}）" for i in items]
        with open(summary, "a", encoding="utf-8") as f:
            f.write("## 待补写版本\n\n" + ("\n".join(lines) or "无") + "\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
