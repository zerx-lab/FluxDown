// 当前主机认不认识某个设置键。较旧的主机不认识新键，写入会被拒绝，所以对应的条目不显示。
import { LOCAL_HOST_ID } from "../../../bridge";
import { daemonField, session } from "../../../store";

/** 首个必定认识这个键的协议版本；不在表里的键，能连上的主机都认识。 */
const SINCE: Readonly<Record<string, number>> = {
  proxy_rules: 25,
  hash_after_download: 28,
  hash_algorithm: 28,
  proxy_protocol_http: 30,
  proxy_protocol_ftp: 30,
  proxy_protocol_hls: 30,
  proxy_protocol_dash: 30,
  site_request_headers: 32,
  cdn_crowd_enabled: 33,
  media_output_container: 33,
  site_user_agent_rules: 36,
};

export function hostHas(key: string): boolean {
  // 手机不能把一个下载分到几块网卡上。
  if (key === "multi_nic_enabled") return session.hostId() !== LOCAL_HOST_ID;
  const since = SINCE[key];
  if (since === undefined) return true;
  const version = session.hello()?.protocolVersion;
  // 主机存着这个键就是认识它：版本号没变时加入的键也能认出来。
  return version === undefined || version >= since || daemonField("config")?.values[key] !== undefined;
}
