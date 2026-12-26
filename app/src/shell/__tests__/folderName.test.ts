import { expect, test } from "nsh/test";
import { t } from "../../i18n";
import { folderName, isAppFolder } from "../folderName";

const DOCUMENTS = "/var/mobile/Containers/Data/Application/0F1E/Documents";

test("iPhone 上应用自己的文件夹写成「文件」应用里的位置", () => {
  expect(folderName(DOCUMENTS)).toBe(t("appTaskInFiles"));
  expect(folderName(`${DOCUMENTS}/影片/第一季/`)).toBe(`${t("appTaskInFiles")} › 影片 › 第一季`);
  expect(isAppFolder(`${DOCUMENTS}/影片`)).toBe(true);
});

test("Android 的目录从存储的名称写起", () => {
  const app = "/storage/emulated/0/Android/data/com.fluxdown.app/files";
  expect(folderName("/storage/emulated/0/Download/影片")).toBe(`${t("mobileLocalFolderInternal")} › Download › 影片`);
  expect(folderName("/storage/emulated/0")).toBe(t("mobileLocalFolderInternal"));
  expect(folderName(`${app}/Download`)).toBe(`${t("mobileLocalFolderAppShort")} › Download`);
  expect(folderName("/storage/emulated/0/Android/data/com.other/files")).toBe(`${t("mobileLocalFolderInternal")} › Android › data › com.other › files`);
  expect(folderName("/storage/1A2B-3C4D/Movies")).toBe(`${t("appFolderCard")} › Movies`);
  expect(isAppFolder(`${app}/Download`)).toBe(false);
});

test("其他目录原样，空串仍是空串", () => {
  for (const path of ["", "D:\\下载\\Documents", "/volume1/Documents", "/storage/downloads", "/storage/emulated", `${DOCUMENTS}-old/a`]) {
    expect(folderName(path)).toBe(path);
    expect(isAppFolder(path)).toBe(false);
  }
});
