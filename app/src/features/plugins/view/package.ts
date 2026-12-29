// 插件自带界面的包：向主机取包，落盘给外壳；同一修订落过盘就不再写。
import { launch, native, type StagedFile } from "../../../bridge";
import type { PluginDto, PluginUiPackageDto } from "../../../shared/protocol";
import type { SessionRpc } from "../../../store/rpc";
import { linkLegacy } from "../legacy/link";

export interface PreparedPackage {
  key: string;
  mode: PluginUiPackageDto["mode"];
  entry: string;
  networkHosts: string[];
  privileged: boolean;
}

/** 本次运行中取过的包的元数据；只在主机下发修订号时记。包内容不留在内存里。 */
const known = new Map<string, PreparedPackage>();

/** 旧桌面脚本交给兼容层的入口文件名。 */
const LEGACY_ENTRY = "legacy.js";
const SCRIPT = /\.(m?js|json)$/;

async function staged(key: string): Promise<boolean> {
  return (await native.plugins.staged({ key })).staged;
}

/** 旧桌面脚本：脚本合成一个入口，其余资源按包内路径放在 `assets/` 下。 */
function legacyFiles({ files, entry }: PluginUiPackageDto): StagedFile[] {
  const scripts: { path: string; text: string }[] = [];
  const assets: StagedFile[] = [];
  for (const file of files) {
    if (file.encoding === "utf8" && SCRIPT.test(file.path)) scripts.push({ path: file.path, text: file.data });
    else assets.push({ ...file, path: `assets/${file.path}` });
  }
  return [{ path: LEGACY_ENTRY, encoding: "utf8", data: linkLegacy(scripts, entry) }, ...assets];
}

export interface PackageRequest {
  rpc: SessionRpc;
  hostId: string;
  plugin: Pick<PluginDto, "identity" | "version" | "packageRevision">;
  view: string;
}

export async function preparePackage({ rpc, hostId, plugin, view }: PackageRequest): Promise<PreparedPackage> {
  const { identity, version, packageRevision } = plugin;
  // 兼容层运行时随应用走，应用升级后要重新落盘。
  const build = `${version}+${launch.appVersion}`;
  const memo = packageRevision === undefined ? null : `${hostId}/${identity}/${view}/${packageRevision}/${build}`;
  const cached = memo === null ? undefined : known.get(memo);
  if (cached !== undefined && (await staged(cached.key))) return cached;

  const dto = await rpc.daemon.plugin.uiPackage({ identity, view });
  const key = `${hostId}/${identity}/${view}/${dto.revision}/${build}`;
  const gpui = dto.mode === "gpui";
  const prepared: PreparedPackage = {
    key,
    mode: dto.mode,
    entry: gpui ? LEGACY_ENTRY : dto.entry,
    networkHosts: dto.networkHosts,
    privileged: dto.privileged,
  };
  if (!(await staged(key))) {
    await native.plugins.stage({
      key,
      entry: prepared.entry,
      ...(gpui ? { base: "gpui", files: legacyFiles(dto) } : { files: dto.files }),
    });
  }
  if (memo !== null) known.set(memo, prepared);
  return prepared;
}
