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
  /** Something the rule names is gone (a place removed or renamed on the phone, a person, something watched). `summary` says what. */
  no_longer_there?: boolean
}

/** A detail of something that can happen that a rule can ask a value of: the place, say. */
export type OfferedField = {
  field: string
  label: string
  /** Every value there is; only one of them can be picked. `null`: any value can be typed. */
  values: string[] | null
  seen_lately: string[]
}

/** Something that can happen that a rule can be about. */
export type OfferedKind = { kind: string; label: string; from: string | null; fields: OfferedField[]; person: boolean; watch: boolean }

/** What a rule that is kept every time can be built from. */
export type Offered = { kinds: OfferedKind[]; people: { id: string; name: string }[]; watches: { id: string; name: string }[] }

/** What is picked for a rule that is kept every time. */
export type NewMatch = { kinds: string[]; where?: Record<string, string>; person?: string; watch?: string }

/** A new rule: in words only, or with what it matches. */
export type NewRule = { effect: RuleEffect; text?: string; match?: NewMatch; each_time?: boolean; even_in_quiet_hours?: boolean }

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
/** `recipient`: set when it only holds for one person the skill reaches, by the name they are known by. */
export type StandingChoice = { id: string; what: string; skill: string | null; since: string; recipient?: string | null }

export const RULES_KEY = ['rules'] as const
export const MATCHABLE_KEY = ['rules', 'matchable'] as const
export const CHOICES_KEY = ['selu', 'choices'] as const
export const LESSONS_KEY = ['lessons'] as const
const json = (method: string, body: unknown) => ({ method, headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) })
const rule = (id: string) => `/api/v1/rules/${encodeURIComponent(id)}`

export const rulesApi = {
  list: () => apiRequest<{ rules: Rule[]; week: Week }>('/api/v1/rules'),
  add: (input: NewRule) => apiRequest<Rule>('/api/v1/rules', json('POST', input)),
  matchable: () => apiRequest<Offered>('/api/v1/rules/matchable'),
  switch: (id: string, on: boolean) => apiRequest<Rule>(rule(id), json('PATCH', { on })),
  remove: (id: string) => apiRequest<void>(rule(id), { method: 'DELETE' }),
  lessons: () => apiRequest<{ lessons: Lesson[]; turns_looked_at: number }>('/api/v1/lessons'),
  lesson: (id: string, action: 'pause' | 'activate' | 'reject') => apiRequest<void>(`/api/v1/lessons/${encodeURIComponent(id)}`, json('POST', { action })),
  choices: () => apiRequest<{ choices: StandingChoice[] }>('/api/v1/selu/choices'),
  withdrawChoice: (id: string) => apiRequest<void>(`/api/v1/selu/choices/${encodeURIComponent(id)}`, { method: 'DELETE' }),
  forgetLessons: () => apiRequest<void>('/api/v1/lessons', { method: 'DELETE' }),
}
