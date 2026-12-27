// 代理（crates/settings/src/sections/proxy.rs）：主页面为代理模式（系统代理模式下分叉展开只读检测结果）与子页入口；
// 代理服务器、按网站设置、按协议设置（含 BitTorrent）各为一个子页。

import { useEffect, useState } from 'react'
import { useT } from '../../../../i18n'
import { RpcError, errorMessage, rpc } from '../../../../lib/rpc'
import type { ProxyTestRequest, SystemProxyDto } from '../../../../lib/rpc'
import { displayEndpoint, enabledRuleCount } from '../../../../lib/proxyRules'
import { daemonSyncKey } from '../../../../lib/settingsCatalog'
import { Button } from '../../../../ui'
import {
  DaemonEnumRow,
  DaemonSwitchRow,
  DaemonTextRow,
  DropdownField,
  SettingsKids,
  SettingsPage,
  SettingsRow,
  SettingsSection,
  SettingsSwitchRow,
  SubpageRow,
  TextField,
  settingText,
  setDaemon,
  setDaemonBool,
  subpageTitle,
  useDaemonBool,
  useDaemonValue,
} from '../../kit'
import { InfoLine, InfoNote } from './InfoLine'
import { AddProxyRuleButton, ProxyRulesGroup } from './ProxyRulesGroup'
import { btProxyHint } from './btProxy'

const PROTOCOL_ROWS = [
  ['proxy_protocol_http', 'ProxyProtocolHttp', 'proxyProtocolUrlHint'],
  ['proxy_protocol_ftp', 'ProxyProtocolFtp', undefined],
  ['proxy_protocol_hls', 'ProxyProtocolHls', undefined],
  ['proxy_protocol_dash', 'ProxyProtocolDash', undefined],
  ['proxy_protocol_bt', 'ProxyProtocolBt', 'proxyProtocolBtUrlHint'],
  ['proxy_protocol_ed2k', 'ProxyProtocolEd2k', undefined],
] as const

const MODES = ['auto', 'none', 'system', 'manual'] as const
type ProxyMode = (typeof MODES)[number]

const MODE_LABELS: Record<ProxyMode, string> = {
  auto: 'proxyModeAuto',
  none: 'proxyModeNone',
  system: 'proxyModeSystem',
  manual: 'setOptProxyManual',
}

const TYPES = [
  { value: 'http', label: 'HTTP' },
  { value: 'https', label: 'HTTPS' },
  { value: 'socks4', label: 'SOCKS4' },
  { value: 'socks5', label: 'SOCKS5' },
]

/** 只读值展示行（不可编辑）。 */
function ReadonlyRow({ name, value }: { name: string; value: string }) {
  const t = useT()
  return (
    <SettingsRow {...settingText(t, name)}>
      <span className="break-all text-sm text-muted-foreground">{value}</span>
    </SettingsRow>
  )
}

/** 端口号：过滤非数字并夹取到 1..=65535。 */
function PortRow() {
  const t = useT()
  const text = settingText(t, 'ProxyPort')
  const value = useDaemonValue('proxy_port')
  return (
    <SettingsRow {...text} syncKey={daemonSyncKey('proxy_port')}>
      <TextField
        value={value}
        aria-label={text.title}
        onCommit={(raw) => {
          const digits = raw.replace(/\D/g, '')
          const parsed = digits === '' ? Number.NaN : Number.parseInt(digits, 10)
          setDaemon('proxy_port', Number.isFinite(parsed) ? String(Math.min(65535, Math.max(1, parsed))) : '')
        }}
      />
    </SettingsRow>
  )
}

/** 连通性测试：结果文本在按钮左侧。 */
function TestConnectionRow({ source, system }: { source: 'manual' | 'system'; system: SystemProxyDto | null }) {
  const t = useT()
  const [busy, setBusy] = useState(false)
  const [result, setResult] = useState('')
  const [failed, setFailed] = useState(false)
  const type = useDaemonValue('proxy_type')
  const host = useDaemonValue('proxy_host')
  const port = useDaemonValue('proxy_port')
  const username = useDaemonValue('proxy_username')
  const password = useDaemonValue('proxy_password')

  const run = async () => {
    const params: ProxyTestRequest =
      source === 'manual'
        ? { proxyType: type, host, port, username, password }
        : { proxyType: system?.proxyType ?? '', host: system?.host ?? '', port: String(system?.port ?? 0), username: '', password: '' }
    setBusy(true)
    try {
      const response = await rpc.daemon.config.proxyTest(params)
      setFailed(false)
      setResult(t('proxyTestSuccess', { ms: response.latencyMs }))
    } catch (error) {
      setFailed(true)
      const detail = error instanceof RpcError && /did not accept a TLS handshake/i.test(error.message) ? t('proxyTestTlsEndpointHint') : error instanceof RpcError ? (error.appCode ?? error.message) : errorMessage(error)
      setResult(t('proxyTestFailed', { error: detail }))
    } finally {
      setBusy(false)
    }
  }

  return (
    <SettingsRow {...settingText(t, 'ProxyTestConnection')}>
      <div className="flex flex-wrap items-center gap-2 desktop:justify-end">
        {result ? <span className={failed ? 'min-w-0 text-xs text-destructive' : 'min-w-0 text-xs text-muted-foreground'}>{result}</span> : null}
        <Button variant="outline" loading={busy} onClick={() => void run()}>
          {t(busy ? 'proxyTesting' : 'setActionTest')}
        </Button>
      </div>
    </SettingsRow>
  )
}

