// 主机地址的二维码：给同一网络里的另一台设备扫。只有地址，不含访问密钥。
import type { JSX } from "nsh";
import { Image, signal, untracked, View } from "nsh";
import { native } from "../../../bridge";
import { t } from "../../../i18n";
import { reasonOf, type SheetControl, toast, usePageHost } from "../../../shell";
import { Button, EmptyState, Sheet, Skeleton, Text } from "../../../ui";
import { baseUrl, copyPlain } from "./gateway";

const SIZE = 240;

export function AddressSheet(props: { sheet: SheetControl }): JSX.Element {
  const host = usePageHost();
  const url = untracked(() => baseUrl(host.hostId));
  const image = signal<string | null>(null);
  const failure = signal<string | null>(null);
  const sharing = signal(false);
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
    try {
      await native.qr.share({ text: url, name: t("appApiQrName") });
    } catch (error) {
      toast.show({ tone: "error", text: reasonOf(error) });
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
      <Button variant="ghost" icon="copy" label={t("appApiCopyAddress")} onPress={() => void copyPlain(url)} testID="api-qr-copy" />
    </Sheet>
  );
}
