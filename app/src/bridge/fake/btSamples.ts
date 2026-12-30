// 做种任务的样例：文件、连接与 Tracker。各种状态都有一个，三个分段都能看到完整的样子。
import type { BtFilesDto, BtPeerDto, BtStatusDto } from "../../shared/protocol";
import { GIB, MIB } from "./samples";

const FILES = [
  ["debian-13.2.0-arm64-DVD-1.iso", 3.6 * GIB],
  ["SHA256SUMS", 1204],
  ["SHA256SUMS.sign", 833],
  ["docs/README.html", 58_213],
  ["docs/安装手册（简体中文）.pdf", 4.2 * MIB],
  ["docs/release-notes/debian-13.2.0-arm64-known-issues-and-errata.txt", 91_772],
  ["firmware/firmware-linux-nonfree_20261104-1_all.deb", 92 * MIB],
] as const;

export function sampleBtFiles(): BtFilesDto {
  return {
    editable: false,
    files: FILES.map(([path, size], index) => ({ index, path, size, downloaded: size, priority: 1 })),
  };
}

const PEERS: readonly BtPeerDto[] = [
  { addr: "203.0.113.24:51413", client: "qBittorrent 5.1.2", transport: "utp", downloaded: 0, uploaded: 412 * MIB, downBps: 0, upBps: 240 * 1024, country: "DE" },
  { addr: "198.51.100.7:6881", client: "Transmission 4.0.6", transport: "tcp", downloaded: 0, uploaded: 96 * MIB, downBps: 0, upBps: 118 * 1024, country: "JP" },
  { addr: "[2001:db8:85a3::8a2e:370:7334]:42069", client: "µTorrent 3.6.0", transport: "utp", downloaded: 0, uploaded: 8 * MIB, downBps: 0, upBps: 42 * 1024, country: "FR" },
  {
    addr: "192.0.2.61:15000",
    client: "Xunlei 0.0.1.9",
    transport: "tcp",
    downloaded: 0,
    uploaded: 3 * MIB,
    downBps: 0,
    upBps: 0,
    country: "CN",
    suspicion: "strong",
    rules: ["name"],
    action: "banned",
  },
  { addr: "198.51.100.190:50321", transport: "tcp", downloaded: 0, uploaded: 0, downBps: 0, upBps: 0 },
];

/** `now` 是毫秒。 */
export function sampleBtStatus(now: number): BtStatusDto {
  const at = Math.floor(now / 1000);
  return {
    dhtEnabled: true,
    dht: { state: "running", nodesV4: 312, nodesV6: 48 },
    peerCounts: { live: PEERS.length, connecting: 2, queued: 14, seen: 63, dead: 9 },
    infoHash: "c12fe1c06bba254a9dc9f519b335aa7c1367a88a",
    trackers: [
      {
        url: "http://bttracker.debian.org:6969/announce",
        source: "torrent",
        status: "working",
        peers: 50,
        seeders: 1284,
        leechers: 37,
        downloaded: 90_412,
        lastOkAt: at - 420,
        nextAnnounceAt: at + 480,
        tier: 0,
      },
      { url: "udp://tracker.example.org:1337/announce", source: "session", status: "updating", tier: 1 },
      {
        url: "https://tracker.a-very-long-host-name.example.net:443/announce",
        source: "session",
        status: "notWorking",
        message: "Timed out",
        detail: "error sending request: operation timed out",
        lastOkAt: at - 5400,
        nextAnnounceAt: at + 1500,
        tier: 2,
      },
    ],
    peers: PEERS.map((peer) => ({ ...peer })),
  };
}
