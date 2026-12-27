// 关于：版本与更新、官方链接、隐私政策与许可。
import type { JSX } from "nsh";
import { launch } from "../../../bridge";
import { t } from "../../../i18n";
import { openOutside, UPDATE_PAGE } from "../../../shell";
import { Page, Row, Section } from "../../../ui";
import { SubpageRow } from "../PageRow";
import { onAndroid } from "./device";
import { LINKS } from "./links";

export function AboutPage(): JSX.Element {
  return (
    <Page title={t("setPageAbout")} variant="pushed">
      <Section>
        <Row title="FluxDown" value={`v${launch.appVersion}`} testID="about-version" />
        <SubpageRow page={UPDATE_PAGE} />
      </Section>
      <Section>
        <LinkRow title={t("officialWebsite")} url={LINKS.site} />
        <LinkRow title={t("mobileReleaseNotes")} url={LINKS.changelog} />
        <LinkRow title={t("feedbackTitle")} url={LINKS.issues} />
        <If when={onAndroid}>
          <LinkRow title={t("donateTitle")} url={LINKS.sponsor} />
        </If>
        <LinkRow title={t("mobilePrivacyPolicy")} url={LINKS.privacy} />
      </Section>
      <Section title={t("mobileOpenSource")} footer={t("mobileLicenseEngineDepsDesc")}>
        <LinkRow title={t("mobileLicenseViewFull")} url={LINKS.license} />
        <LinkRow title={t("mobileLicenseEngineDeps")} url={LINKS.dependencies} />
      </Section>
    </Page>
  );
}

function LinkRow(props: { title: string; url: string }): JSX.Element {
  return <Row title={props.title} accessory="external" onPress={() => void openOutside(props.url)} />;
}
