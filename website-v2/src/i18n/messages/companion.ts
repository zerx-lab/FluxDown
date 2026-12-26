import { defineMessages } from "../define";

/** 首页粒子猫与它带出的引导画面(左:工作看板,右:开发者的房间)。 */
export const companion = defineMessages("companion", {
  en: {
    hint: "Click me, I'll show you around",
    open: "Let the cat show you around",
    title: "Where to?",
    close: "Close",
    stay: "Stop following me",
    follow: "Follow my cursor",
    keys: "to choose",
    activity: {
      label: "Workboard",
      title: "See what's being built",
      desc: "Commits, builds and pull requests from the last 30 days. Each tower is one day.",
      cta: "Open the workboard",
      live: (commits: string, streak: string) => `${commits} commits in 30 days, ${streak}-day streak`,
    },
    room: {
      label: "The room",
      title: "Come inside",
      desc: "Walk into the room where FluxDown is written. The cat lives here.",
      cta: "Enter the room",
    },
  },
  zh: {
    hint: "点我，带你逛逛",
    open: "让小猫带你逛逛",
    title: "想去哪儿？",
    close: "关闭",
    stay: "别跟着我了",
    follow: "跟着我的鼠标",
    keys: "选择",
    activity: {
      label: "工作看板",
      title: "看看最近在忙什么",
      desc: "近 30 天的提交、构建和 PR 都在这儿。一栋楼就是一天。",
      cta: "打开工作看板",
      live: (commits: string, streak: string) => `近 30 天 ${commits} 次提交，连续 ${streak} 天`,
    },
    room: {
      label: "开发者的房间",
      title: "进屋坐坐",
      desc: "走进写 FluxDown 的那间屋子，小猫就住在这儿。",
      cta: "进屋看看",
    },
  },
});
