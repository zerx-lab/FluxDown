// 主机地址的二维码：给同一网络里的另一台设备扫。只有地址，不含访问密钥。
import type { JSX } from "nsh";
import { Image, signal, untracked, View } from "nsh";
import { Haptics } from "nsh/mobile";
import { isCancelled, native } from "../../../bridge";
import { t } from "../../../i18n";
import { reasonOf, type SheetControl, toast, usePageHost } from "../../../shell";
import { Banner, Button, EmptyState, Sheet, Skeleton, Text } from "../../../ui";
import { baseUrl } from "./gateway";

const SIZE = 240;

export function AddressSheet(props: { sheet: SheetControl }): JSX.Element {
  const host = usePageHost();
  const url = untracked(() => baseUrl(host.hostId));
  const image = signal<string | null>(null);
  const failure = signal<string | null>(null);
  const sharing = signal(false);
  // 面板开着时提示条不显示，复制和分享的结果写在面板里。
  const copied = signal(false);
  const problem = signal<{ title: "appCopyFailed" | "appShareFailed"; reason: string } | null>(null);
  const report = (title: "appCopyFailed" | "appShareFailed", error: unknown) => {
    if (untracked(() => props.sheet.open)) problem.set({ title, reason: reasonOf(error) });
    else toast.show({ tone: "error", text: reasonOf(error) });
  };
  const copy = async () => {
    problem.set(null);
    try {
      await native.clipboard.write({ text: url });
      Haptics.selection();
      copied.set(true);
    } catch (error) {
      report("appCopyFailed", error);
    }
  };
  const draw = () => {
    failure.set(null);
    native.qr.encode({ text: url }).then(
      ({ dataUrl }) => image.set(dataUrl),
      (error: unknown) => failure.set(reasonOf(error)),
    );
  };
  draw();
  const share = async () => {
    if (untracked(sharing)) return;
    sharing.set(true);
    problem.set(null);
    try {
      await native.qr.share({ text: url, name: t("appApiQrName") });
    } catch (error) {
      if (!isCancelled(error)) report("appShareFailed", error);
    } finally {
      sharing.set(false);
    }
  };
  return (
    <Sheet
      {...props.sheet}
      title={host.name()}
      description={t("appApiQrHint")}
      footer={<Button block variant="secondary" icon="share" label={t("appApiQrShare")} busy={sharing()} disabled={image() === null} onPress={() => void share()} testID="api-qr-share" />}
      testID="api-qr-sheet"
    >
      <If
        when={failure()}
        else={
          <View class="self-center overflow-hidden rounded-control" style={{ width: SIZE, height: SIZE }}>
            <If when={image()} else={<Skeleton width={SIZE} height={SIZE} />}>
              {(src) => <Image src={src()} style={{ width: SIZE, height: SIZE }} accessibilityLabel={t("appApiQrName")} testID="api-qr" />}
            </If>
          </View>
        }
      >
        {(reason) => <EmptyState icon="qr-code" title={t("appApiQrFailed")} message={reason()} actions={[{ label: t("mobileRetry"), onPress: draw }]} />}
      </If>
      <Text variant="meta" align="center" selectable>{url}</Text>
      <If when={problem()}>{(failed) => <Banner tone="error" title={t(failed().title)} message={failed().reason} />}</If>
      <Button
        variant="ghost"
        icon={copied() ? "check" : "copy"}
        label={t(copied() ? "fileHashCopied" : "appApiCopyAddress")}
        onPress={() => void copy()}
        testID="api-qr-copy"
      />
    </Sheet>
  );
}
