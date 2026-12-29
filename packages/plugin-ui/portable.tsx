// 可移植视图渲染应用的入口：宿主经 NSH host 通道推帧、收事件。
import { host, mount } from "nsh";
import { PortableApp } from "./src/portable/App";
import type { PortableBridge } from "./src/portable/bridge";

mount(() => <PortableApp bridge={host as unknown as PortableBridge} />);
