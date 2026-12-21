// "What I decided lately": the things that came in and what the Selu did
// with each (`/api/v1/decisions`), and the person's say about a decision
// that was wrong. A lesson that comes back from `say` is kept only when the
// person accepts it, as an ordinary rule in words (`rulesApi.add`).
import { apiRequest } from '../../api'
import type { RuleEffect } from './rulesApi'

/** `told`: on a card of its own. `in_summary`: part of a summary. `kept`: waits for the next summary. `not_told`: let go. `looking`: not decided yet. */
export type Outcome = 'told' | 'in_summary' | 'kept' | 'not_told' | 'looking' | (string & {})

export type Decision = {
  id: string
  /** What it was called where it came from. */
  title: string
  /** Where it came from and what kind of thing it is, in the person's language; either can be empty. */
  from: string
  what: string
  came_at: string
  outcome: Outcome
  /** Why, in one plain sentence. */
  reason: string
  card_id: string | null
  /** What the person said about it already. */
  said: Said | null | (string & {})
  can_tell_now: boolean
}

export type Said = 'should_have_told' | 'not_needed'
export type Show = 'all' | 'not_told' | 'told'
export type DecisionPage = { decisions: Decision[]; next_before: string | null; shown_days: number }

/** The general lesson the Selu draws from what was said. Not kept yet. */
export type LessonDraft = { effect: RuleEffect; text: string; worded_by_selu: boolean }

export const DECISIONS_KEY = ['decisions'] as const
const json = (body: unknown) => ({ method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) })
const one = (id: string) => `/api/v1/decisions/${encodeURIComponent(id)}`

export const decisionsApi = {
  list: (show: Show, before?: string | null) => {
    const query = new URLSearchParams({ limit: '20' })
    if (show !== 'all') query.set('show', show)
    if (before) query.set('before', before)
    return apiRequest<DecisionPage>(`/api/v1/decisions?${query}`)
  },
  say: (id: string, said: Said, words: string) => apiRequest<LessonDraft>(`${one(id)}/say`, json(words.trim() ? { said, words: words.trim() } : { said })),
  tellNow: (id: string) => apiRequest<{ id: string }>(`${one(id)}/tell`, json({})),
}
