// 队列：列表、单个队列、移动任务的面板。
import { t } from "../../i18n";
import { offlineReason, registerCommand, registerRoute, registerSheet, router } from "../../shell";
import { session } from "../../store";
import { MoveToQueueSheet } from "./MoveToQueueSheet";
import { QueueNameSheet } from "./QueueNameSheet";
import { QueuePage } from "./QueuePage";
import { QueuesPage } from "./QueuesPage";

declare module "../../shell/routes" {
  interface Sheets {
    /** 新建队列；给出 `queueId` 时改它的名字。 */
    queueName: { queueId?: string };
  }
}

export function register(): void {
  registerRoute("queues", QueuesPage);
  registerRoute("queue", QueuePage);
  registerSheet("moveToQueue", MoveToQueueSheet, { hostScoped: true });
  registerSheet("queueName", QueueNameSheet, { hostScoped: true });
  registerCommand({
    id: "queues.manage",
    title: () => t("manageQueueAction"),
    icon: "layers",
    keywords: () => t("appQueueAliases").split(","),
    run: () => router.push({ name: "queues" }),
  });
  registerCommand({
    id: "queues.create",
    title: () => t("createQueueAction"),
    icon: "plus",
    keywords: () => t("appQueueAliases").split(","),
    available: () => offlineReason(session.current())?.title ?? null,
    run: () => router.present({ name: "queueName" }),
  });
}
