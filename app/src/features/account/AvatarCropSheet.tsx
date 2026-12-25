// 头像裁剪：一根手指拖动，两根手指缩放；下面的滑杆与按钮能做同样的事。
import type { GestureResponderEvent, JSX, TouchPoint } from "nsh";
import { Image, signal, View, windowSize } from "nsh";
import { Haptics } from "nsh/mobile";
import { BridgeError, native, type PickedImage } from "../../bridge";
import { t, translate } from "../../i18n";
import {
  avatarErrorKey,
  avatarSizeAcceptable,
  cropZoom,
  initialCrop,
  MAX_ZOOM,
  MIN_ZOOM,
  panCrop,
  viewTransform,
  zoomCrop,
} from "../../shared/account";
import type { AvatarCrop } from "../../shared/protocol";
import { type SheetControl, usePageHost } from "../../shell";
import { Banner, IconButton, type IconName, Slider, Text } from "../../ui";
import { AccountSheet, trackUser } from "./AccountSheet";
import { accountErrorText, createForm } from "./form";

const MAX_VIEWPORT = 320;
/** 面板左右内边距之和。 */
const SHEET_PADDING = 32;
/** 按钮每次移动取景框边长的这个比例。 */
const NUDGE = 0.1;

interface Grip {
  crop: AvatarCrop;
  fingers: number;
  x: number;
  y: number;
  /** 两指间距；一根手指时为 0。 */
  spread: number;
}

function gripOf(touches: readonly TouchPoint[], crop: AvatarCrop): Grip | null {
  const [a, b] = touches;
  if (a === undefined) return null;
  if (b === undefined) return { crop, fingers: 1, x: a.locationX, y: a.locationY, spread: 0 };
  return {
    crop,
    fingers: 2,
    x: (a.locationX + b.locationX) / 2,
    y: (a.locationY + b.locationY) / 2,
    spread: Math.hypot(a.locationX - b.locationX, a.locationY - b.locationY),
  };
}

/** base64 解码后的字节数。 */
const byteLength = (data: string): number => (data.length / 4) * 3 - (data.endsWith("==") ? 2 : data.endsWith("=") ? 1 : 0);

