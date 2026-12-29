// `main.ts` 与界面共用的数据形状。

export type Target = "mp3" | "mp4";

export interface Job {
  id: number;
  /** 输入文件名。 */
  source: string;
  /** 输出文件名。 */
  output: string;
  state: "running" | "done" | "failed";
  /** 失败时工具给出的最后一行说明。 */
  message: string;
}

export interface FinishedMedia {
  taskId: string;
  name: string;
}

export interface Format {
  id: string;
  /** 如 `1080p · mp4 · 24.5 MB`。 */
  label: string;
}

/** 一次网页解析。 */
export interface Lookup {
  state: "running" | "done" | "failed";
  url: string;
  title: string;
  formats: Format[];
  message: string;
}

/** 只读内存，界面可以频繁取。 */
export interface Progress {
  jobs: Job[];
  lookup: Lookup | null;
  /** 从这里发起、还没结束的下载数。 */
  downloads: number;
}

export interface State extends Progress {
  ffmpeg: boolean;
  ytdlp: boolean;
  media: FinishedMedia[];
}
