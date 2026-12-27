// 保存目录一行：显示现在的目录，点按选择，可以清除回到跟随的设置。
import type { JSX } from "nsh";
import { t } from "../i18n";
import { IconButton, Row, type RowProps } from "../ui";
import { folderName } from "./folderName";
import { FolderSheet } from "./FolderSheet";
import { type FolderHost, useFolderPicker } from "./folderPicker";

export interface FolderRowProps extends Pick<RowProps, "title" | "readOnly" | "testID"> {
  /** 现在的目录；空串表示没有单独设置。 */
  value: string;
  /** 选好或清除（空串）后调用；与现在相同时不调用。 */
  onChange: (path: string) => void;
  /** 没有单独设置时跟随什么，如「跟随全局」；给出后可以清除。 */
  inherit?: string;
  /** 保存失败的原因；没选成的原因由这一行自己写。 */
  error?: string | null;
  /** 见 `useFolderPicker`。 */
  host?: FolderHost | null;
}

export function FolderRow(props: FolderRowProps): JSX.Element {
  const change = (path: string) => {
    if (path !== props.value) props.onChange(path);
  };
  const picker = useFolderPicker({ value: () => props.value, onPick: change, host: () => props.host });
  return (
    <>
      <Row
        title={props.title}
        description={folderName(props.value) || props.inherit || t("selectSaveDir")}
        error={picker.error() ?? props.error}
        readOnly={props.readOnly}
        busy={picker.busy()}
        onPress={picker.open}
        control={
          <If when={props.inherit !== undefined && props.value !== "" && !props.readOnly}>
            <IconButton icon="x" tone="muted" label={`${props.title}: ${props.inherit}`} onPress={() => change("")} testID={props.testID && `${props.testID}-clear`} />
          </If>
        }
        testID={props.testID}
      />
      <FolderSheet picker={picker} />
    </>
  );
}
