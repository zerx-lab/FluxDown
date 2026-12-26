// 速率限制控件：数字 + 单位下拉（KB/s / MB/s / GB/s），落库为字节/秒。

import { useState } from 'react'
import { useT } from '../../../../i18n'
import { byteUnit } from '../../../../lib/fileSizeUnits'
import { useFileSizeUnits } from '../../../../lib/useFileSizeUnits'
import { DropdownField, NumberField, SettingsRow, WIDTH_CONTROL, settingText, setDaemonNumber, useDaemonNumber } from '../../kit'
import { daemonSyncKey } from '../../../../lib/settingsCatalog'
import { RATE_UNITS, RATE_UNIT_FACTOR, RATE_UNIT_STEP, SLIDER_TICKS, bestUnit, effectiveUnit, sliderBytes, sliderPosition, switchTarget, toBytes, toDisplay } from './rate'
import type { RateUnit } from './rate'

/** 限速滑杆：拖动时滑块停在手指处，外部改值后回到该值的位置。 */
function RateSlider({ bytes, label, unitLabel, onChange }: { bytes: number; label: string; unitLabel: (unit: RateUnit) => string; onChange: (bytes: number) => void }) {
  const t = useT()
  const [held, setHeld] = useState<{ position: number; bytes: number } | null>(null)
  const position = held !== null && held.bytes === bytes ? held.position : sliderPosition(bytes)
  const text = (value: number) => (value <= 0 ? t('setValueUnlimited') : `${toDisplay(value, bestUnit(value))} ${unitLabel(bestUnit(value))}`)
  return (
    <div className="flex flex-col gap-0.5 pb-3">
      <input
        type="range"
        min={0}
        max={100}
        step={0.5}
        value={position}
        aria-label={label}
        aria-valuetext={text(bytes)}
        className="h-4 w-full cursor-pointer accent-primary coarse:h-8"
        onChange={(event) => {
          const next = event.target.valueAsNumber
          const target = sliderBytes(next)
          setHeld({ position: next, bytes: target })
          if (target !== bytes) onChange(target)
        }}
      />
      <div aria-hidden className="relative h-[var(--fx-typography-xs-line-height)] text-xs text-muted-foreground">
        {SLIDER_TICKS.map((tick, index) => (
          <span key={tick} className={`absolute top-0 whitespace-nowrap ${index > 0 ? '-translate-x-1/2' : ''}`} style={{ left: `${sliderPosition(tick)}%` }}>
            {text(tick)}
          </span>
        ))}
        <span className="absolute top-0 right-0">{t('setValueUnlimited')}</span>
      </div>
    </div>
  )
}

export function RateLimitRow({ configKey, name }: { configKey: string; name: string }) {
  const t = useT()
  const text = settingText(t, name)
  const { title } = text
  const fileSizeUnits = useFileSizeUnits()
  const unitOptions = RATE_UNITS.map((rateUnit, index) => ({
    value: rateUnit,
    label: `${byteUnit(index + 1, fileSizeUnits)}/s`,
  }))
  const bytes = useDaemonNumber(configKey)
  // 所选单位仅会话内记住（GPUI transient）；外部改值后无法精确表示时自动回退。
  const [chosen, setChosen] = useState<RateUnit | null>(null)
  const unit = effectiveUnit(bytes, chosen)
  return (
    <SettingsRow
      {...text}
      syncKey={daemonSyncKey(configKey)}
      footer={
        <RateSlider
          bytes={bytes}
          label={title}
          unitLabel={(rateUnit) => unitOptions.find((option) => option.value === rateUnit)?.label ?? ''}
          onChange={(next) => {
            setDaemonNumber(configKey, next)
            if (next > 0) setChosen(next >= RATE_UNIT_FACTOR.mb ? 'mb' : 'kb')
          }}
        />
      }
    >
      <div className={`flex items-center gap-1 ${WIDTH_CONTROL}`}>
        <NumberField
          key={unit}
          float
          min={0}
          max={Math.floor(Number.MAX_SAFE_INTEGER / RATE_UNIT_FACTOR[unit])}
          step={RATE_UNIT_STEP[unit]}
          value={toDisplay(bytes, unit)}
          aria-label={title}
          zeroLabel={t('setValueUnlimited')}
          className="min-w-0 flex-1 mobile:w-auto desktop:w-auto"
          onCommit={(next) => setDaemonNumber(configKey, toBytes(next, unit))}
        />
        <DropdownField
          value={unit}
          options={unitOptions}
          aria-label={title}
          className="shrink-0 mobile:w-28 desktop:w-[78px]"
          onValueChange={(next) => {
            if (next === unit) return
            setDaemonNumber(configKey, switchTarget(bytes, unit, next))
            setChosen(next)
          }}
        />
      </div>
    </SettingsRow>
  )
}
