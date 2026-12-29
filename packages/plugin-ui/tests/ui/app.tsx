// 触屏与窄屏适配的测试界面。
import { mount, Text, View } from "nsh";
import { Button, Checkbox, DataTable } from "../../src/ui";

function App() {
  return (
    <View style={{ padding: 16, gap: 8 }}>
      <Button testID="small" label="小按钮" size="sm" onPress={() => {}} />
      <View style={{ flexDirection: "row", justifyContent: "flex-end" }}>
        <Button testID="long" label={"很长的按钮文字".repeat(10)} size="sm" onPress={() => {}} />
      </View>
      <Checkbox testID="check" checked accessibilityLabel="勾选" onChange={() => {}} />
      <DataTable
        testID="table"
        accessibilityLabel="文件"
        columns={[
          { key: "name", title: "名称" },
          { key: "size", title: "大小", width: 80 },
          { key: "state", title: "状态", width: 80 },
        ]}
        rows={[{ id: "1", name: "a.iso", size: "1 GB", state: "完成" }]}
        rowKey={(row) => row.id}
        cell={(row, column, stacked) => (
          <Text testID={`${column().key}-${stacked ? "card" : "row"}`}>{row()[column().key as "name"]}</Text>
        )}
        actions={{ width: 150, render: () => <Button label="删除" size="sm" onPress={() => {}} /> }}
      />
    </View>
  );
}

mount(() => <App />);
