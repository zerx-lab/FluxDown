/**
 * 他显示器上的终端:坐下来就能真的打字。命令读仓库数据、控制房间;纯逻辑,不碰画布。
 * 终端输出保持英文,与真实命令行一致。
 */
import type { RoomFrame, RoomPayload } from "@/lib/room";

/** 屋里就能完成的动作 */
type Inside = "lamp" | "pendant" | "strip" | "curtain" | "cat" | "storm" | "tidy" | "scatter";
/** 需要界面配合的动作 */
export type OutsideAction = { do: "wave" } | { do: "stand" } | { do: "sound" } | { do: "open"; url: string };
export type RoomAction = { do: Inside } | OutsideAction;

export interface Line {
  text: string;
  tone?: "dim" | "ok" | "warn" | "accent";
}

export const PROMPT = "fluxdown % ";
const MAX_LINES = 200;
const MAX_INPUT = 120;
/** 列表一次最多几行 */
const MAX_ROWS = 9;

const COMMANDS: readonly (readonly [string, string])[] = [
  ["status", "what the repository is doing now"],
  ["issues [word]", "newest open issues"],
  ["prs", "open pull requests"],
  ["runs", "GitHub Actions in progress"],
  ["log", "the last commit"],
  ["open <number>", "open an issue or pull request"],
  ["lamp | light | strip | curtain", "switch things in this room"],
  ["cat | wave | storm | tidy", "find out"],
  ["download", "get FluxDown"],
  ["clear, exit", "wipe the screen, stand up"],
];

type Device = Exclude<RoomAction["do"], "open" | "stand">;
const DEVICE: ReadonlyMap<string, Device> = new Map<string, Device>([
  ["lamp", "lamp"],
  ["light", "pendant"],
  ["strip", "strip"],
  ["curtain", "curtain"],
  ["curtains", "curtain"],
  ["cat", "cat"],
  ["wave", "wave"],
  ["hi", "wave"],
  ["hello", "wave"],
  ["storm", "storm"],
  ["tidy", "tidy"],
  ["mess", "scatter"],
  ["music", "sound"],
  ["sound", "sound"],
]);
const REPLY: Record<Device, string> = {
  lamp: "click",
  pendant: "click, somewhere above you",
  strip: "next color",
  curtain: "mind the plant",
  cat: "psst psst psst",
  wave: "he heard you",
  storm: "sorry about your desk",
  tidy: "filed by nobody in particular",
  scatter: "back to normal",
  sound: "same room, different volume",
};

export class Terminal {
  readonly lines: Line[] = [];
  input = "";
  /** 输入法正在拼的字,还没上屏 */
  composing = "";
  private readonly history: string[] = [];
  private cursor = 0;

  constructor(
    private readonly data: () => { payload: RoomPayload; frame: RoomFrame },
    private readonly act: (action: RoomAction) => void,
  ) {
    this.greet();
  }

  private greet(): void {
    this.print("You are in his chair now. Type help.", "dim");
  }

  private print(text: string, tone?: Line["tone"]): void {
    this.lines.push({ text, tone });
    if (this.lines.length > MAX_LINES) this.lines.splice(0, this.lines.length - MAX_LINES);
  }

  /** 列表没列完时说明还剩多少、去哪里看。 */
  private printRest(total: number, hint: string): void {
    if (total > MAX_ROWS) this.print(`  ${total - MAX_ROWS} more. ${hint}`, "dim");
  }

  /** 返回是否消费了该按键。 */
  key(key: string): boolean {
    if (key === "Enter") this.submit();
    else if (key === "Backspace") this.input = this.input.slice(0, -1);
    else if (key === "ArrowUp" || key === "ArrowDown") {
      this.cursor = Math.min(this.history.length, Math.max(0, this.cursor + (key === "ArrowUp" ? -1 : 1)));
      this.input = this.history[this.cursor] ?? "";
    } else if ([...key].length === 1 && this.input.length < MAX_INPUT) this.input += key;
    else return false;
    return true;
  }

  submit(): void {
    const raw = this.input.trim();
    this.print(PROMPT + this.input);
    this.input = "";
    this.composing = "";
    if (!raw) return;
    this.history.push(raw);
    this.cursor = this.history.length;
    this.run(raw);
  }

