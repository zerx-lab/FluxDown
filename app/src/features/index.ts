// 公共页面的登记，每个域一行。BT / eD2K 不在这里，见 `p2p/index.ts`。
import * as account from "./account";
import * as devices from "./devices";
import * as downloads from "./downloads";
import * as downloadDiagnostics from "./downloadDiagnostics";
import * as group from "./group";
import * as newtask from "./newtask";
import * as pairing from "./pairing";
import * as queues from "./queues";
import * as remote from "./remote";
import * as rss from "./rss";
import * as search from "./search";
import * as selection from "./selection";
import * as settings from "./settings";
import * as settingsApp from "./settings/app";
import * as settingsHost from "./settings/host";
import * as settingsServices from "./settings/services";
import * as sync from "./sync";
import * as task from "./task";

const DOMAINS = [
  downloads,
  downloadDiagnostics,
  search,
  queues,
  task,
  group,
  newtask,
  selection,
  rss,
  devices,
  pairing,
  remote,
  account,
  sync,
  settings,
  settingsApp,
  settingsHost,
  settingsServices,
];

export function registerFeatures(): void {
  for (const domain of DOMAINS) domain.register();
}
