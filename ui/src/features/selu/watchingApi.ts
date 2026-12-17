// "What I watch" (`GET /api/v1/watching`, `PATCH /api/v1/sources/{id}`).
// Everything a row says — its name, how often, why, what is wrong — is the
// server's own wording in the person's language; nothing here knows a
// particular skill or device.
import { apiRequest } from '../../api'

export type ProviderOrigin = 'skill' | 'device' | 'core'
export type ProviderStatus = 'ok' | 'partial' | 'ignored'
/**
 * Something in what a provider said about itself that could not be used: a
 * stable code, where it was found, and what is wrong in the person's language.
 */
export type DeclarationProblem = { code: string; at: string; message?: string | null }
/** What is to be said about a provider as a whole: a stable code and one sentence in the person's language. */
export type ProviderProblem = { code: 'needs_newer_selu' | 'unreadable' | 'not_set_up' | 'nothing_here' | 'partial' | (string & {}); message: string }
/** Something a provider says it can watch, named in the person's language. There before the skill is set up. */
export type DeclaredThing = { id: string; name: string }
export type WatchProvider = {
  /** `<origin>:<id>`; for a skill the id is the one of the skill's part that declared it. */
  id: string
  origin: ProviderOrigin | (string & {})
  name: string
  status: ProviderStatus | (string & {})
  needs_newer_selu: boolean
  problem?: ProviderProblem | null
  problems: DeclarationProblem[]
  declared?: DeclaredThing[] | null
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
  /** One finished sentence: "You're waiting for the roofer's offer." */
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

/**
 * Where new things of one kind go (`GET /api/v1/destinations`): the places
 * that could take them and the one the person chose. `chosen` is null until
 * they chose, unless only one place could take them.
 */
export type Destination = { concept: 'event' | 'task' | (string & {}); chosen: string | null; options: DestinationOption[] }
export type DestinationOption = { provider_id: string; name: string; /** On the person's phone rather than on the server. */ on_device: boolean }

export const WATCHING_KEY = ['watching'] as const
export const DESTINATIONS_KEY = ['destinations'] as const

export const watchingApi = {
  list: () => apiRequest<WatchList>('/api/v1/watching'),
  destinations: async () => (await apiRequest<{ destinations: Destination[] }>('/api/v1/destinations')).destinations,
  /** Choose where new ones go; `null` means "ask me". Answers with every destination as it is now. */
  chooseDestination: async (concept: string, providerId: string | null) => (await apiRequest<{ destinations: Destination[] }>(`/api/v1/destinations/${encodeURIComponent(concept)}`, {
    method: 'PUT', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ provider_id: providerId }),
  })).destinations,
  change: async (id: string, change: WatchChange) => (await apiRequest<{ item: WatchItem }>(`/api/v1/sources/${encodeURIComponent(id)}`, {
    method: 'PATCH', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(change),
  })).item,
}

/** The kinds of new things the web can name. Anything else is left to the Selu to ask about in chat. */
const NAMED_CONCEPTS = ['event', 'task']

/** What there really is to choose: only where more than one place could take something new. */
export function destinationChoices(destinations: Destination[] | undefined): Destination[] {
  return (destinations ?? []).filter((entry) => NAMED_CONCEPTS.includes(entry.concept) && entry.options.length > 1)
}

/** The list with one row replaced by what the server answered after a change. */
export function withChangedItem(list: WatchList | undefined, item: WatchItem): WatchList | undefined {
  if (!list) return list
  return { watching: list.watching.map((group) => ({ ...group, items: group.items.map((current) => current.id === item.id ? item : current) })) }
}
