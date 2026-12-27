// 批量添加与下发共用的条目。
import type { CaptureRequest } from "../../../bridge";
import type { CreateTaskRequest } from "../../../shared/protocol";
import type { FormSeed } from "../form";
import type { OptionId } from "../options/model";

/** 提交时的整份表单，没有添加的放回时照它恢复。含 Cookie 与密码，只在内存里。 */
export interface BatchOrigin {
  /** 外部唤起的内容；改发别处之前要按它确认。 */
  capture: CaptureRequest | null;
  /** 不含一起提交的文件，它们的结果另外处理。 */
  seed: FormSeed;
  /** 应用重启后没能找回的选项。 */
  lost: readonly OptionId[];
}

/** 一个链接；`link` 是放回输入框的写法，可能带 `out=`、`checksum=` 行，不含请求头与 Cookie。 */
export interface BatchLink {
  /** 表单里的链接，不重复。 */
  key: string;
  link: string;
}

/** 除链接、文件名、校验值与两个提示外，同一批各条的选项相同。 */
export interface BatchItem extends BatchLink {
  request: CreateTaskRequest;
  hlsHint?: boolean;
  nameIsHint?: boolean;
  /** 按主机的分类规则决定目录，`request.saveDir` 是没有命中时的目录。 */
  routed?: boolean;
}
