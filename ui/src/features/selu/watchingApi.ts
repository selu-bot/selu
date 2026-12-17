// "What I watch" (`GET /api/v1/watching`, `PATCH /api/v1/sources/{id}`), and
// the pages and feeds a person adds or removes by hand (`POST /api/v1/sources`
// with an address, `DELETE /api/v1/sources/{id}`).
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

/** `suggested`: the Selu's idea; nothing is looked at until the person says yes. */
export type WatchState = 'watching' | 'resting' | 'stopped' | 'paused' | 'busy' | 'suggested'
export type WatchItem = {
  id: string
  name: string
  /** Looked at on a timer, sent by a device, posted from outside, or reported the moment it happens. */
  arrives: 'polled' | 'device' | 'inbound' | 'live' | (string & {})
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
  /** Who added a page or a feed; null for what a skill, a phone or an address for other apps brings. */
  added_by?: 'selu' | 'user' | null
  /** The page's or feed's address. */
  address?: string | null
  /** A page or a feed: it can be taken away again, not only stopped. */
  removable?: boolean
  /**
   * Whether it arrives the moment it happens right now: `listening`,
   * `reconnecting` (trying again; the timer covers meanwhile) or `waiting`
   * (as many as this Selu holds open are open).
   */
  live?: 'listening' | 'reconnecting' | 'waiting' | (string & {}) | null
  very_busy: boolean
}
export type WatchGroup = { provider: WatchProvider; items: WatchItem[] }
export type WatchList = { watching: WatchGroup[] }
export type WatchChange = { stopped?: boolean; only_on_my_machine?: boolean }
/** What adding a page or a feed answers with: its row, and which of the two Selu found it to be. */
export type AddedWatch = { item: WatchItem; kind: 'feed' | 'page' | (string & {}) }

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
  /** Watch a page or a feed by its address. Selu sees for itself which of the two it is, and names it by its title when no name is given. */
  add: (url: string, name?: string) => apiRequest<AddedWatch>('/api/v1/sources', {
    method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ url, ...(name ? { name } : {}) }),
  }),
  /** Take a page or a feed away for good. */
  remove: (id: string) => apiRequest<void>(`/api/v1/sources/${encodeURIComponent(id)}`, { method: 'DELETE' }),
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

/** The list without one row; a group that came only with that row goes with it. */
export function withoutItem(list: WatchList | undefined, id: string): WatchList | undefined {
  if (!list) return list
  return {
    watching: list.watching
      .map((group) => ({ ...group, items: group.items.filter((item) => item.id !== id) }))
      .filter((group, index) => group.items.length > 0 || list.watching[index].items.length === 0),
  }
}

/** Whether something is in the list already. */
export function isWatched(list: WatchList | undefined, id: string): boolean {
  return Boolean(list?.watching.some((group) => group.items.some((item) => item.id === id)))
}
