// 按会话分发外壳推送的 `wire` 批。首批可能先于 `session.open` 的返回值到达，打开期间先存着。
import type { Bridge, WireItem } from "../bridge";

export interface WireReceiver {
  opened(sessionId: string): void;
  receive(items: readonly WireItem[]): void;
  /** 会话已结束，不会再有推送。 */
  ended(): void;
}

type Delivery = (receiver: WireReceiver) => void;

export class WireRouter {
  private readonly source: Bridge;
  private readonly receivers = new Map<string, WireReceiver>();
  private readonly early = new Map<string, Delivery[]>();
  private opening = 0;

  constructor(source: Bridge) {
    this.source = source;
    source.on("wire", ({ sessionId, batch }) => {
      this.deliver(sessionId, (receiver) => receiver.receive(JSON.parse(batch) as WireItem[]));
    });
    source.on("wire.end", ({ sessionId }) => {
      this.deliver(sessionId, (receiver) => receiver.ended());
    });
  }

  async open(hostId: string, receiver: WireReceiver): Promise<void> {
    this.opening += 1;
    try {
      const { sessionId } = await this.source.native.session.open({ hostId });
      this.receivers.set(sessionId, receiver);
      receiver.opened(sessionId);
      const waiting = this.early.get(sessionId) ?? [];
      this.early.delete(sessionId);
      for (const delivery of waiting) this.deliver(sessionId, delivery);
    } finally {
      this.opening -= 1;
      if (this.opening === 0) this.early.clear();
    }
  }

  async close(sessionId: string): Promise<void> {
    this.receivers.delete(sessionId);
    await this.source.native.session.close({ sessionId });
  }

  private deliver(sessionId: string, delivery: Delivery): void {
    const receiver = this.receivers.get(sessionId);
    if (receiver !== undefined) {
      delivery(receiver);
    } else if (this.opening > 0) {
      const waiting = this.early.get(sessionId) ?? [];
      waiting.push(delivery);
      this.early.set(sessionId, waiting);
    }
  }
}
