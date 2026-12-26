// Android 首次下载前的保存位置引导：默认位置还是应用专属目录时，请用户换一个或明确留用。
import type { JSX } from "nsh";
import { batch, signal, untracked, View } from "nsh";
import { LOCAL_HOST_ID } from "../../../bridge";
import { t } from "../../../i18n";
import { FolderSheet, reasonOf, useFolderPicker } from "../../../shell";
import { hosts, prefs } from "../../../store";
import { Banner, Button, Sheet, Text } from "../../../ui";
import type { NewTaskForm } from "../form";
import { DEFAULT_DIR, GUIDE_DONE, isAppDir, loadStorage, needsFolderGuide, sharedDir, storage } from "./rule";

export interface FolderGuideProps {
  open: boolean;
  form: NewTaskForm;
  /** 选好并保存，或明确留用应用目录：接着提交。 */
  onDone: () => void;
  /** 关掉引导：不提交，表单原样留着。 */
  onCancel: () => void;
}

export function FolderGuide(props: FolderGuideProps): JSX.Element {
  void loadStorage();
  /** 引导正在退场，退完再用推荐的目录或打开选目录的面板，不叠三层。 */
  const leaving = signal<"shared" | "browse" | null>(null);
  const saving = signal(false);
  const failure = signal<string | null>(null);

  const finish = () => {
    void prefs.set(GUIDE_DONE, true);
    // 保存期间引导被关掉时按取消处理，不接着提交。
    if (untracked(() => props.open)) props.onDone();
  };

  const save = async (path: string) => {
    const { form } = props;
    // 选择期间默认目录已在别处改过，不覆盖它。
    if (!untracked(() => needsFolderGuide(form))) return finish();
    const settings = untracked(() => form.target.session())?.settings;
    if (settings === undefined) return failure.set(t("webLoginUnreachable"));
    saving.set(true);
    if (await settings.set(DEFAULT_DIR, path)) {
      // 新的默认值可能还没推送到，或者「记住上次目录」仍指向应用目录：这一次直接写进表单。
      if (untracked(() => isAppDir(form.place().requestDir))) form.setPlace({ saveDir: path });
      finish();
    } else {
      failure.set(untracked(() => reasonOf(settings.error(DEFAULT_DIR), hosts.name(LOCAL_HOST_ID))));
    }
    saving.set(false);
  };

  const picker = useFolderPicker({
    value: () => storage()?.publicDir ?? "",
    onPick: (path) => void save(path),
    host: () => props.form.target.session(),
  });
  const leave = (next: "shared" | "browse") =>
    batch(() => {
      failure.set(null);
      leaving.set(next);
    });
  /** 选择、确认与保存期间引导让开；没选成时带着原因回来。 */
  const away = () => leaving() !== null || picker.browsing() !== null || picker.busy() || saving();

  return (
    <>
      <Sheet
        open={props.open && !away()}
        onClose={props.onCancel}
        onExited={() => {
          const next = untracked(leaving);
          if (next === null) return;
          const shared = untracked(sharedDir);
          batch(() => {
            leaving.set(null);
            if (next === "shared" && shared !== null) picker.use(shared);
            else picker.open();
          });
        }}
        title={t("appGuideTitle")}
        description={t("appGuideNow")}
        footer={
          <View class="gap-2">
            <If when={sharedDir() !== null}>
              <Button block label={t("appGuideShared")} onPress={() => leave("shared")} testID="guide-shared" />
            </If>
            <Button
              block
              variant={sharedDir() === null ? "primary" : "secondary"}
              label={t("webFsPickTitle")}
              onPress={() => leave("browse")}
              testID="guide-pick"
            />
            <Button block variant="ghost" label={t("appGuideSkip")} onPress={finish} testID="guide-skip" />
          </View>
        }
        testID="folder-guide"
      >
        <If when={sharedDir() !== null}>
          <Text variant="meta" tone="muted">
            {t("appGuideSharedDesc")}
          </Text>
        </If>
        <Text variant="meta" tone="muted">
          {t("appGuideLater")}
        </Text>
        <If when={picker.error() ?? failure()}>{(reason) => <Banner tone="error" title={t("appGuideFailed")} message={reason()} />}</If>
      </Sheet>
      <FolderSheet picker={picker} />
    </>
  );
}
