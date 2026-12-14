// The notes the Selu keeps for a person (`/api/v1/memories`). `source` tells
// the two kinds apart: `manual` and `agent` are what the person told it,
// `observed` is what it noticed on its own, with where and when it saw it.
import { apiRequest } from '../../api'

export type Note = {
  id: string
  memory: string
  tags: string
  source: 'manual' | 'agent' | 'observed' | (string & {})
  /** Where and when it was seen, as a ready sentence. Stays after the person confirmed the note. */
  origin_line: string | null
  seen_at: string | null
  /** When a noticed note is forgotten unless it comes up again. */
  expires_at: string | null
  confirmed_at: string | null
  updated_at: string
}

export const MEMORIES_KEY = ['memories'] as const
const note = (id: string, suffix = '') => `/api/v1/memories/${encodeURIComponent(id)}${suffix}`

export const memoriesApi = {
  list: () => apiRequest<Note[]>('/api/v1/memories'),
  /** Rewriting a noticed note makes it the person's own. */
  update: (id: string, memory: string, tags: string) => apiRequest<void>(note(id), { method: 'PUT', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ memory, tags }) }),
  remove: (id: string) => apiRequest<void>(note(id), { method: 'DELETE' }),
  /** "That's right": the note becomes a told one and is no longer forgotten. */
  confirm: (id: string) => apiRequest<void>(note(id, '/confirm'), { method: 'POST' }),
  /** Forget what was noticed in one watched thing. Notes the person confirmed stay. */
  forgetNoticed: (sourceId: string) => apiRequest<{ removed: number }>(`/api/v1/memories/noticed?source_id=${encodeURIComponent(sourceId)}`, { method: 'DELETE' }),
}
