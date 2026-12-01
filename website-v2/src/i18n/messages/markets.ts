import { defineMessages } from "../define";

/** 插件市场 `/plugins/` 与主题市场 `/themes/` 文案。 */
export const markets = defineMessages("markets", {
  en: {
    common: {
      search: "Search",
      clear: "Clear search",
      close: "Close",
      retryHint: "Please try again later or open the repository directly.",
      results: (n: number) => (n === 1 ? "1 result" : `${n} results`),
      repository: "Repository",
    },
    plugins: {
      metaTitle: "Plugin Market — FluxDown",
      metaDescription:
        "Browse the FluxDown plugin market. Discover resolver and hook plugins, review their permissions, and track every version's change history.",
      eyebrow: "Plugin market",
      title: "Plugins for the <em>engine</em>",
      lede:
        "Link resolvers and event hooks published to an open Git index. Review what each plugin does and which permissions it asks for, and trace every version back to its commit. Install them in the desktop app under Settings → Extensions → Plugins → Market.",
      submitCta: "Publish a plugin",
      searchPlaceholder: "Search plugins, authors, tags…",
      filterLabel: "Filter plugins",
      empty: "No plugins match your search.",
      loadError: "Failed to load the plugin index.",
      filter: { all: "All", resolver: "Resolver" },
      versions: (n: number) => (n === 1 ? "1 version" : `${n} versions`),
      permission: {
        ffmpeg: "Runs the resolved ffmpeg/ffprobe on produced files",
        ytdlp: "Runs the resolved yt-dlp during resolve or hooks",
      },
      yanked: { deprecated: "Deprecated", vulnerable: "Vulnerable", malicious: "Malicious" },
      unknownAuthor: "unknown",
      detail: {
        author: "Author",
        minApp: "Min app version",
        homepage: "Homepage",
        permissions: "Permissions",
        install: "Install",
        installHint: (id: string) =>
          `Open FluxDown → Settings → Extensions → Plugins → Market and search for ${id}. FluxDown downloads the package and verifies it by content hash before installing.`,
        history: "Version history",
        viewCommits: "View commit history",
        latest: "Latest",
        download: "Download .fxplug",
        copyId: "Copy plugin ID",
        copied: "Copied",
      },
      howTo: {
        eyebrow: "How it works",
        title: "An open index, pinned by hash",
        step1:
          "Every plugin is a small sandboxed JavaScript program — a link resolver or an event hook. The market is an open Git index that lists them; no account is needed to browse or install.",
        step2:
          "In the FluxDown desktop app, open Settings → Extensions → Plugins → Market to browse and install in one click. The app pins each package by its sha256 content hash.",
        step3: "Want to publish your own plugin? Read the publishing guide, then open a pull request.",
        guideLink: "Publishing guide",
      },
    },
    themes: {
      metaTitle: "Theme Market — FluxDown",
      metaDescription:
        "Browse community themes for FluxDown, shared from the desktop app and reviewed before they go public. Preview the color palette, install in one click from the app, or download the theme JSON.",
      eyebrow: "Theme market",
      title: "Community <em>themes</em>",
      lede:
        "Color schemes shared by the community for the native FluxDown client. Install one in a click from the desktop app, or download the theme JSON and open it in the Theme Builder.",
      submitCta: "How to share a theme",
      builderCta: "Open Theme Builder",
      searchPlaceholder: "Search themes, authors, tags…",
      cloudHint:
        "In the FluxDown desktop app, open Settings → Appearance → Cloud themes to install a theme in one click. Share your own custom theme from the same place — it goes public after review.",
      mode: { dark: "Dark", light: "Light" },
      palette: "Token palette",
      download: "Download JSON",
      openInEditor: "Open in editor",
      openInEditorTitle: (name: string) => `Open ${name} in the Theme Builder`,
      loadError: "Failed to load the theme list.",
      loadErrorHint: "Please try again later.",
      empty: "No themes match your search.",
      howTo: {
        eyebrow: "How to use",
        title: "Three steps to a new look",
        step1: "Open FluxDown → Settings → Appearance → Cloud themes and install a theme in one click — or download its JSON here and import it under Appearance.",
        step2: "Made your own theme? Share it from the same page. It is submitted for review.",
        step3: "Once a maintainer approves it, the theme goes public here and in every FluxDown app. Read the guide for details.",
        guideLink: "Sharing guide",
      },
    },
  },
  zh: {
    common: {
      search: "搜索",
      clear: "清除搜索",
      close: "关闭",
      retryHint: "请稍后重试，或直接访问仓库。",
      results: (n: number) => `${n} 个结果`,
      repository: "仓库",
    },
    plugins: {
      metaTitle: "插件市场 — FluxDown",
      metaDescription:
        "浏览 FluxDown 插件市场：发现链接解析器与事件钩子插件，查看权限授权，并追踪每个版本的变更历史。",
      eyebrow: "插件市场",
      title: "为<em>引擎</em>扩展能力",
      lede:
        "链接解析器与事件钩子，发布在一份开放的 Git 索引中。查看每个插件的用途与所需权限，并把每个版本追溯到对应提交。在桌面客户端「设置 → 扩展 → 插件 → 市场」中安装。",
      submitCta: "发布插件",
      searchPlaceholder: "搜索插件、作者、标签…",
      filterLabel: "筛选插件",
      empty: "没有匹配的插件。",
      loadError: "插件索引加载失败。",
      filter: { all: "全部", resolver: "解析器" },
      versions: (n: number) => `${n} 个版本`,
      permission: {
        ffmpeg: "对产物文件运行解析到的 ffmpeg/ffprobe",
        ytdlp: "在解析或钩子中运行解析到的 yt-dlp",
      },
      yanked: { deprecated: "已弃用", vulnerable: "存在漏洞", malicious: "恶意插件" },
      unknownAuthor: "未知",
      detail: {
        author: "作者",
        minApp: "最低版本",
        homepage: "主页",
        permissions: "权限",
        install: "安装",
        installHint: (id: string) =>
          `在 FluxDown 客户端打开「设置 → 扩展 → 插件 → 市场」，搜索 ${id} 即可安装。FluxDown 会先下载并用内容哈希校验插件包，再执行安装。`,
        history: "版本历史",
        viewCommits: "查看提交历史",
        latest: "最新",
        download: "下载 .fxplug",
        copyId: "复制插件 ID",
        copied: "已复制",
      },
      howTo: {
        eyebrow: "运作方式",
        title: "开放索引，哈希钉住",
        step1:
          "每个插件都是一段沙箱化的小型 JavaScript 程序——链接解析器或事件钩子。市场是一份开放的 Git 索引，浏览和安装都无需账号。",
        step2:
          "在 FluxDown 桌面客户端打开「设置 → 扩展 → 插件 → 市场」即可浏览并一键安装；客户端用 sha256 内容哈希钉住每个插件包。",
        step3: "想发布自己的插件？先阅读发布指南，再提交 Pull Request。",
        guideLink: "发布指南",
      },
    },
    themes: {
      metaTitle: "主题市场 — FluxDown",
      metaDescription:
        "浏览 FluxDown 社区主题：由桌面客户端分享、审核通过后公开。预览配色，在客户端一键安装，或下载主题 JSON。",
      eyebrow: "主题市场",
      title: "社区<em>主题</em>",
      lede: "社区为原生 FluxDown 客户端分享的配色方案。在桌面客户端一键安装，或下载主题 JSON 后在主题构建器中打开。",
      submitCta: "如何分享主题",
      builderCta: "打开主题构建器",
      searchPlaceholder: "搜索主题、作者、标签…",
      cloudHint:
        "在 FluxDown 桌面端「设置 → 外观 → 云端主题」可一键安装；自定义主题也可在同一处分享，审核通过后公开。",
      mode: { dark: "暗色", light: "亮色" },
      palette: "Token 调色板",
      download: "下载 JSON",
      openInEditor: "在编辑器中打开",
      openInEditorTitle: (name: string) => `在主题构建器中打开 ${name}`,
      loadError: "主题列表加载失败。",
      loadErrorHint: "请稍后重试。",
      empty: "没有匹配的主题。",
      howTo: {
        eyebrow: "使用方法",
        title: "三步换上新外观",
        step1: "打开 FluxDown → 设置 → 外观 → 云端主题，一键安装；也可以在这里下载主题 JSON，再到「外观」中导入。",
        step2: "做了自己的主题？在同一页面分享，它会提交审核。",
        step3: "维护者审核通过后，主题会公开到这里和所有 FluxDown 客户端。详见分享指南。",
        guideLink: "分享指南",
      },
    },
  },
});
