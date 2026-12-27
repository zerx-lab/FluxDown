// 版面从右到左的手机。无头环境不会只因手机语言是阿拉伯语就镜像，用 `setLocale` 得到真机上的方向。
import { setLocale } from "nsh/i18n";
import "../../../shell/__tests__/fixtures/shell";

setLocale("ar");
