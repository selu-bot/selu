// What the web reads about what the Selu did (`/api/v1/activity`) and about
// the person's paired phones (`/api/v1/devices`). The phones are read-only
// here; something the Selu did can be taken back where the server says so.
import { apiRequest, appPath } from '../../api'
import { ACTIVITY_EVENTS, ACTIVITY_REMOVED_EVENT, removedIdFromEvent, type ActivityEntry } from '../home/forYouApi'

/** `event_cursor`: where the events stream goes on after this page was read. */
export type ActivityPage = { entries: ActivityEntry[]; next_before: string | null; event_cursor?: number }
/** `done`: it is taken back. `queued`: it will be as soon as the phone that has to do it can be reached. */
export type UndoResult = { status: 'done' | 'queued'; entry: ActivityEntry }

export type PairedDevice = {
  id: string
  name: string
  platform: string
  model: string | null
  os_version: string | null
  app_version: string | null
  has_push_token: boolean
  /** One entry per thing the phone can share, plus `notifications`: its id and the state the phone reported. */
  capabilities: Record<string, unknown> | null
  /**
   * The same as rows: what the phone can share and whether it may notify,
   * each with the state the phone reported and its name in the person's
   * language. `label` is null for something nobody has named yet.
   */
  shares?: { id: string; state: unknown; label: string | null }[] | null
  last_seen_at: string | null
  /** When the phone last shared anything. */
  last_context_at: string | null
  created_at: string
}

export const ACTIVITY_KEY = ['activity'] as const
export const DEVICES_KEY = ['devices'] as const
export const ACTIVITY_PAGE_SIZE = 20

export const activityApi = {
  page: (before?: string) => {
    const params = new URLSearchParams({ limit: String(ACTIVITY_PAGE_SIZE) })
    if (before) params.set('before', before)
    return apiRequest<ActivityPage>(`/api/v1/activity?${params}`)
  },
  undo: (id: string) => apiRequest<UndoResult>(`/api/v1/activity/${encodeURIComponent(id)}/undo`, { method: 'POST' }),
  /** Delete one entry for good. */
  remove: (id: string) => apiRequest<void>(`/api/v1/activity/${encodeURIComponent(id)}`, { method: 'DELETE' }),
  devices: () => apiRequest<{ devices: PairedDevice[]; current_device_id: string | null }>('/api/v1/devices'),
}

/**
 * Listen for what the Selu does on the events stream, starting after the
 * cursor the list was read at: a new entry (`activity.created`) and one that
 * reads differently now (`activity.updated` — taken back, being taken back,
 * its details no longer kept), and one that was deleted (`activity.removed`).
 */
export function openActivityEvents(after: number, onEntry: (entry: ActivityEntry) => void, onGap: () => void, onRemoved?: (entryId: string) => void): EventSource {
  const source = new EventSource(appPath(`/api/v1/events?after=${after}`), { withCredentials: true })
  source.onerror = () => onGap()
  for (const type of ACTIVITY_EVENTS) {
    source.addEventListener(type, (raw) => {
      const entry = activityEntryFromEvent((raw as MessageEvent).data)
      if (entry) onEntry(entry)
    })
  }
  if (onRemoved) source.addEventListener(ACTIVITY_REMOVED_EVENT, (raw) => {
    const entryId = removedIdFromEvent((raw as MessageEvent).data, 'entry_id')
    if (entryId) onRemoved(entryId)
  })
  return source
}

export function activityEntryFromEvent(data: unknown): ActivityEntry | null {
  try {
    const event = (typeof data === 'string' ? JSON.parse(data) : data) as { payload?: { entry?: ActivityEntry } } | null
    const entry = event?.payload?.entry
    return entry && typeof entry.id === 'string' && typeof entry.summary === 'string' && typeof entry.created_at === 'string' ? entry : null
  } catch {
    return null
  }
}
