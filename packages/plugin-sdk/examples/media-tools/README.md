# 媒体工具示例插件（fluxdown@media-tools）

把外部组件与插件结合起来的示例，同一份产物用于电脑、网页与手机：

- 用 yt-dlp 解析网页，列出能直接下载的格式，选中后建下载任务。
- 用 FFmpeg 把已完成的任务转成 MP3 或 MP4；编码合适时只换容器，不重新编码。
- 下载列表里已完成任务的菜单有同样的两项转换。

需要 FluxDown 0.6.15，以及主机上装好 FFmpeg 与 yt-dlp。Android 可以在「插件」设置的外部组件里安装；iPhone 与 iPad 不能运行外部组件，请连接电脑或 NAS 使用。

## 结构

|文件|内容|
|---|---|
|`src/main.ts`|常驻脚本：转换与解析在后台进行，命令和界面调用立即返回|
|`src/formats.ts`|文件名、FFmpeg 参数与格式筛选，纯函数|
|`src/ui/media.tsx`|界面，只显示状态|

## 构建与测试

```bash
bun ../../src/cli.ts build   # 产物在 dist/
bun test src/formats.test.ts
nsh test src/ui
```

安装：在应用的插件设置里选择「安装开发目录」，指向 `dist/`。
