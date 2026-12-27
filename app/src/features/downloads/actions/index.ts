// 任务动作。其他页面只经登记表使用，不引用这里。
export {
  canPauseAll,
  canResumeAll,
  clearFinished,
  deleteTasks,
  otherHost,
  pauseAll,
  pauseGroup,
  pauseTasks,
  resumeAll,
  resumeGroup,
  resumeTasks,
  retryGroup,
} from "./commands";
export { registerTaskActions } from "./entries";
export { copyText } from "./files";
export { report, tally } from "./outcome";
export { replacementOf } from "./replacements";
export { askToDelete } from "./remove";
export { resumable, stateOf } from "./rules";
