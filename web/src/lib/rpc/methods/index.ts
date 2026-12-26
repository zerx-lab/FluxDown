// 类型化 RPC 方法包装器：`rpc.<service>.<group>.<method>(params)`，与 wire 方法名一一对应。
// 各服务的方法表是纯工厂（NSH 端共用），这里绑定 Web 的单例连接。

import { call } from '../client';
import { createAgentMethods } from './agent';
import { createDaemonMethods } from './daemon';
import { createSystemMethods } from './system';

export const rpc = {
  system: createSystemMethods(call),
  daemon: createDaemonMethods(call),
  agent: createAgentMethods(call),
};
