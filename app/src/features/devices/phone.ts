// 这部手机自己的引擎：账号、配对名册、可下发的设备都看它，与当前管理哪台主机无关。
import { LOCAL_HOST_ID } from "../../bridge";
import { type HostLink, useHostLink } from "./link";

export type Phone = HostLink;

/** 组件体内调用。 */
export const usePhone = (active: () => boolean): Phone => useHostLink(() => LOCAL_HOST_ID, active);
