import { apiRequest } from '../../api'

export type Provider = {
  id: string; display_name: string; kind: 'cloud' | 'local'; requires_api_key: boolean
  requires_base_url: boolean; default_base_url: string | null; configured: boolean
  active: boolean; has_api_key: boolean; base_url: string | null
}
export type ProviderConfiguration = { api_key?: string; base_url?: string }
export type ModelInfo = { id: string; name: string }
const json = (method: string, body?: unknown): RequestInit => ({ method, headers: body === undefined ? undefined : { 'Content-Type': 'application/json' }, body: body === undefined ? undefined : JSON.stringify(body) })

/** A chosen model. Empty ids mean nothing is chosen. */
export type ModelSelection = { provider_id: string; model_id: string; temperature?: number | null }
/**
 * The model choices, read from the skills list response (the server keeps
 * them there). `providers` are the connected services a model can come from.
 */
export type ModelDefaults = {
  providers: Array<{ id: string; display_name: string }>
  default_model: ModelSelection
  default_image_model: ModelSelection
  default_utility_model: ModelSelection
  /** Whether pictures from skills are given to the main model. Absent on a Selu from before them. */
  tool_pictures?: ToolPictures
  /** What that comes to with the main model chosen now. */
  tool_pictures_shown?: boolean
  /** How a PDF from the person reaches the main model. Absent on a Selu from before PDFs. */
  documents?: DocumentReading
  /** With the main model chosen now, a short PDF is given to the model as the file it is. */
  documents_as_file?: boolean
}
export type DocumentReading = 'auto' | 'text' | 'tools'
export type ToolPictures = 'auto' | 'on' | 'off'
export type ModelDefaultsInput = {
  provider_id?: string; model_id?: string; temperature?: number
  image_provider_id?: string; image_model_id?: string
  utility_provider_id?: string; utility_model_id?: string
  tool_pictures?: ToolPictures
  documents?: DocumentReading
}

/** Requests and tokens added up. `input_tokens` already includes the cached parts. */
export type UsageCounts = { calls: number; input_tokens: number; output_tokens: number; cache_read_tokens: number; cache_write_tokens: number }
export type UsagePeriod = {
  since: string
  totals: UsageCounts
  by_role: Array<UsageCounts & { role: string }>
  by_model: Array<UsageCounts & { provider_id: string; model_id: string }>
  /** Voice conversations held through a voice service. Absent on a Selu from before them. */
  voice?: VoiceUsage
}
export type VoiceUsage = {
  conversations: number; seconds: number
  by_model: Array<{ kind: string; provider_id: string; model_id: string; conversations: number; seconds: number }>
}

export type VoiceKind = 'off' | 'speech_to_speech' | 'voice_front'
export type VoiceSettings = {
  kind: VoiceKind; provider_id: string; model_id: string; voice: string
  thinking_provider_id: string; thinking_model_id: string; silence_seconds: number
  /** Amazon's voice: the region it is reached in, and whether its own access key is stored. The key is never sent back. */
  aws_region?: string; aws_access_key_set?: boolean
}
/** Why the voice service did not let Selu in. */
export type VoiceRefusal = 'credentials' | 'not_permitted' | 'model_unavailable' | 'unreachable' | 'other' | 'not_set_up'
export type VoiceCheck = { ok: boolean; reason?: VoiceRefusal }
export type VoiceOffering = {
  kind: VoiceKind; provider_id: string; models: string[]
  voices: Array<{ id: string; languages: string[] }>; default_voice: string; provider_ready: boolean
  /** This service's voice is reached with an AWS access key entered with the voice. */
  needs_aws_access_key?: boolean
}
export type VoiceSettingsView = {
  settings: VoiceSettings; offerings: VoiceOffering[]; silence_seconds: { min: number; max: number }
  /** The chosen service has what it needs to be tried. */
  ready?: boolean
  /** Why the service last refused, until a connection opens again. */
  problem?: { reason: VoiceRefusal; at: string } | null
  aws_regions?: string[]
}
export type VoiceSettingsInput = Omit<VoiceSettings, 'silence_seconds' | 'aws_access_key_set'> & {
  silence_seconds?: number; aws_access_key_id?: string; aws_secret_access_key?: string
}
export type UsageSummary = { generated_at: string; today: UsagePeriod; last_7_days: UsagePeriod; last_30_days: UsagePeriod }

export const connectionsApi = {
  list: () => apiRequest<Provider[]>('/api/v1/providers'),
  configure: (id: string, input: ProviderConfiguration) => apiRequest<Provider>(`/api/v1/providers/${encodeURIComponent(id)}/configuration`, json('PUT', input)),
  remove: (id: string) => apiRequest<void>(`/api/v1/providers/${encodeURIComponent(id)}/configuration`, { method: 'DELETE' }),
  test: (id: string) => apiRequest<{ ok: boolean }>(`/api/v1/providers/${encodeURIComponent(id)}/connection-test`, json('POST')),
  models: (id: string) => apiRequest<ModelInfo[]>(`/api/v1/providers/${encodeURIComponent(id)}/models`),
  modelDefaults: () => apiRequest<ModelDefaults>('/api/v1/agents'),
  setModelDefaults: (input: ModelDefaultsInput) => apiRequest<void>('/api/v1/agents/defaults', json('PATCH', input)),
  usage: () => apiRequest<UsageSummary>('/api/v1/usage'),
  voice: () => apiRequest<VoiceSettingsView>('/api/v1/voice/settings'),
  setVoice: (input: VoiceSettingsInput) => apiRequest<VoiceSettingsView>('/api/v1/voice/settings', json('PUT', input)),
  checkVoice: () => apiRequest<VoiceCheck>('/api/v1/voice/settings/check', json('POST', {})),
}
