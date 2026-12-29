// 诊断页「链接与文件」：magnet、ed2k 链接与种子文件由哪个应用打开。只有安卓给出这几个键。
import { t } from "../../i18n";
import { type DeviceFacts, type Finding, registerDeviceCheck } from "../settings/app/deviceChecks";

const KINDS = [
  { key: "linkMagnet", name: "magnet:" },
  { key: "linkEd2k", name: "ed2k:" },
  { key: "linkTorrent", name: ".torrent" },
] as const;

function find(facts: DeviceFacts): Finding[] {
  const known = KINDS.flatMap(({ key, name }) => {
    const handler = facts[key];
    return handler === undefined ? [] : [{ name, handler }];
  });
  if (known.length === 0) return [];
  const taken = known.filter(({ handler }) => handler !== "this" && handler !== "ask");
  if (taken.length === 0) {
    const asks = known.some(({ handler }) => handler === "ask");
    return [{ tone: "success", value: t(asks ? "mobileDiagAndLinkAsk" : "mobileDiagLinkDeclared") }];
  }
  const text = ({ name, handler }: (typeof known)[number]) =>
    handler === "missing"
      ? `${name} ${t("mobileDiagLinkMissing")}`
      : `${name} ${t("mobileDiagAndLinkOther")} (${handler})`;
  return [
    {
      tone: "warning",
      value: taken.map(text).join("\n"),
      hint: t("mobileDiagAndLinksHint"),
      fix: { system: "defaultLinks" },
    },
  ];
}

export function register(): void {
  registerDeviceCheck({ id: "links", title: "mobileDiagCheckLinks", find });
}
