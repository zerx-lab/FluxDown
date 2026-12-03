#!/usr/bin/env python3
"""把已发布的稳定版桌面客户端写进 Homebrew Cask（zerx-lab/homebrew-tap 的 Casks/fluxdown.rb）。

release.yml 的 bump-homebrew job 在 publish-release 成功后调用；也可本地手动补跑：

    GH_TOKEN=… python3 .github/scripts/release_homebrew.py --tag v0.6.9 --cask ../homebrew-tap/Casks/fluxdown.rb

判定（任一不满足即跳过、退出 0，不改文件）：
- release 已转正且不是预览版；
- release 带 app 完成哨兵 `SHA256SUMS-app.txt`（契约见 .github/actions/release-upload），
  即桌面端在这个 tag 下完整发布过（app 未变更的稳定版没有 DMG，cask 留在上一版）；
- 新版本高于 cask 现有版本（补发 / Re-run / 乱序发布都不会回退或重复提交）。

哈希取自哨兵而不是重新下载 DMG：哨兵就是 upload-app 对同一批文件计算的 sha256。
哨兵里缺任一架构的 DMG 视为发布契约被破坏，以失败退出。
"""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
import tempfile
from pathlib import Path

REPO = "zerx-lab/FluxDown"
STABLE_TAG_RE = re.compile(r"^v(\d+)\.(\d+)\.(\d+)$")
CASK_VERSION_RE = re.compile(r'^\s*version "(\d+)\.(\d+)\.(\d+)"', re.M)
# cask 的 arch 名 → package_gpui_macos.sh 产出的 DMG 架构后缀
ARCHES = {"arm": "arm64", "intel": "x64"}

CASK_TEMPLATE = """\
cask "fluxdown" do
  arch arm: "arm64", intel: "x64"

  version "{version}"
  sha256 arm:   "{sha_arm}",
         intel: "{sha_intel}"

  url "https://github.com/{repo}/releases/download/v#{{version}}/FluxDown-#{{version}}-macos-#{{arch}}.dmg"
  name "FluxDown"
  desc "Multi-protocol download manager"
  homepage "https://fluxdown.com/"

  livecheck do
    url :url
    strategy :github_latest
  end

  auto_updates true
  depends_on :macos

  app "FluxDown.app"

  uninstall quit: ["com.fluxdown.app", "com.fluxdown.app.agent"]

  zap trash: [
    "~/Library/Application Support/fluxdown",
    "~/Library/LaunchAgents/dev.zerx.fluxdown.desktop.plist",
    "~/Library/Preferences/com.fluxdown.app.plist",
    "~/Library/Saved Application State/com.fluxdown.app.savedState",
  ]
end
"""


def gh(*args: str) -> str:
    return subprocess.run(["gh", *args], check=True, capture_output=True, text=True).stdout


def skip(reason: str) -> None:
    print(f"::notice::Homebrew cask unchanged: {reason}")
    sys.exit(0)


def dmg_hashes(sums: str, version: str) -> dict[str, str]:
    by_name = {}
    for line in sums.splitlines():
        parts = line.split()
        if len(parts) == 2:
            by_name[parts[1].lstrip("*")] = parts[0]
    hashes = {}
    for cask_arch, suffix in ARCHES.items():
        name = f"FluxDown-{version}-macos-{suffix}.dmg"
        digest = by_name.get(name)
        if digest is None or not re.fullmatch(r"[0-9a-f]{64}", digest):
            raise SystemExit(f"::error::SHA256SUMS-app.txt has no valid sha256 for {name}")
        hashes[cask_arch] = digest
    return hashes


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--tag", required=True)
    ap.add_argument("--cask", required=True, type=Path, help="tap 仓库里的 Casks/fluxdown.rb（可不存在）")
    args = ap.parse_args()

    m = STABLE_TAG_RE.match(args.tag)
    if not m:
        skip(f"{args.tag} is not a stable tag")
    new = tuple(map(int, m.groups()))
    version = args.tag[1:]

    release = json.loads(gh("release", "view", args.tag, "-R", REPO, "--json", "isDraft,isPrerelease,assets"))
    if release["isDraft"] or release["isPrerelease"]:
        skip(f"{args.tag} is draft or prerelease")
    if "SHA256SUMS-app.txt" not in {a["name"] for a in release["assets"]}:
        skip(f"{args.tag} has no desktop app sentinel")

    if args.cask.exists():
        cur = CASK_VERSION_RE.search(args.cask.read_text(encoding="utf-8"))
        if cur and tuple(map(int, cur.groups())) >= new:
            skip(f"cask already at {'.'.join(cur.groups())}")

    with tempfile.TemporaryDirectory() as tmp:
        gh("release", "download", args.tag, "-R", REPO, "-p", "SHA256SUMS-app.txt", "-D", tmp)
        hashes = dmg_hashes((Path(tmp) / "SHA256SUMS-app.txt").read_text(encoding="utf-8"), version)

    args.cask.parent.mkdir(parents=True, exist_ok=True)
    args.cask.write_text(
        CASK_TEMPLATE.format(version=version, sha_arm=hashes["arm"], sha_intel=hashes["intel"], repo=REPO),
        encoding="utf-8",
    )
    print(f"Homebrew cask → {version} (arm {hashes['arm']}, intel {hashes['intel']})")


if __name__ == "__main__":
    main()
