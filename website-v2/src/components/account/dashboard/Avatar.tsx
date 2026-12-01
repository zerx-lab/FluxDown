import { useState } from "react";
import { firstGrapheme } from "./format";

/**
 * 圆形头像：有 `url` 时图片叠在首字母上（cover 裁切），加载中 / 失败 / 无地址都只露首字母，不出现裂图。
 * 地址变了（换头像）重新走一遍加载，所以以 `url` 作 key 重置状态。
 */
export default function Avatar({ url, name, className = "size-14 text-xl" }: { url: string | null; name: string; className?: string }) {
  return (
    <span
      aria-hidden
      className={`relative grid shrink-0 place-items-center overflow-hidden rounded-full bg-accent-soft font-semibold text-accent-ink ${className}`}
    >
      {firstGrapheme(name)}
      {url && <AvatarImage key={url} url={url} />}
    </span>
  );
}

function AvatarImage({ url }: { url: string }) {
  const [status, setStatus] = useState<"loading" | "loaded" | "failed">("loading");
  if (status === "failed") return null;
  return (
    <img
      src={url}
      alt=""
      decoding="async"
      referrerPolicy="no-referrer"
      onLoad={() => setStatus("loaded")}
      onError={() => setStatus("failed")}
      className={`absolute inset-0 size-full object-cover ${status === "loaded" ? "" : "opacity-0"}`}
    />
  );
}
