import { serviceName } from './serviceName'
import type { DocumentReading, ModelDefaultsInput, ModelSelection, ToolPictures, UsageCounts, UsagePeriod } from './api'

/** Everything the AI read plus everything it wrote. */
export function totalTokens(counts: Pick<UsageCounts, 'input_tokens' | 'output_tokens'>) {
  return counts.input_tokens + counts.output_tokens
}

/**
 * A count a person can take in at a glance: exact up to 9,999, then rounded
 * the way the language writes large numbers ("12.3K", "1,5 Mio.").
 */
export function formatAmount(value: number, language: string) {
  if (!Number.isFinite(value) || value <= 0) return '0'
  if (value < 10_000) return new Intl.NumberFormat(language, { maximumFractionDigits: 0 }).format(value)
  return new Intl.NumberFormat(language, { notation: 'compact', maximumFractionDigits: 1 }).format(value)
}

/** Whole percent of `whole` that `part` makes up; 0 when there is nothing to divide. */
export function share(part: number, whole: number) {
  if (whole <= 0 || part <= 0) return 0
  return Math.min(100, Math.round((part / whole) * 100))
}

/** How much of what was read came from the service's short-term memory, or null when none did. */
export function reusedShare(counts: Pick<UsageCounts, 'input_tokens' | 'cache_read_tokens'>): number | null {
  const percent = share(counts.cache_read_tokens, counts.input_tokens)
  return percent > 0 ? percent : null
}

export function isUnused(period: Pick<UsagePeriod, 'totals' | 'voice'>) {
  return period.totals.calls === 0 && !(period.voice?.conversations)
}

/** Seconds of talking as minutes: at least one once anything was said, whole from ten on. */
export function voiceMinutes(seconds: number, language: string) {
  if (!Number.isFinite(seconds) || seconds <= 0) return '0'
  const minutes = seconds / 60
  if (minutes < 1) return '1'
  return new Intl.NumberFormat(language, { maximumFractionDigits: minutes < 10 ? 1 : 0 }).format(minutes)
}

export type VoiceRow = { key: string; service: string; model: string; conversations: number; seconds: number }
/** One row per voice model, in the server's order (longest first). */
export function voiceRows(period: Pick<UsagePeriod, 'voice'>, services: ReadonlyArray<{ id: string; display_name: string }>): VoiceRow[] {
  return (period.voice?.by_model ?? []).map((item) => ({
    key: `${item.kind}:${item.provider_id}:${item.model_id}`,
    service: ((found) => found ? serviceName(found) : item.provider_id)(services.find((service) => service.id === item.provider_id)),
    model: item.model_id,
    conversations: item.conversations,
    seconds: item.seconds,
  }))
}

/** What can be chosen for one kind of voice conversation. */
export function voiceOfferingsFor<T extends { kind: string }>(offerings: readonly T[], kind: string): T[] {
  return offerings.filter((offering) => offering.kind === kind)
}

/**
 * A voice service needs a service and a model; the thinking model needs both or neither.
 * Amazon's voice also needs its own access key: one that is stored, or both parts typed in.
 */
export function canSaveVoice(
  input: { kind: string; provider_id: string; model_id: string; thinking_provider_id: string; thinking_model_id: string },
  awsKey?: { needed: boolean; stored: boolean; id: string; secret: string },
) {
  if (input.kind === 'off') return true
  if (!input.provider_id || !input.model_id.trim()) return false
  if (awsKey?.needed) {
    const id = Boolean(awsKey.id.trim()), secret = Boolean(awsKey.secret.trim())
    if (id !== secret || (!id && !awsKey.stored)) return false
  }
  return Boolean(input.thinking_provider_id) === Boolean(input.thinking_model_id)
}

export type UsageRole = 'main' | 'utility'
export type RoleRow = { role: UsageRole; calls: number; tokens: number; percent: number }
/** Main first, then background thinking; roles this page has no words for are left out. */
export function roleRows(period: Pick<UsagePeriod, 'totals' | 'by_role'>): RoleRow[] {
  const whole = totalTokens(period.totals)
  return (['main', 'utility'] as const).flatMap((role) => {
    const found = period.by_role.find((item) => item.role === role)
    return found ? [{ role, calls: found.calls, tokens: totalTokens(found), percent: share(totalTokens(found), whole) }] : []
  })
}

export type ModelRow = { key: string; service: string; model: string; calls: number; tokens: number; percent: number }
/** One row per model, in the server's order (busiest first), with the service's own name. */
export function modelRows(period: Pick<UsagePeriod, 'totals' | 'by_model'>, services: ReadonlyArray<{ id: string; display_name: string }>): ModelRow[] {
  const whole = totalTokens(period.totals)
  return period.by_model.map((item) => ({
    key: `${item.provider_id}:${item.model_id}`,
    service: ((found) => found ? serviceName(found) : item.provider_id)(services.find((service) => service.id === item.provider_id)),
    model: item.model_id,
    calls: item.calls,
    tokens: totalTokens(item),
    percent: share(totalTokens(item), whole),
  }))
}

export type ModelSlot = 'main' | 'utility' | 'image'

export function isChosen(selection: ModelSelection | undefined) {
  return Boolean(selection?.provider_id && selection.model_id)
}

/** A service and a model belong together. Only the main model must be chosen; the others may be left empty. */
export function canSaveModel(slot: ModelSlot, serviceId: string, modelId: string) {
  if (!serviceId) return slot !== 'main'
  return Boolean(modelId)
}

export function isValidCreativity(value: string) {
  const number = Number(value)
  return value.trim() !== '' && Number.isFinite(number) && number >= 0 && number <= 2
}

/** The change to send for one slot. An empty service clears the utility or picture model. */
export function modelDefaultsInput(slot: ModelSlot, serviceId: string, modelId: string, creativity: number, pictures?: ToolPictures, documents?: DocumentReading): ModelDefaultsInput {
  const model = serviceId ? modelId : ''
  if (slot === 'main') return { provider_id: serviceId, model_id: model, temperature: creativity, ...(pictures ? { tool_pictures: pictures } : {}), ...(documents ? { documents } : {}) }
  if (slot === 'utility') return { utility_provider_id: serviceId, utility_model_id: model }
  return { image_provider_id: serviceId, image_model_id: model }
}
