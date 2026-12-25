// 测试用界面：标题与概况都很长的折叠区。
import { mount, signal, View } from "nsh";
import { Disclosure } from "../../containers";

const open = signal(false);

mount(() => (
  <View class="flex-1 px-4">
    <Disclosure
      title="Erweiterte Verbindungseinstellungen für einzelne Server"
      summary="Zwei Einstellungen weichen vom Standard ab"
      open={open()}
      onOpenChange={(next) => open.set(next)}
      testID="advanced"
    />
  </View>
));
