// 文件名里的编号范围，如 `f[1-20].zip`：判断一个链接是不是同一批里的。

export interface Series {
  /** 含完整的协议与主机，所以不会认到别的网站上。 */
  prefix: string;
  suffix: string;
}

const RANGE = /^([a-z][a-z0-9+.-]*:\/\/[^/?#]+\/(?:[^?#]*\/)?[^/?#[\]]*)\[[0-9]+-[0-9]+\]([^/?#[\]]*(?:[?#].*)?)$/i;
const NUMBER = /^(?:[0-9]+|\[[0-9]+-[0-9]+\])$/;

/** 没有编号范围时为 null。 */
export function seriesOf(url: string): Series | null {
  const found = RANGE.exec(url);
  return found === null ? null : { prefix: found[1]!, suffix: found[2]! };
}

/** 只有编号不同；范围改大改小、展开前后都算。 */
export const isInSeries = ({ prefix, suffix }: Series, url: string): boolean =>
  url.startsWith(prefix) && url.endsWith(suffix) && NUMBER.test(url.slice(prefix.length, url.length - suffix.length));
