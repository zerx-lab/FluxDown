// 假外壳的主机更新连接：协议与应用不同的主机打不开会话，只能走 `hostUpdate.*`。
import type { UpdateStatusDto } from "../../shared/protocol";
import { BridgeError } from "../error";
import type { HostEventMap, HostEventName } from "../types";
import type { FakeHandlers } from "./host";
import { MIB } from "./samples";

export interface FakeMismatch {
  hostVersion: string;
  hostIsNewer: boolean;
  /** 版本差太多，连主机版本也读不到。 */
  unreadable?: boolean;
  /** 检查结果里要改的字段，例如 `manualReason`。 */
  found?: Partial<UpdateStatusDto>;
}

type HostUpdateCall =
  | "hostUpdate.open"
  | "hostUpdate.check"
  | "hostUpdate.install"
  | "hostUpdate.cancel"
  | "hostUpdate.close";

interface Link {
  hostId: string;
  status: UpdateStatusDto;
}

export class FakeHostUpdates {
  private readonly appVersion: string;
  private readonly emit: <K extends HostEventName>(name: K, data: HostEventMap[K]) => void;
  private readonly mismatches = new Map<string, FakeMismatch>();
  private readonly links = new Map<string, Link>();
  private opened = 0;

  constructor(appVersion: string, emit: <K extends HostEventName>(name: K, data: HostEventMap[K]) => void) {
    this.appVersion = appVersion;
    this.emit = emit;
  }

  /** 让主机与应用的协议不同；`null` = 已经一致。 */
  mismatch(hostId: string, mismatch: FakeMismatch | null): void {
    if (mismatch === null) this.mismatches.delete(hostId);
    else this.mismatches.set(hostId, mismatch);
  }

  requireSameProtocol(hostId: string): void {
    if (this.mismatches.has(hostId)) {
      throw new BridgeError("protocolIncompatible", `host ${hostId} speaks another protocol`);
    }
  }

  /** 主机发来一条更新状态。 */
  progress(hostId: string, patch: Partial<UpdateStatusDto>): void {
    for (const [linkId, link] of this.links) {
      if (link.hostId !== hostId) continue;
      link.status = { ...link.status, ...patch };
      this.emit("hostUpdate.status", { linkId, status: link.status });
    }
  }

  /** 主机开始重启：更新连接随之结束。 */
  restart(hostId: string): void {
    for (const [linkId, link] of [...this.links]) {
      if (link.hostId !== hostId) continue;
      this.links.delete(linkId);
      this.emit("hostUpdate.closed", { linkId });
    }
  }

  /** 打开着的更新连接数。 */
  get openLinks(): number {
    return this.links.size;
  }

  handlers(): Pick<FakeHandlers, HostUpdateCall> {
    return {
      "hostUpdate.open": ({ hostId }) => {
        const mismatch = this.mismatches.get(hostId);
        if (mismatch?.unreadable) {
          throw new BridgeError("protocolIncompatible", `host ${hostId} is too far apart`);
        }
        this.opened += 1;
        const linkId = `u${this.opened}`;
        const hostVersion = mismatch?.hostVersion ?? this.appVersion;
        this.links.set(linkId, { hostId, status: idleStatus(hostVersion) });
        return { linkId, hostVersion, hostIsNewer: mismatch?.hostIsNewer ?? false };
      },
      "hostUpdate.check": ({ linkId, channel }) => {
        const { hostId } = this.link(linkId);
        return this.change(linkId, {
          phase: "available",
          hasUpdate: true,
          latestVersion: this.appVersion,
          assetSize: 80 * MIB,
          ...(channel === undefined ? {} : { channel }),
          ...this.mismatches.get(hostId)?.found,
        });
      },
      "hostUpdate.install": ({ linkId }) => this.change(linkId, { phase: "downloading", installPending: true }),
      "hostUpdate.cancel": ({ linkId }) =>
        this.change(linkId, { phase: "available", installPending: false, downloadedBytes: 0 }),
      "hostUpdate.close": ({ linkId }) => {
        this.links.delete(linkId);
        return null;
      },
    };
  }

  private link(linkId: string): Link {
    const link = this.links.get(linkId);
    if (link === undefined) throw new BridgeError("unavailable", "update link is closed", { retryable: true });
    return link;
  }

  private change(linkId: string, patch: Partial<UpdateStatusDto>): UpdateStatusDto {
    const link = this.link(linkId);
    link.status = { ...link.status, ...patch };
    return link.status;
  }
}

function idleStatus(currentVersion: string): UpdateStatusDto {
  return {
    phase: "idle",
    currentVersion,
    channel: "stable",
    latestVersion: "",
    hasUpdate: false,
    installKind: "linuxDeb",
    manualReason: null,
    assetName: "",
    assetSize: 0,
    downloadedBytes: 0,
    installPending: false,
    downloadUrl: "",
    releasePageUrl: "",
    notes: [],
    failure: null,
    errorDetail: "",
    checkedAtMs: 0,
  };
}