/** `system` 模式下读取系统代理检测结果。 */
function useSystemProxy(active: boolean) {
  const [detected, setDetected] = useState<SystemProxyDto | null>(null)
  const [busy, setBusy] = useState(true)
  useEffect(() => {
    if (!active) return
    let cancelled = false
    setBusy(true)
    // 切到系统代理模式时立即重新检测（系统设置可能在两次切换之间变化）。
    rpc.daemon.config
      .systemProxy()
      .then((dto) => {
        if (!cancelled) setDetected(dto)
      })
      .catch(() => undefined)
      .finally(() => {
        if (!cancelled) setBusy(false)
      })
    return () => {
      cancelled = true
    }
  }, [active])
  return { detected, busy }
}

/** 代理服务器入口的当前值：`type://host:port`（不含凭据），未填主机时为「未设置」。 */
function serverSummary(type: string, host: string, port: string): string {
  const h = host.trim()
  const p = port.trim()
  const address = h.includes(':') && !h.startsWith('[') ? `[${h}]` : h
  return `${type.trim() || 'http'}://${address}${p ? `:${p}` : ''}`
}

function MainSections({ subpageLinks }: { subpageLinks: boolean }) {
  const t = useT()
  const mode = useDaemonValue('proxy_mode')
  // 快照未就绪前 useDaemonValue 回落到目录默认值（none），无需额外判空。
  const current = (MODES as readonly string[]).includes(mode) ? (mode as ProxyMode) : 'none'
  const system = useSystemProxy(current === 'system')
  const type = useDaemonValue('proxy_type')
  const host = useDaemonValue('proxy_host')
  const port = useDaemonValue('proxy_port')
  const ruleCount = enabledRuleCount(useDaemonValue('proxy_rules'))
  const btProxy = useDaemonBool('bt_proxy_enabled')
  const text = settingText(t, 'ProxySettings')

  const status =
    system.busy || system.detected === null
      ? t('proxySystemDetecting')
      : system.detected.detected
        ? t('proxySystemDetected')
        : t('proxySystemNotConfigured')
  const systemRows = [<InfoLine key="status" text={status} />]
  const detected = system.detected
  if (detected?.detected && !system.busy) {
    systemRows.push(
      <ReadonlyRow key="type" name="ProxyType" value={detected.proxyType.toUpperCase()} />,
      <ReadonlyRow key="host" name="ProxyHost" value={detected.host} />,
      <ReadonlyRow key="port" name="ProxyPort" value={String(detected.port)} />,
    )
    if (detected.noList) systemRows.push(<ReadonlyRow key="noList" name="ProxyNoList" value={detected.noList} />)
    systemRows.push(<TestConnectionRow key="test" source="system" system={detected} />)
  }

  return (
    <>
      <SettingsSection>
        <SettingsKids
          open={current === 'system'}
          row={
            <SettingsRow {...text} syncKey={daemonSyncKey('proxy_mode')}>
              <DropdownField
                value={current}
                aria-label={text.title}
                options={MODES.map((value) => ({ value, label: t(MODE_LABELS[value]) }))}
                onValueChange={(next) => setDaemon('proxy_mode', next)}
              />
            </SettingsRow>
          }
        >
          {systemRows}
        </SettingsKids>
        {subpageLinks ? <SubpageRow tab="server" name="ProxyServer" value={host.trim() === '' ? t('setValueUnset') : serverSummary(type, host, port)} /> : null}
      </SettingsSection>
      {subpageLinks ? (
        <SettingsSection>
          <SubpageRow tab="rules" name="ProxyRules" value={ruleCount === 0 ? t('setValueUnset') : t('setValueRules', { n: ruleCount })} />
          <SubpageRow tab="protocols" name="ProxyProtocols" value={t(btProxy ? 'setValueBtProxy' : 'setValueBtDirect')} />
        </SettingsSection>
      ) : null}
    </>
  )
}

/** 密码不在页面上明文回显（Web 页面可被旁观，用密码框）。 */
function PasswordRow() {
  const t = useT()
  const text = settingText(t, 'ProxyPassword')
  const value = useDaemonValue('proxy_password')
  return (
    <SettingsRow {...text}>
      <TextField type="password" value={value} aria-label={text.title} onCommit={(next) => setDaemon('proxy_password', next)} />
    </SettingsRow>
  )
}

