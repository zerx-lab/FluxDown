// 插件的页面脚本在这部手机的内置浏览器里运行，由浏览器域（仅 Android）登记进来；没有登记时插件页不给开关。
import type { JSX } from "nsh";
import type { PluginDto } from "../../../shared/protocol";

export interface PhonePageScripts {
  /** 「页面脚本」一节末尾的开关；只给本机上的插件。 */
  Control(props: { plugin: PluginDto }): JSX.Element;
  /** 本机上的插件卸载了：撤销同意并删掉它存的数据。 */
  forget(identity: string): Promise<void>;
}

let registered: PhonePageScripts | null = null;

export function providePhonePageScripts(scripts: PhonePageScripts): void {
  registered = scripts;
}

export const phonePageScripts = (): PhonePageScripts | null => registered;
