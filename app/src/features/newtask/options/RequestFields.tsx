// HTTP 请求的几项文字：来源页、请求头、Cookie、哈希校验与登录。
import type { JSX } from "nsh";
import { effect, signal, untracked } from "nsh";
import { t } from "../../../i18n";
import { Field, Row, Section, TextArea } from "../../../ui";
import { hasLoginHeader } from "../../task/rules";
import type { NewTaskForm } from "../form";
import type { OptionErrors } from "./model";

export function RequestFields(props: { form: NewTaskForm; single: boolean; errors: OptionErrors }): JSX.Element {
  const options = () => props.form.options();
  // 网页或粘贴的命令带来的登录信息要遮住；在这里写的不遮，免得写到一半看不见。
  let written = untracked(() => options().headers);
  const hasLogin = signal(hasLoginHeader(written));
  effect(() => {
    const { headers } = options();
    if (headers === written) return;
    written = headers;
    hasLogin.set(hasLoginHeader(headers));
  });
  return (
    <>
      <Field
        label={t("infoSourcePage")}
        kind="url"
        value={options().referrer}
        onChange={(referrer) => props.form.setOptions({ referrer })}
        placeholder={t("taskReferrerPlaceholder")}
        disabled={props.form.busy()}
        testID="new-referrer"
      />
      <Field
        label={t("taskCookie")}
        kind="code"
        secret
        value={options().cookies}
        onChange={(cookies) => props.form.setOptions({ cookies })}
        placeholder={t("taskCookiePlaceholder")}
        disabled={props.form.busy()}
        hint={t("appNewNotInDraft")}
        testID="new-cookies"
      />
      <TextArea
        label={t("taskEditHeaders")}
        kind="code"
        rows={2}
        value={options().headers}
        onChange={(headers) => {
          written = headers;
          props.form.setOptions({ headers });
        }}
        conceal={hasLogin() ? t("appTaskHeadersConcealed") : undefined}
        hint={t("appNewHeadersHint")}
        error={props.errors.headers}
        disabled={props.form.busy()}
        testID="new-headers"
      />
      <If when={props.single}>
        <If when={!props.form.recordFlv() || options().checksum !== ""}>
        <Field
          label={t("taskChecksum")}
          kind="code"
          value={options().checksum}
          onChange={(checksum) => props.form.setOptions({ checksum })}
          placeholder={t("taskChecksumPlaceholder")}
          hint={t("appNewChecksumHint")}
          error={props.errors.checksum}
          disabled={props.form.busy()}
          testID="new-checksum"
        />
        </If>
        <Field
          label={t("taskHttpAuthUser")}
          kind="code"
          autoComplete="off"
          value={options().user}
          onChange={(user) => props.form.setOptions({ user })}
          hint={options().user === "" ? t("appNewAuthHint") : undefined}
          disabled={props.form.busy()}
          testID="new-user"
        />
        <If when={options().user !== ""}>
          <Field
            label={t("taskHttpAuthPassword")}
            kind="code"
            secret
            autoComplete="off"
            value={options().password}
            onChange={(password) => props.form.setOptions({ password })}
            disabled={props.form.busy()}
            hint={t("appNewNotInDraft")}
            testID="new-password"
          />
          <Section>
            <Row
              title={t("taskHttpAuthSaveForSite")}
              description={t("appNewSaveAuthHint")}
              readOnly={props.form.busy()}
              toggle={{ checked: options().saveAuth, onChange: (saveAuth) => props.form.setOptions({ saveAuth }) }}
              testID="new-save-auth"
            />
          </Section>
        </If>
      </If>
    </>
  );
}
