// "How I decide": the rules the Selu follows about what to tell
// (`/api/v1/rules`), the week in numbers, and what it learned about working
// with its person (`/api/v1/lessons`).
import { apiRequest } from '../../api'

export type RuleEffect = 'always_tell' | 'never_tell' | 'digest_only' | 'boost' | 'damp'

export type Rule = {
  id: string
  effect: RuleEffect | (string & {})
  /** What the rule is about, in the person's language. */
  text: string
  /** `stated`: the person said so. `feedback`: from "less / more like this". `learned`: the Selu noticed a habit. */
  origin: 'stated' | 'feedback' | 'learned' | (string & {})
  /** `proposed`: the Selu asked and waits for the answer on a card. */
  state: 'active' | 'off' | 'proposed' | (string & {})
  card_id: string | null
  created_at: string
  /** What the rule matches, when it says so: then it holds every time. `null`: words only. */
  match?: RuleMatch | null
}

/** What a rule matches, in words the server wrote in the person's language. */
export type RuleMatch = {
  /** One line: "Every time: Arriving at a place, Leaving a place · Place: Home · During quiet hours it waits for the morning". */
  summary: string
  each_time: boolean
  even_in_quiet_hours: boolean
}

/** What became of what the Selu said in the last seven days. */
export type Week = { told: number; opened: number; acted: number; put_aside: number; not_looked_at: number; useful: number; less_like_this: number }

export type Lesson = {
  id: string
  text: string
  kind: string
  /** `active`: followed. `candidate`: noticed, not sure enough yet. `paused`: switched off by the person. */
  status: 'active' | 'candidate' | 'paused' | (string & {})
  confidence_percent: number
  created_at: string
}

/** Something the person told their Selu to just do from now on. */
export type StandingChoice = { id: string; what: string; skill: string | null; since: string }

export const RULES_KEY = ['rules'] as const
export const CHOICES_KEY = ['selu', 'choices'] as const
export const LESSONS_KEY = ['lessons'] as const
const json = (method: string, body: unknown) => ({ method, headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) })
const rule = (id: string) => `/api/v1/rules/${encodeURIComponent(id)}`

export const rulesApi = {
  list: () => apiRequest<{ rules: Rule[]; week: Week }>('/api/v1/rules'),
  add: (effect: RuleEffect, text: string) => apiRequest<Rule>('/api/v1/rules', json('POST', { effect, text })),
  switch: (id: string, on: boolean) => apiRequest<Rule>(rule(id), json('PATCH', { on })),
  remove: (id: string) => apiRequest<void>(rule(id), { method: 'DELETE' }),
  lessons: () => apiRequest<{ lessons: Lesson[]; turns_looked_at: number }>('/api/v1/lessons'),
  lesson: (id: string, action: 'pause' | 'activate' | 'reject') => apiRequest<void>(`/api/v1/lessons/${encodeURIComponent(id)}`, json('POST', { action })),
  choices: () => apiRequest<{ choices: StandingChoice[] }>('/api/v1/selu/choices'),
  withdrawChoice: (id: string) => apiRequest<void>(`/api/v1/selu/choices/${encodeURIComponent(id)}`, { method: 'DELETE' }),
  forgetLessons: () => apiRequest<void>('/api/v1/lessons', { method: 'DELETE' }),
}
