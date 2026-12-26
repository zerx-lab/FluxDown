# 房间素材来源与授权

|文件|来源|授权|
|---|---|---|
|`hero.glb` 的角色|pixiv VRoid Studio 样例 [`HairSample_Male`](https://vroid.pixiv.help/hc/en-us/articles/4402614652569-Do-VRoid-Studio-s-sample-models-come-with-conditions-of-use)，卫衣重新染色并加上 FluxDown 标志|CC0 1.0|
|`hero.glb` 的动作|[Microsoft Rocketbox](https://github.com/microsoft/Microsoft-Rocketbox) 的坐姿、发短信、挥手等动捕片段，重定向到上面的骨架|MIT，全文见下|
|`cat.glb`|[Grab3D Maine Coon Cat](https://grab3d.com/models/animals/maine-coon-cat/)：只取骨架与走、跑两段动作；外形为本项目重新塑形|CC0 1.0|
|`cardboard_box_01.glb`，`room.glb` 里的台灯、架子、矮柜、书、收音机、笔记本、手柄、相框、抱枕、单椅、藤篮、挂钟、吊灯与盆栽|[Poly Haven](https://polyhaven.com)|CC0 1.0|
|`*_c.webp`、`*_n.webp` 墙面、地板、木纹与织物|Poly Haven|CC0 1.0|
|`city.webp`|Poly Haven [`shanghai_bund`](https://polyhaven.com/a/shanghai_bund)|CC0 1.0|
|`room.glb` 里的墙体、窗、桌椅、显示器、键盘、门与线缆，眼镜与耳机（`engine/gear.ts`）|本项目建模|随仓库|
|`lm_*.webp`、`light-peaks.json`|本项目用 Blender Cycles 烘焙|随仓库|

所有颜色贴图都经过手绘化处理（Kuwahara 滤波加饱和度），与赛璐珞着色配套；新增贴图也要做同样处理。

`*_n.webp` 的红绿通道是法线 xy，蓝通道是粗糙度。`lm_*.webp` 是各组光的平方根编码强度，乘以 `light-peaks.json` 里的上限还原。

## Microsoft Rocketbox

MIT License

Copyright (c) Microsoft Corporation.

Permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated documentation files (the "Software"), to deal in the Software without restriction, including without limitation the rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to permit persons to whom the Software is furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
