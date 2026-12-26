export const CAPTURE_DEVICE_RULES_PREF = 'download.capture_device_rules'

export function normalizeRuleExtensions(value: string): string | null {
  const parts = value.split(',').map((part) => part.trim().replace(/^\./, ''))
  return parts.every((part) => /^[a-z0-9]+$/i.test(part)) ? parts.join(',').toLowerCase() : null
}

interface OriginalRule {
  index: number
  line: string
}

export interface CaptureDeviceRule extends OriginalRule {
  extension: string
  target: string
}

function ruleLines(raw: unknown): string[] {
  if (typeof raw !== 'string' || raw === '') return []
  const lines = raw.split(/\r?\n/)
  if (lines[lines.length - 1] === '') lines.pop()
  return lines
}

export function parseCaptureDeviceRules(raw: unknown): CaptureDeviceRule[] {
  return ruleLines(raw).flatMap((line, index) => {
    const match = /^([^=]+)=\s*((?:cloud|link):[^\s:=\p{Cc}]+)\s*$/u.exec(line)
    const extension = match ? normalizeRuleExtensions(match[1]) : null
    return extension && match ? [{ index, line, extension, target: match[2] }] : []
  })
}

/** Only modify the exact row originally opened. Preserve other rows, including unrecognized syntax. */
export function editCaptureDeviceRules(raw: unknown, original: OriginalRule | null, replacement: string | null): string | null {
  const lines = ruleLines(raw)
  if (original) {
    if (lines[original.index] !== original.line) return null
    if (replacement === null) lines.splice(original.index, 1)
    else lines[original.index] = replacement
  } else if (replacement !== null) {
    lines.push(replacement)
  }
  return lines.join('\n')
}
