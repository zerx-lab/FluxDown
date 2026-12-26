// 还没有走完的配对，存在本机偏好里，应用重启后接着处理。只记对方是谁、在哪里，不含短码、令牌与凭据。
import { computed, untracked } from "nsh";
import { prefs } from "../../store";

const KEY = "mobile.pairing.unfinished";

export interface PairingRecord {
  fingerprint: string;
  name: string;
  endpoint: string;
  /** Unix 毫秒，按下「数字一致」的时刻。 */
  startedAt: number;
  /** 这次配对之前就已配对过。 */
  known: boolean;
  /**
   * `confirming` 等对方允许；`cancelled` 已取消，结果还没落定；`paired` 已配对，还没有保存为主机。
   */
  state: "confirming" | "cancelled" | "paired";
}

export const records = computed<readonly PairingRecord[]>(() => JSON.parse(prefs.get(KEY, "[]")) as PairingRecord[]);

const others = (fingerprint: string) => untracked(records).filter((record) => record.fingerprint !== fingerprint);

function save(next: readonly PairingRecord[]): void {
  void prefs.set(KEY, next.length === 0 ? null : JSON.stringify(next));
}

export function putRecord(record: PairingRecord): void {
  save([...others(record.fingerprint), record]);
}

/** 记录还属于这一次配对；取消后又重新配对过，就归后一次。 */
export const ownsRecord = ({ fingerprint, startedAt }: PairingRecord): boolean =>
  untracked(records).some((record) => record.fingerprint === fingerprint && record.startedAt === startedAt);

export function dropRecord(fingerprint: string): void {
  if (untracked(records).some((record) => record.fingerprint === fingerprint)) save(others(fingerprint));
}
