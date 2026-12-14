"""Submit one UOS update using the Python library pinned in release.yml.

The upstream batch CLI exits zero even for auth_failed and submit_failed.
Use the API directly so that failures propagate and new ARM targets can follow x86.
"""

import argparse
import os
from pathlib import Path
import re
import sys

from appstore.appstore_client import AppStoreClient, can_withdraw_app_review
from appstore.capabilities import (
    normalize_adapt_options, normalize_baseline_options, normalize_deb_system_lines,
    system_lines_for_arch,
)
from appstore.models import CapabilityCache, ReleaseRecord
from appstore.platforms import normalize_package_arch, resolve_store_arch
from appstore.submission import build_release_payload, validate_release_group
from appstore.update_payload import DRAFT_STATUS, normalize_origin_pkg
from appstore.upload_batch import (
    _build_direct_app_record, _build_direct_packages, _build_package_uploads,
    _existing_pkg_targets, _extract_response_app_id,
)

APP_ID = "1097723"
PACKAGE = "com.fluxdown.app"
ARCHES = {"x64": "amd64", "arm64": "arm64"}


class StoreError(Exception):
    """Local diagnostic safe to print in public CI logs."""


def packages_for_release(directory, version):
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version):
        raise StoreError("Expected a stable desktop version")
    files = [directory / f"FluxDown-{version}-uos-{arch}.deb" for arch in ARCHES]
    name, packages, infos = _build_direct_packages(package_paths=files, release_key=version, pkg_channel="")
    for pkg, arch in zip(packages, ARCHES.values(), strict=True):
        info = infos[pkg.package_key]
        if (name, info.pkg_version, info.pkg_arch) != (PACKAGE, version, arch):
            raise StoreError(f"Unexpected DEB metadata for {pkg.file_path.name}")
    return packages, infos


def plan_update(detail, adapt, version, packages, infos):
    basic = detail["app_basic_info"]
    if str(basic["app_id"]) != APP_ID or str(basic["status"]) == DRAFT_STATUS or can_withdraw_app_review(basic["status"]):
        raise StoreError("Wrong listing, existing draft or pending review. Check UOS before retrying.")
    current = {}
    for row in detail["app_origin_pkgs"]:
        pkg = normalize_origin_pkg(row, fallback_pkg_type=11)
        arch = normalize_package_arch(pkg["pkg_arch"])
        if pkg["pkgType"] != 11 or pkg["pkg_name"] != PACKAGE or arch in current:
            raise StoreError("Unexpected or split system packages. Check UOS manually.")
        current[arch] = pkg
    if "amd64" not in current:
        raise StoreError("No x86 DEB to inherit system targets from")
    cache = CapabilityCache(
        generated_at="", deb_system_lines=normalize_deb_system_lines(adapt), linglong_system_lines={},
        baseline_options=normalize_baseline_options(adapt), arch_options=normalize_adapt_options(adapt, "arch"),
    )
    targets = {}
    for pkg in packages:
        arch = infos[pkg.package_key].pkg_arch
        base = current.get(arch, current["amd64"])
        if tuple(map(int, base["pkg_version"].split("."))) >= tuple(map(int, version.split("."))):
            raise StoreError("Store version already submitted or newer. Refusing duplicate or downgrade.")
        lines = _existing_pkg_targets(package_record=pkg, existing_pkg=base, capability_cache=cache)
        if arch not in current:
            allowed = system_lines_for_arch(cache, "deb", resolve_store_arch(arch).code)
            lines = tuple(line for line in lines if line.sup_sys_code in allowed)
        if not lines:
            raise StoreError(f"No compatible system targets for {arch}")
        targets[pkg.package_key] = lines
        print(f"{arch} system codes: {','.join(line.sup_sys_code for line in lines)}")
    app = _build_direct_app_record(pkg_name=PACKAGE, target_app_id=APP_ID, existing_app_detail=detail)
    release = ReleaseRecord(1, PACKAGE, version, version, region=str(basic["region"]), note=f"更新至 FluxDown {version}")
    return validate_release_group(app, release, packages, targets, infos, cache)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("version")
    parser.add_argument("--submit", action="store_true", help="Upload both DEBs and send one review request")
    args = parser.parse_args()
    packages, infos = packages_for_release(Path("uos"), args.version)
    username = os.environ.pop("UOS_USERNAME", "")
    password = os.environ.pop("UOS_PASSWORD", "")
    if not username or not password:
        raise StoreError("Configure both UOS_USERNAME and UOS_PASSWORD in GitHub Actions secrets")
    client = AppStoreClient()
    print("Signing in to UOS")
    client.login(username, password)
    matches = [row for row in client.find_apps_by_pkg_name(PACKAGE) if str(row["app_id"]) == APP_ID]
    if len(matches) != 1:
        raise StoreError("Expected one UOS listing for com.fluxdown.app / 1097723")
    detail = client.get_app_detail(matches[0]["id"])
    plan = plan_update(detail, client.fetch_adapt_info(), args.version, packages, infos)
    if not args.submit:
        print("UOS preflight passed. No upload or submission.")
        return
    print("Uploading both UOS packages")
    uploads = _build_package_uploads(client, packages, infos)
    payload = build_release_payload(plan, uploads, None, APP_ID, detail)
    rows = payload["app_info"]["app_origin_pkgs"]
    expected = {(info.pkg_arch, info.sha256) for info in infos.values()}
    actual = {(normalize_package_arch(row["pkg_arch"]), row["sha256"]) for row in rows if row["pkg_version"] == args.version}
    if payload.get("app_id") != APP_ID or actual != expected:
        raise StoreError("UOS update payload does not contain both verified packages")
    print("Requesting UOS review")
    result = client.submit_payload(payload)
    if result.get("status") != 200 or _extract_response_app_id(result) not in ("", APP_ID):
        raise StoreError("Unconfirmed submission. Check UOS before retrying.")
    print(f"Submitted FluxDown {args.version} for x86 and ARM to UOS review")


if __name__ == "__main__":
    try:
        main()
    except StoreError as error:
        sys.exit(f"::error::{error}")
    except Exception as error:
        # Upstream exception strings can contain signed upload URLs and full responses.
        sys.exit(f"::error::UOS {type(error).__name__}. Check the last stage and developer portal before retrying.")