export function AvatarCropSheet(props: { params: { image: PickedImage }; sheet: SheetControl }): JSX.Element {
  trackUser(() => props.sheet.onClose());
  const { image } = props.params;
  const { profile } = usePageHost().rpc.agent;
  const form = createForm(props.sheet, () => t("accountAvatarChange"));
  const crop = signal(initialCrop(image));
  const broken = signal(false);
  const viewport = () => Math.min(windowSize().width - SHEET_PADDING, windowSize().height * 0.45, MAX_VIEWPORT);

  let grip: Grip | null = null;
  const hold = (event: GestureResponderEvent) => {
    grip = gripOf(event.touches, crop());
    return true;
  };
  const follow = (event: GestureResponderEvent) => {
    const now = gripOf(event.touches, crop());
    // 手指数变了就从当前画面重新算起，图片不会跳。
    if (now === null || grip === null || now.fingers !== grip.fingers) {
      grip = now;
      return;
    }
    const size = viewport();
    let next = grip.crop;
    if (grip.spread > 0) next = zoomCrop(next, image, (cropZoom(next) * now.spread) / grip.spread, { x: grip.x / size, y: grip.y / size });
    crop.set(panCrop(next, image, size, now.x - grip.x, now.y - grip.y));
  };
  const nudge = (dx: number, dy: number) => {
    Haptics.selection();
    crop.update((now) => panCrop(now, image, viewport(), dx * NUDGE * viewport(), dy * NUDGE * viewport()));
  };

  const zoomText = () => `${cropZoom(crop()).toFixed(1)}×`;
  const placed = () => {
    const { scale, x, y } = viewTransform(crop(), image, viewport());
    return { width: image.width * scale, height: image.height * scale, left: x, top: y };
  };

  const upload = async () => {
    const { data } = await native.image.avatarData({ token: image.token });
    if (avatarSizeAcceptable(byteLength(data))) await profile.setAvatar({ data, crop: crop() });
    else {
      broken.set(true);
      form.late.report(t("accountAvatarChange"), t("accountAvatarInvalid"));
    }
  };
  const submit = async () => {
    if (!(await form.run("submit", upload, { fields: [], describe: avatarErrorText })) || broken()) return;
    Haptics.notification("success");
    props.sheet.onClose();
  };

  const moves: readonly { icon: IconName; label: string; dx: number; dy: number }[] = [
    { icon: "arrow-left", label: t("appAccountCropLeft"), dx: -1, dy: 0 },
    { icon: "arrow-up", label: t("appAccountCropUp"), dx: 0, dy: -1 },
    { icon: "arrow-down", label: t("appAccountCropDown"), dx: 0, dy: 1 },
    { icon: "arrow-right", label: t("appAccountCropRight"), dx: 1, dy: 0 },
  ];

  return (
    <AccountSheet
      sheet={props.sheet}
      title={t("accountAvatarCropTitle")}
      description={t("appAccountCropHint")}
      form={form}
      action={t("accountAvatarCropConfirm")}
      disabled={broken()}
      onSubmit={() => void submit()}
      testID="avatar-crop"
    >
      <If when={broken()}>
        <Banner tone="error" title={t("accountAvatarInvalid")} />
      </If>
      <View
        class="self-center overflow-hidden rounded-container bg-muted"
        style={{ width: viewport(), height: viewport() }}
        accessible
        role="image"
        accessibilityLabel={t("accountAvatarCropTitle")}
        accessibilityValue={{ text: zoomText() }}
        onStartShouldSetResponder={() => form.running() === null}
        onMoveShouldSetResponder={() => form.running() === null}
        onResponderGrant={hold}
        onResponderMove={follow}
        onResponderTerminationRequest={() => false}
        testID="avatar-viewport"
      >
        <Image
          src={image.dataUrl}
          class="absolute"
          style={{ ...placed(), pointerEvents: "none" }}
          onError={() => broken.set(true)}
          testID="avatar-image"
        />
        <CircleMask size={viewport()} />
      </View>
      <View class="flex-row items-center gap-2 self-stretch">
        <View class="min-w-0 flex-1">
          <Slider
            accessibilityLabel={t("accountAvatarCropZoom")}
            min={MIN_ZOOM}
            max={MAX_ZOOM}
            step={0.1}
            value={cropZoom(crop())}
            onChange={(zoom) => crop.update((now) => zoomCrop(now, image, zoom))}
            disabled={form.running() !== null}
            testID="avatar-zoom"
          />
        </View>
        <Text variant="meta" tone="muted" numeric class="min-w-10 text-right">
          {zoomText()}
        </Text>
      </View>
      <View class="flex-row justify-center">
        <Each of={moves} key={(move) => move.icon}>
          {(move) => (
            <IconButton
              icon={move().icon}
              label={move().label}
              tone="muted"
              disabled={form.running() !== null}
              onPress={() => nudge(move().dx, move().dy)}
            />
          )}
        </Each>
        <IconButton
          icon="rotate-ccw"
          label={t("appAccountCropReset")}
          tone="muted"
          disabled={form.running() !== null}
          onPress={() => crop.set(initialCrop(image))}
          testID="avatar-reset"
        />
      </View>
    </AccountSheet>
  );
}

export function avatarErrorText(error: unknown): string {
  if (error instanceof BridgeError) return accountErrorText(error);
  const key = avatarErrorKey(error);
  return translate(key, key === "accountAvatarFailed" ? { error: accountErrorText(error) } : undefined);
}

/** 圆外压暗：一个描边很粗的圆，内圈正好与取景框相切，四角由取景框裁掉。 */
function CircleMask(props: { size: number }): JSX.Element {
  const border = () => (props.size * (Math.SQRT2 - 1)) / 2 + 1;
  return (
    <View
      class="absolute rounded-full border-scrim"
      style={{
        left: -border(),
        top: -border(),
        width: props.size + 2 * border(),
        height: props.size + 2 * border(),
        borderWidth: border(),
        pointerEvents: "none",
      }}
      accessibilityElementsHidden
    />
  );
}
