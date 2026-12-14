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
}
export type ModelDefaultsInput = {
  provider_id?: string; model_id?: string; temperature?: number
  image_provider_id?: string; image_model_id?: string
  utility_provider_id?: string; utility_model_id?: string
}

/** Requests and tokens added up. `input_tokens` already includes the cached parts. */
export type UsageCounts = { calls: number; input_tokens: number; output_tokens: number; cache_read_tokens: number; cache_write_tokens: number }
export type UsagePeriod = {
  since: string
  totals: UsageCounts
  by_role: Array<UsageCounts & { role: string }>
  by_model: Array<UsageCounts & { provider_id: string; model_id: string }>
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
}