/** 手动代理服务器：任何模式下都可编辑——「自动」把它当备选路径，网站规则与任务的「手动代理」也读它。 */
function ServerSections() {
  const t = useT()
  const text = settingText(t, 'ProxyType')
  const type = useDaemonValue('proxy_type')
  return (
    <>
      <SettingsSection subtitle={t('setSubProxyServerNote')}>
        <SettingsRow {...text} syncKey={daemonSyncKey('proxy_type')}>
          <DropdownField value={type} options={TYPES} aria-label={text.title} onValueChange={(next) => setDaemon('proxy_type', next)} />
        </SettingsRow>
        <DaemonTextRow configKey="proxy_host" name="ProxyHost" />
        <PortRow />
        <DaemonTextRow configKey="proxy_username" name="ProxyUsername" />
        <PasswordRow />
        <DaemonTextRow configKey="proxy_no_list" name="ProxyNoList" vertical />
      </SettingsSection>
      <SettingsSection>
        <TestConnectionRow source="manual" system={null} />
      </SettingsSection>
    </>
  )
}

/** BitTorrent 走代理：总开关（行下附随配置变化的提示），从属代理来源与节点连接。 */
function BtProxySection() {
  const t = useT()
  const enabled = useDaemonBool('bt_proxy_enabled')
  const hint = btProxyHint(
    useDaemonValue('bt_proxy_source'),
    useDaemonValue('proxy_type'),
    useDaemonValue('proxy_host'),
    useDaemonValue('proxy_port'),
  )
  return (
    <SettingsSection title={t('setPageBt')}>
      <SettingsKids
        open={enabled}
        row={
          <SettingsSwitchRow
            {...settingText(t, 'BtProxyEnabled')}
            checked={enabled}
            onCheckedChange={(next) => setDaemonBool('bt_proxy_enabled', next)}
            syncKey={daemonSyncKey('bt_proxy_enabled')}
            {...(enabled && hint !== null ? { footer: <InfoNote text={t(hint)} className="pb-2" /> } : {})}
          />
        }
      >
        <DaemonEnumRow configKey="bt_proxy_source" name="BtProxySource" labelPrefix="btProxySource" />
        <DaemonSwitchRow configKey="bt_proxy_peers" name="BtProxyPeers" />
      </SettingsKids>
    </SettingsSection>
  )
}

function ProtocolProxyRow({ row: [key, name, helpKey] }: { row: (typeof PROTOCOL_ROWS)[number] }) {
  const t = useT()
  const value = useDaemonValue(key)
  const text = settingText(t, name)
  // 密文框看不出已填内容：说明位置回显去掉账号密码的端点。
  const endpoint = displayEndpoint(value)
  const description = endpoint ? (
    <>
      {text.description ? `${text.description} · ` : null}
      <span className="break-all">{endpoint}</span>
    </>
  ) : (
    text.description
  )
  return (
    <SettingsRow title={text.title} description={description} help={helpKey ? t(helpKey) : text.help} syncKey={daemonSyncKey(key)}>
      <TextField
        type="password"
        commitOnBlur
        value={value}
        aria-label={text.title}
        onCommit={(next) => setDaemon(key, next)}
      />
    </SettingsRow>
  )
}

function ProtocolSections() {
  const t = useT()
  return (
    <>
      <BtProxySection />
      <SettingsSection title={t('setSecProtocolProxy')} subtitle={t('setSecProtocolProxyDesc')} wide>
        {PROTOCOL_ROWS.map((row) => <ProtocolProxyRow key={row[0]} row={row} />)}
      </SettingsSection>
    </>
  )
}

/** `embedded`：对话框内嵌（下载诊断）。子页依赖设置页路由，此时把全部分组平铺在一页。 */
export function ProxySettings({ embedded = false }: { embedded?: boolean }) {
  const t = useT()
  if (embedded) {
    return (
      <SettingsPage title={t('setPageNetwork')} action={<AddProxyRuleButton />}>
        <MainSections subpageLinks={false} />
        <ServerSections />
        <ProxyRulesGroup />
        <ProtocolSections />
      </SettingsPage>
    )
  }
  return (
    <SettingsPage
      title={t('setPageNetwork')}
      subpages={[
        { id: 'server', label: subpageTitle(t, 'ProxyServer'), content: <ServerSections /> },
        { id: 'rules', label: subpageTitle(t, 'ProxyRules'), action: <AddProxyRuleButton />, content: <ProxyRulesGroup /> },
        { id: 'protocols', label: subpageTitle(t, 'ProxyProtocols'), content: <ProtocolSections /> },
      ]}
    >
      <MainSections subpageLinks />
    </SettingsPage>
  )
}
