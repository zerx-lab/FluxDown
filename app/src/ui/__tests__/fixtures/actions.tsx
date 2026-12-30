// 测试用界面：带动作的组件配最长的动作文字，用来核对窄屏加大字号时不超出、不挤没。
import { mount, Scroll, signal, View } from "nsh";
import { Banner, EmptyState, Section } from "../../containers";
import { Button } from "../../Button";
import { Row } from "../../Row";
import { SectionHeader } from "../../SectionHeader";
import { Stats } from "../../Stats";
import { Toast } from "../../Toast";

/** 德语里真实会出现的长度。 */
const LONG = "Benachrichtigungseinstellungen öffnen";
const nothing = () => {};
const shown = signal(true);

function App() {
  return (
    <View class="flex-1 bg-background">
      <Scroll class="flex-1">
        <View class="gap-6 p-4">
          <View testID="banner">
            <Banner
              tone="warning"
              title="Banner-Titel"
              message="Verbindung zu „Wohnzimmer-NAS“ wurde unterbrochen."
              actions={[{ label: `Banner ${LONG}`, icon: "refresh-cw", onPress: nothing }, { label: "Host wechseln", onPress: nothing }]}
              onClose={nothing}
            />
          </View>
          <View testID="empty">
            <EmptyState title="Leer-Titel" actions={[{ label: `Leer ${LONG}`, icon: "clipboard-paste", onPress: nothing }, { label: "Filter zurücksetzen", onPress: nothing }]} />
          </View>
          <EmptyState title="Benachrichtigungseinstellungen" message="Geschwindigkeitsbegrenzungsregeln" />
          <Stats
            items={[
              { key: "average", label: "Durchschnittsgeschwindigkeit", value: "3.8 MB/s" },
              { key: "peak", label: "Höchstgeschwindigkeit", value: "4.9 MB/s" },
              { key: "time", label: "Dauer", value: "11 s" },
            ]}
          />
          <View testID="section">
            <Section title="Abschnitt-Titel" action={<Button variant="ghost" size="sm" label={`Abschnitt ${LONG}`} />}>
              <Row title="Zeile" />
            </Section>
          </View>
          <View testID="header">
            <SectionHeader title="Kopf-Titel" detail="128" action={{ label: `Kopf ${LONG}`, onPress: nothing }} />
          </View>
        </View>
      </Scroll>
      <Toast
        toast={shown() ? { id: 1, tone: "error", text: "Hinweis: Der Host antwortet nicht.", action: { label: `Hinweis ${LONG}`, onPress: nothing } } : null}
        onDismiss={() => shown.set(false)}
      />
    </View>
  );
}

mount(App);
