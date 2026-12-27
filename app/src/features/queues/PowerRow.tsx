// 全部任务完成后让主机关机或睡眠。协议只有整台主机一份，不分队列，执行一次即失效。
import type { JSX } from "nsh";
import { signal } from "nsh";
import { Haptics } from "nsh/mobile";
import { LOCAL_HOST_ID } from "../../bridge";
import { fmt, t } from "../../i18n";
import { confirm, reasonOf, toast } from "../../shell";
import { agentField, hosts, session } from "../../store";
import { Row, SelectSheet } from "../../ui";

const DELAY_MINUTES = 5;

const ACTIONS = ["shutdown", "sleep"] as const;
type Choice = (typeof ACTIONS)[number] | "none";

const actionLabel = (choice: Choice): string =>
  t(choice === "none" ? "appQueuePowerNone" : choice === "sleep" ? "powerActionSleep" : "powerActionShutdown");

export function PowerRow(): JSX.Element {
  const choosing = signal(false);
  const busy = signal(false);
  const isLocal = () => session.hostId() === LOCAL_HOST_ID;
  const armed = (): Choice | "quit" => {
    const power = agentField("power");
    return typeof power?.armedDelaySecs === "number" ? (power.action ?? "shutdown") : "none";
  };
  const value = () => {
    const current = armed();
    return current === "quit" ? t("powerActionQuit") : actionLabel(current);
  };
  const description = () => {
    if (isLocal()) return t("appQueuePowerLocal");
    const current = armed();
    if (current === "none") return undefined;
    const left = agentField("power")?.countdownRemainingSecs;
    if (typeof left !== "number" || current === "quit") return t("appQueuePowerWaiting");
    return t(current === "sleep" ? "sleepCountdown" : "shutdownCountdown", { time: fmt.duration(left) });
  };

  const choose = async (choice: Choice) => {
    if (choice === armed()) return;
    const { power } = session.rpc.agent;
    const host = hosts.name(session.hostId());
    if (choice !== "none") {
      const answer = await confirm({
        title: t("appQueuePowerConfirm", { host, action: actionLabel(choice) }),
        message: t("appQueuePowerConfirmMessage", { m: DELAY_MINUTES }),
        actions: [{ id: "arm", label: actionLabel(choice), destructive: true }],
      });
      if (answer === null) return;
    }
    busy.set(true);
    try {
      if (choice === "none") await power.disarm();
      else if (!(await power.arm({ delaySecs: DELAY_MINUTES * 60, action: choice })).armed) {
        toast.show({ tone: "error", text: t("powerArmRejected") });
      }
    } catch (error) {
      Haptics.notification("error");
      toast.show({ tone: "error", text: reasonOf(error, host) });
    } finally {
      busy.set(false);
    }
  };

  return (
    <>
      <Row
        title={t("appQueuePowerTitle")}
        description={description()}
        value={isLocal() ? undefined : value()}
        accessory="menu"
        busy={busy()}
        readOnly={isLocal() || session.readonly()}
        onPress={() => choosing.set(true)}
        testID="queue-power"
      />
      <SelectSheet
        open={choosing()}
        onClose={() => choosing.set(false)}
        title={t("appQueuePowerTitle")}
        description={hosts.name(session.hostId())}
        options={(["none", ...ACTIONS] as const).map((key) => ({ key, label: actionLabel(key) }))}
        selected={armed() as Choice}
        onSelect={(choice) => void choose(choice)}
      />
    </>
  );
}
