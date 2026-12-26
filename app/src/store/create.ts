// 把各部分接到一个外壳上。应用用 `index.ts` 的单例；测试用假外壳另建。
import { accentColor } from "nsh";
import type { Bridge } from "../bridge";
import { Appearance } from "./appearance";
import type { DevicePrefs } from "./devicePrefs";
import { Downloads } from "./downloads";
import { Hosts } from "./hosts";
import { HostUpdates } from "./hostUpdate";
import { Sessions } from "./session";
import type { SettingsAccess } from "./settings";
import { Drafts, RecentSearches } from "./uiState";

export interface Store {
  readonly session: Sessions;
  readonly hosts: Hosts;
  readonly hostUpdate: HostUpdates;
  /** 当前主机的设置；切换主机后自动换成新主机的。 */
  readonly settings: SettingsAccess;
  readonly appearance: Appearance;
  readonly downloads: Downloads;
  readonly drafts: Drafts;
  readonly recentSearches: RecentSearches;
}

export function createStore(source: Bridge, prefs: DevicePrefs): Store {
  const hosts: Hosts = new Hosts(source, {
    currentId: () => session.hostId(),
    onCredentials: (hostId) => session.reconnect(hostId),
  });
  const session: Sessions = new Sessions(source, hosts, (hostId, error) => {
    hosts.setFailure(hostId, error);
    hostUpdate.sessionResult(hostId, error);
  });
  const hostUpdate: HostUpdates = new HostUpdates(source, (hostId) => session.probe(hostId));
  return {
    session,
    hosts,
    hostUpdate,
    settings: currentSettings(session),
    // 别的平台上这是用户在系统设置里选的颜色，与壁纸无关。
    appearance: new Appearance(session, prefs, () => (source.launch.platform === "android" ? accentColor() : null)),
    downloads: new Downloads(session, prefs),
    drafts: new Drafts(source, prefs),
    recentSearches: new RecentSearches(prefs),
  };
}

function currentSettings(session: Sessions): SettingsAccess {
  const current = () => session.current().settings;
  return {
    value: (key) => current().value(key),
    flag: (key) => current().flag(key),
    number: (key) => current().number(key),
    text: (key) => current().text(key),
    error: (key) => current().error(key),
    clearErrors: () => current().clearErrors(),
    set: (key, value) => current().set(key, value),
    flush: () => current().flush(),
    writer: (factory) => current().writer(factory),
  };
}
