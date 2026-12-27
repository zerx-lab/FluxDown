// 用到主机设置的界面的外层：属于打开时的那台主机，换主机后重建。
import type { JSX } from "nsh";
import { untracked } from "nsh";
import { HostScoped, HostUnreached, usePageHost, usePageLeave } from "../../shell";
import { session } from "../../store";
import { Page } from "../../ui";

/** 从没连上过当前主机：读到的只有默认值，不能当成它的设置。 */
export const hostUnknown = (): boolean => session.hello() === null;

/** 一页里存在当前主机上的部分；整页都是时用 `HostSettings`。 */
export function HostPart(props: { children: () => JSX.Element }): JSX.Element {
  return <HostScoped>{() => <Fresh content={props.children} />}</HostScoped>;
}

/** 没保存成功的原因只在这次打开期间有用。 */
function Fresh(props: { content: () => JSX.Element }): JSX.Element {
  const { settings } = usePageHost();
  usePageLeave("settings-errors", () => settings.clearErrors());
  return untracked(() => props.content)();
}

export function HostSettings(props: { title: string; children: () => JSX.Element }): JSX.Element {
  return <HostPart>{() => <HostContent title={props.title} content={props.children} />}</HostPart>;
}

function HostContent(props: { title: string; content: () => JSX.Element }): JSX.Element {
  const { data } = usePageHost();
  return (
    <If
      when={data.hello() !== null}
      else={
        <Page title={props.title} variant="pushed">
          <HostUnreached />
        </Page>
      }
    >
      {props.content()}
    </If>
  );
}
