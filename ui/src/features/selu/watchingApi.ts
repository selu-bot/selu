// "What I watch" (`GET /api/v1/watching`, `PATCH /api/v1/sources/{id}`).
// Everything a row says — its name, how often, why, what is wrong — is the
// server's own wording in the person's language; nothing here knows a
// particular skill or device.
import { apiRequest } from '../../api'

export type ProviderOrigin = 'skill' | 'device' | 'core'
export type ProviderStatus = 'ok' | 'partial' | 'ignored'
/** Something in what a provider said about itself that could not be used: a stable code and where it was found. */
export type DeclarationProblem = { code: string; at: string }
export type WatchProvider = {
  /** `<origin>:<id>`; for a skill the id is the one of the skill's part that declared it. */
  id: string
  origin: ProviderOrigin | (string & {})
  name: string
  status: ProviderStatus | (string & {})
  needs_newer_selu: boolean
  problems: DeclarationProblem[]
}

export type WatchState = 'watching' | 'resting' | 'stopped' | 'paused' | 'busy'
export type WatchItem = {
  id: string
  name: string
  /** Looked at on a timer, sent by a device, or posted from outside. */
  arrives: 'polled' | 'device' | 'inbound' | (string & {})
  state: WatchState | (string & {})
  pace: 'rest' | 'slow' | 'normal' | 'fast' | null
  every_seconds: number | null
  /** A ready phrase: "every 2 minutes". */
  how_often: string
  /** A ready phrase or sentence: "because you're waiting for …". */
  reason: string | null
  last_checked_at: string | null
  problem: { code: string; message: string } | null
  stopped_by_user: boolean
  only_on_my_machine: boolean
  added_by_selu: boolean
  very_busy: boolean
}
export type WatchGroup = { provider: WatchProvider; items: WatchItem[] }
export type WatchList = { watching: WatchGroup[] }
export type WatchChange = { stopped?: boolean; only_on_my_machine?: boolean }

export const WATCHING_KEY = ['watching'] as const

export const watchingApi = {
  list: () => apiRequest<WatchList>('/api/v1/watching'),
  change: async (id: string, change: WatchChange) => (await apiRequest<{ item: WatchItem }>(`/api/v1/sources/${encodeURIComponent(id)}`, {
    method: 'PATCH', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(change),
  })).item,
}

/** The list with one row replaced by what the server answered after a change. */
export function withChangedItem(list: WatchList | undefined, item: WatchItem): WatchList | undefined {
  if (!list) return list
  return { watching: list.watching.map((group) => ({ ...group, items: group.items.map((current) => current.id === item.id ? item : current) })) }
}
