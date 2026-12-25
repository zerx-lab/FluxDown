// 单选列表里的一项：选中的画勾。
import type { JSX } from "nsh";
import { Row } from "../../../ui";

export interface ChoiceRowProps {
  title: string;
  description?: string;
  selected: boolean;
  onSelect: () => void;
  readOnly?: boolean;
  testID?: string;
}

export function ChoiceRow(props: ChoiceRowProps): JSX.Element {
  return (
    <Row
      title={props.title}
      description={props.description}
      accessory="none"
      readOnly={props.readOnly}
      selected={props.selected}
      onPress={props.onSelect}
      testID={props.testID}
    />
  );
}
