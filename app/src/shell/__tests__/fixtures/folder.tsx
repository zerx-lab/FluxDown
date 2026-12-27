// 测试用界面：一行保存目录；一个能改投目标的表单。
import type { JSX } from "nsh";
import { signal } from "nsh";
import { LOCAL_HOST_ID } from "../../../bridge";
import { session } from "../../../store";
import { Button, Page, Section, Text } from "../../../ui";
import { type FolderHost, FolderRow, registerTab, useFolderPicker } from "../..";
import { boot } from "../../boot";

const folder = signal("");

/** 用最近的目录，还在确认能不能写就改投另一台主机。 */
function Retarget(): JSX.Element {
  const target = signal<FolderHost>({ hostId: LOCAL_HOST_ID, rpc: session.rpc });
  const picker = useFolderPicker({ value: () => "", onPick: (path) => folder.set(path), host: () => target() });
  return (
    <Button
      label="改用 Movies 并改投 NAS"
      onPress={() => {
        picker.use("/storage/emulated/0/Movies");
        target.set({ hostId: "nas", rpc: session.rpc });
      }}
    />
  );
}

registerTab("downloads", {
  page: () => (
    <Page title="下载页">
      <Text>{`目录 [${folder()}]`}</Text>
      <Section>
        <FolderRow title="保存目录" value={folder()} onChange={(path) => folder.set(path)} inherit="跟随全局" testID="folder" />
      </Section>
      <Retarget />
    </Page>
  ),
});

void boot();
