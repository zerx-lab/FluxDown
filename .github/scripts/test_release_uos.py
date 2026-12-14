"""Offline UOS submission tests. Use the same pinned publisher as release.yml."""

from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
import unittest

from appstore.models import UploadedFileRef
from appstore.submission import build_release_payload
from release_uos import APP_ID, PACKAGE, StoreError, packages_for_release, plan_update


class StoreUpdateTests(unittest.TestCase):
    def setUp(self):
        work = TemporaryDirectory()
        self.addCleanup(work.cleanup)
        self.path = Path(work.name)
        self.version = "0.7.0"
        self.make_deb("x64", "amd64")
        self.make_deb("arm64", "arm64")
        self.detail = {
            "app_basic_info": {"app_id": int(APP_ID), "status": 101, "region": "1,2"},
            "app_lan_infos": [{"lan": "zh_CN", "name": "FluxDown", "icon_save_key": "icon"}],
            "app_origin_pkgs": [{"pkg_name": PACKAGE, "pkg_arch": "4", "pkg_version": "0.6.10",
                                 "pkgType": 11, "supSys": "11,21", "file_save_key": "previous"}],
        }
        self.adapt = {"datas": {
            "systemPlatformList": [{"code": 11, "name": "V23"}, {"code": 21, "name": "V25"}],
            "arch": [{"code": 4}, {"code": 3, "sysPlatforms": [{"code": 21}]}],
        }}

    def make_deb(self, suffix, arch):
        root = self.path / "root"
        (root / "DEBIAN").mkdir(parents=True, exist_ok=True)
        (root / "DEBIAN/control").write_text(
            f"Package: {PACKAGE}\nVersion: {self.version}\nArchitecture: {arch}\n"
            "Maintainer: FluxDown Team <contact@fluxdown.app>\nDescription: UOS package test\n"
        )
        output = self.path / f"FluxDown-{self.version}-uos-{suffix}.deb"
        subprocess.run(["dpkg-deb", "--build", root, output], check=True, stdout=subprocess.DEVNULL)

    def plan(self):
        packages, infos = packages_for_release(self.path, self.version)
        return plan_update(self.detail, self.adapt, self.version, packages, infos)

    def test_first_arm_submission_preserves_x86_and_limits_arm_to_supported_systems(self):
        plan = self.plan()
        refs = {p.package.package_key: UploadedFileRef(kind="temppkg", file_save_key=p.package.package_key,
                                                       size=100, file_hash="hash") for p in plan.packages}
        payload = build_release_payload(plan, refs, None, APP_ID, self.detail)
        rows = payload["app_info"]["app_origin_pkgs"]
        self.assertCountEqual([(p["pkg_arch"], p["pkg_version"], p["supSys"]) for p in rows],
                              [("4", "0.7.0", "11,21"), ("3", "0.7.0", "21")])
        self.assertEqual(payload["app_info"]["app_basic_info"]["region"], "1,2")
        self.assertEqual(payload["app_info"]["app_lan_infos"][0]["icon_save_key"], "icon")

    def test_existing_arm_targets_are_independent(self):
        self.adapt["datas"]["arch"][1]["sysPlatforms"].append({"code": 11})
        self.detail["app_origin_pkgs"].append(dict(self.detail["app_origin_pkgs"][0], pkg_arch="3", supSys="11"))
        self.assertEqual([t.sup_sys_code for t in self.plan().packages[1].targets], ["11"])

    def test_no_compatible_arm_system(self):
        self.adapt["datas"]["arch"][1]["sysPlatforms"] = []
        with self.assertRaises(StoreError):
            self.plan()

    def test_refuse_drafts_reviews_and_wrong_listing(self):
        for status in (-99, 52, 103):
            self.detail["app_basic_info"]["status"] = status
            with self.assertRaises(StoreError):
                self.plan()
        self.detail["app_basic_info"].update(app_id=1234, status=101)
        with self.assertRaises(StoreError):
            self.plan()

    def test_no_duplicate_or_downgrade(self):
        for version in (self.version, "0.10.0"):
            self.detail["app_origin_pkgs"][0]["pkg_version"] = version
            with self.assertRaises(StoreError):
                self.plan()

    def test_wrong_arch_and_preview_rejected(self):
        self.make_deb("arm64", "amd64")
        with self.assertRaises(StoreError):
            self.plan()
        with self.assertRaises(StoreError):
            packages_for_release(self.path, "0.7.0-rc.1")


if __name__ == "__main__":
    unittest.main()
