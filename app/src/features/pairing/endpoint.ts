// 用户输入或发现到的地址 -> 保存主机用的地址。规则同主机侧：没写协议按 http；端口缺省 http 17800、https 443；
// 反向代理的路径前缀保留，`/rpc`、查询串与片段去掉。

export interface Endpoint {
  /** `http(s)://host:port[/前缀]`。 */
  endpoint: string;
  /** 不含端口的主机，IPv6 带方括号。 */
  host: string;
  /** 明文 HTTP。 */
  cleartext: boolean;
}

const HOST = String.raw`\[[0-9a-f:.]+\]|[a-z0-9_](?:[a-z0-9_.-]*[a-z0-9_])?`;
const ADDRESS = new RegExp(`^(?:(https?|wss?)://)?(${HOST})(?::(\\d{1,5}))?(/[^\\s?#]*)?(?:[?#]\\S*)?$`, "i");
const BARE_IPV6 = /^[0-9a-f]*:[0-9a-f]*:[0-9a-f:.]*$/i;

/** 写法不对时为 null。 */
export function parseEndpoint(input: string): Endpoint | null {
  const text = input.trim();
  const match = ADDRESS.exec(BARE_IPV6.test(text) ? `[${text}]` : text);
  if (match === null) return null;
  const [, scheme = "http", host = "", portText, path = ""] = match;
  const secure = /^(https|wss)$/i.test(scheme);
  const port = portText === undefined ? (secure ? 443 : 17800) : Number(portText);
  if (port < 1 || port > 65535) return null;
  const prefix = path.replace(/\/+$/, "").replace(/\/rpc$/, "");
  return { endpoint: `${secure ? "https" : "http"}://${host}:${port}${prefix}`, host, cleartext: !secure };
}