  private run(raw: string): void {
    const [name, ...rest] = raw.toLowerCase().split(/\s+/);
    const argument = rest.join(" ");
    const { payload, frame } = this.data();
    const { repo } = payload;
    const device = DEVICE.get(name);
    if (device) {
      this.act({ do: device });
      this.print(REPLY[device], "dim");
      return;
    }
    switch (name) {
      case "help":
      case "?":
        for (const [command, about] of COMMANDS) this.print(`  ${command.padEnd(32)}${about}`);
        return;
      case "status":
        this.print(`${repo.name}  ★ ${repo.stars}  forks ${repo.forks}`, "accent");
        this.print(`  ${frame.issues.length} open issues, ${frame.prs.length} open pull requests`);
        this.print(`  ${frame.commitsToday} commits today, ${frame.closed} issues closed in 30 days`);
        if (payload.release) this.print(`  latest release ${payload.release.tag}`, "ok");
        return;
      case "issues": {
        const found = frame.issues.filter((issue) => !argument || issue.title.toLowerCase().includes(argument)).sort((a, b) => b.n - a.n);
        for (const issue of found.slice(0, MAX_ROWS)) this.print(`  #${String(issue.n).padEnd(6)}${issue.kind === "bug" ? "bug   " : issue.kind === "idea" ? "idea  " : "      "}${issue.title}`, issue.kind === "bug" ? "warn" : undefined);
        if (found.length <= MAX_ROWS) this.print(found.length === 0 ? "  nothing matches" : "  open <number> to read one", "dim");
        this.printRest(found.length, "Try: issues <word>");
        return;
      }
      case "prs":
        for (const pr of frame.prs.slice(0, MAX_ROWS)) this.print(`  #${String(pr.n).padEnd(6)}${pr.draft ? "draft " : ""}${pr.title}`);
        if (frame.prs.length === 0) this.print("  no open pull requests", "dim");
        this.printRest(frame.prs.length, `See: ${repo.url}/pulls`);
        return;
      case "runs":
        for (const run of frame.runs.slice(0, MAX_ROWS)) this.print(`  ${run.queued ? "queued " : "running"}  ${run.name}  ${run.title}`, run.queued ? "dim" : "ok");
        if (frame.runs.length === 0) this.print("  nothing is building", "dim");
        this.printRest(frame.runs.length, `See: ${repo.url}/actions`);
        return;
      case "log":
        this.print(payload.lastCommit ? `  ${payload.lastCommit.headline}` : "  no commits in the last 30 days");
        return;
      case "open": {
        const n = Number.parseInt(argument.replace("#", ""), 10);
        const isPr = payload.prs.some((pr) => pr.n === n);
        if (!isPr && !payload.issues.some((issue) => issue.n === n)) this.print(`  no open item #${argument || "?"}`, "warn");
        else {
          this.print(`  opening #${n}`, "dim");
          this.act({ do: "open", url: `${repo.url}/${isPr ? "pull" : "issues"}/${n}` });
        }
        return;
      }
      case "star":
        this.print(`  opening ${repo.url}`, "dim");
        this.act({ do: "open", url: repo.url });
        return;
      case "download":
        this.print("  opening /download/", "dim");
        this.act({ do: "open", url: "/download/" });
        return;
      case "ls":
        this.print("  issues/   pulls/   actions/   coffee/   README.md   cat*");
        return;
      case "pwd":
        this.print(`  /home/dev/${repo.name.split("/").pop() ?? ""}`);
        return;
      case "whoami":
        this.print("  not him, that much is certain", "dim");
        return;
      case "date":
        this.print(`  ${new Date(frame.t + 8 * 3_600_000).toISOString().slice(0, 16).replace("T", " ")} CST`);
        return;
      case "echo":
        this.print(`  ${raw.slice(name.length).trim()}`);
        return;
      case "cd":
        this.print("  you are already where it happens", "dim");
        return;
      case "ifconfig":
      case "ip":
        this.print("  lo0: 127.0.0.1  there is no place like it");
        return;
      case "git":
        if (argument.startsWith("status")) this.run("status");
        else if (argument.startsWith("log")) this.run("log");
        else this.print("  hands off his branch", "warn");
        return;
      case "vim":
      case "vi":
      case "nano":
      case "emacs":
        this.print("  let's not start that conversation", "dim");
        return;
      case "clear":
        this.lines.length = 0;
        return;
      case "exit":
      case "quit":
        this.act({ do: "stand" });
        return;
      case "sudo":
        this.print("  he did not give you the password", "warn");
        return;
      default:
        this.print(`  command not found: ${name}. Type help.`, "warn");
    }
  }
}
