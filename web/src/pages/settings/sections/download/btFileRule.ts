export const RULE_KEY = 'bt_file_rule_policy'

export interface RuleDraft {
  enabled: boolean
  include: string
  exclude: string
  minimum: string
  keepSubtitles: boolean
}

const validList = (value: unknown): value is string[] => Array.isArray(value) && value.length <= 64 &&
  value.every((ext) => typeof ext === 'string' && /^[a-zA-Z0-9]{1,16}$/.test(ext))

const fields = ['formatVersion', 'enabled', 'includeExtensions', 'excludeExtensions', 'minSizeMiB', 'keepSubtitles']
export const emptyRule: RuleDraft = { enabled: false, include: '', exclude: '', minimum: '0', keepSubtitles: false }

export function readRule(raw: string): RuleDraft | null {
  if (raw === '') return emptyRule
  try {
    const rule = JSON.parse(raw)
    if (!rule || typeof rule !== 'object' || Object.keys(rule).some((key) => !fields.includes(key))) return null
    const { formatVersion = 1, enabled, includeExtensions, excludeExtensions, minSizeMiB, keepSubtitles } = rule
    if (formatVersion !== 1 || typeof enabled !== 'boolean' || typeof keepSubtitles !== 'boolean' ||
      !validList(includeExtensions) || !validList(excludeExtensions) ||
      !Number.isInteger(minSizeMiB) || minSizeMiB < 0 || minSizeMiB > 1048576) return null
    return { enabled, include: includeExtensions.join(', '), exclude: excludeExtensions.join(', '), minimum: String(minSizeMiB), keepSubtitles }
  } catch {
    return null
  }
}

export function ruleEditor(raw: string, revision: number) {
  const draft = readRule(raw)
  return draft ? { draft, revision } : { warning: 'dropRuleReadOnly' as const }
}

type RuleEdit =
  | { patch: { expectedRevision: number; values: Record<typeof RULE_KEY, string> }; error?: never }
  | { error: 'dropRuleInvalidSize' | 'dropRuleInvalidExtensions'; patch?: never }

export function rulePatch({ enabled, include, exclude, minimum, keepSubtitles }: RuleDraft, expectedRevision: number): RuleEdit {
  const minSizeMiB = Number(minimum)
  if (!/^\d+$/.test(minimum.trim()) || minSizeMiB > 1048576) return { error: 'dropRuleInvalidSize' } as const
  const includeExtensions = include.split(/[,\s]+/).filter(Boolean)
  const excludeExtensions = exclude.split(/[,\s]+/).filter(Boolean)
  if ((include.trim() && !includeExtensions.length) || (exclude.trim() && !excludeExtensions.length) ||
    !validList(includeExtensions) || !validList(excludeExtensions)) return { error: 'dropRuleInvalidExtensions' }
  const policy = JSON.stringify({ formatVersion: 1, enabled, includeExtensions, excludeExtensions, minSizeMiB, keepSubtitles })
  return { patch: { expectedRevision, values: { [RULE_KEY]: policy } } }
}
