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
  /** The skill this group comes with and where it stands for this person. Absent for a phone, for Selu's own, and on an older Selu. */
  skill?: { id: string; status: 'connected' | 'needs_you' | 'waiting' | 'nothing_needed' | (string & {}) } | null
}

/**
 * What is wrong with a row, in the server's own sentence. For something that
 * is looked at on a timer the server also says whether looking again can
 * help, whether a look is running right now, since when it could not be read
 * and when the next try by itself is. A server that says none of that offers
 * no "try again".
 */
export type WatchProblem = {
  code: 'tool_failed' | 'bad_result' | 'not_set_up' | 'blocked' | (string & {})
  message: string
  can_retry?: boolean
  retrying?: boolean
  since?: string | null
  next_try_at?: string | null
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
  problem: WatchProblem | null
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
/** What adding a page or a feed answers with: its row, which of the two Selu found it to be, and whether it was being watched already. */
export type AddedWatch = { item: WatchItem; kind: 'feed' | 'page' | (string & {}); already_watched?: boolean }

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
  /** "Try again": the rest is over and it is looked at once now. Answers with the row as it is then — well again, still not readable, or still trying. */
  retry: async (id: string) => (await apiRequest<{ item: WatchItem }>(`/api/v1/sources/${encodeURIComponent(id)}/retry`, { method: 'POST' })).item,
  /** For administrators: what anyone's Selu could not read last time it looked, and which case it was. */
  failingChecks: async () => (await apiRequest<{ checks: FailingCheck[] }>('/api/v1/system/checks')).checks,
  change: async (id: string, change: WatchChange) => (await apiRequest<{ item: WatchItem }>(`/api/v1/sources/${encodeURIComponent(id)}`, {
    method: 'PATCH', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(change),
  })).item,
}

/**
 * Something that could not be read last time, as an administrator sees it:
 * whose it is, which case it was (`cause`, a fixed code — never what a skill
 * or a page said), since when and how often.
 */
export type FailingCheck = {
  id: string
  name: string
  person: string | null
  provider: { id: string; origin: string | null; name: string }
  watch: string
  tool: string | null
  code: string
  cause: string
  first_failed_at: string | null
  last_failed_at: string | null
  failed_count: number
  in_a_row: number
  resting_until: string | null
  next_try_at: string | null
  last_ok_at: string | null
}
export const FAILING_CHECKS_KEY = ['system', 'checks'] as const

/** What a row with a problem offers: one more look, the way to where it is put right, or nothing. */
export function problemHelp(item: Pick<WatchItem, 'problem'>): 'retry' | 'fix' | null {
  const problem = item.problem
  if (!problem) return null
  if (problem.code === 'not_set_up' || problem.code === 'blocked') return 'fix'
  return problem.can_retry ? 'retry' : null
}

/** The skill a group's person can connect themselves right now: one that still needs something only they can give. */
export function connectableSkill(group: Pick<WatchGroup, 'provider'>): string | null {
  const skill = group.provider.skill
  return skill && skill.status === 'needs_you' && skill.id ? skill.id : null
}

/** Whether a row's problem is put right by connecting its skill, here and by this person. */
export function rowConnects(group: Pick<WatchGroup, 'provider'>, item: Pick<WatchItem, 'problem'>): string | null {
  return item.problem?.code === 'not_set_up' ? connectableSkill(group) : null
}

/** Whether a look is running on any row, so the list is asked for again until it is over. */
export function anyRetrying(list: WatchList | undefined): boolean {
  return Boolean(list?.watching.some((group) => group.items.some((item) => item.problem?.retrying)))
}

/** When the next try by itself is, if that is still ahead and worth saying. */
export function nextTryAt(item: Pick<WatchItem, 'problem'>, now: number): string | null {
  const problem = item.problem
  if (!problem?.can_retry || problem.retrying || !problem.next_try_at) return null
  const at = Date.parse(problem.next_try_at)
  return Number.isFinite(at) && at > now ? problem.next_try_at : null
}

/** How a fixed cause code is worded for an administrator. Unknown codes fall under `other`. */
export type CauseKind = 'timedOut' | 'startFailed' | 'busy' | 'callFailed' | 'toolError' | 'badAnswer' | 'notStored' | 'badAddress' | 'notPublic' | 'unreachable' | 'tooLarge' | 'notOffered' | 'notInstalled' | 'notSetUp' | 'blocked' | 'other'
export function causeKind(cause: string): CauseKind {
  if (cause.startsWith('call_failed')) return 'callFailed'
  switch (cause) {
    case 'timed_out': return 'timedOut'
    case 'start_failed': return 'startFailed'
    case 'busy': return 'busy'
    case 'tool_error': return 'toolError'
    case 'not_json': case 'items_missing': case 'not_readable': case 'bad_result': return 'badAnswer'
    case 'not_stored': return 'notStored'
    case 'bad_address': return 'badAddress'
    case 'not_public': return 'notPublic'
    case 'unreachable': return 'unreachable'
    case 'too_large': return 'tooLarge'
    case 'unknown_tool': case 'no_longer_declared': return 'notOffered'
    case 'not_installed': return 'notInstalled'
    case 'not_set_up': return 'notSetUp'
    case 'blocked': return 'blocked'
    default: return 'other'
  }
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
