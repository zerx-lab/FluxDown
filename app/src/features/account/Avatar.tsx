// 头像：没有图片，或图片加载不出来时，显示名字的第一个字。
import type { JSX } from "nsh";
import { Image, signal, View } from "nsh";
import { Text } from "../../ui";
import { initialOf } from "./model";

export interface AvatarProps {
  url?: string | null;
  name: string;
  /** 直径，点。 */
  size: number;
}

export function Avatar(props: AvatarProps): JSX.Element {
  /** 加载失败的地址；换了新头像就重新尝试。 */
  const failed = signal<string | null>(null);
  const source = () => (props.url && props.url !== failed() ? props.url : null);
  return (
    <View
      class="shrink-0 items-center justify-center overflow-hidden rounded-full bg-primary-soft"
      style={{ width: props.size, height: props.size }}
      accessibilityElementsHidden
    >
      <Text variant="heading" tone="primary" maxScale={1}>
        {initialOf(props.name)}
      </Text>
      <If when={source()}>
        {(url) => <Image src={url()} class="absolute inset-0" style={{ objectFit: "cover" }} onError={() => failed.set(url())} />}
      </If>
    </View>
  );
}
