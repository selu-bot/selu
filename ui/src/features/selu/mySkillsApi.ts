// "What I can do" (`GET /api/v1/skills`): the skills a person has, what each
// needs from them, and giving it (`PUT /api/v1/skills/{id}/connection`).
// Names, labels, hints and every sentence are the server's own wording in the
// person's language; a field's `capability_id` and `name` are only ever sent
// back, never shown.
import { apiRequest } from '../../api'

export type SkillStatus = 'connected' | 'needs_you' | 'waiting' | 'nothing_needed'
export type SkillField = {
  capability_id: string
  name: string
  label: string
  hint?: string | null
  required: boolean
  /** Hidden while typing. A stored value is never shown either way. */
  secret: boolean
  is_set: boolean
  set_at?: string | null
}
/** Whether what was given worked, in one sentence. Outcomes this page does not know are neutral. */
export type SkillCheck = { outcome: 'worked' | 'failed' | 'unsure' | 'checking' | 'incomplete' | 'waiting' | 'blocked' | 'none' | (string & {}); message: string }
export type MySkill = {
  id: string
  name: string
  status: SkillStatus | (string & {})
  status_line: string
  fields: SkillField[]
  /** The groups of "What I watch" that come with this skill. */
  provider_ids: string[]
  can_check: boolean
  check?: SkillCheck | null
}
export type FieldValue = { capability_id: string; name: string; value: string }

export const MY_SKILLS_KEY = ['my-skills'] as const

const json = (method: string, body: unknown): RequestInit => ({ method, headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) })
const path = (id: string, suffix = '') => `/api/v1/skills/${encodeURIComponent(id)}${suffix}`

export const mySkillsApi = {
  list: async () => (await apiRequest<{ skills: MySkill[] }>('/api/v1/skills')).skills,
  /** Store what was typed and try it. Blank values are left as they are. */
  save: (id: string, values: FieldValue[]) => apiRequest<{ skill: MySkill; check: SkillCheck }>(path(id, '/connection'), json('PUT', { values })),
  remove: async (id: string, field: Pick<SkillField, 'capability_id' | 'name'>) => (await apiRequest<{ skill: MySkill }>(path(id, `/connection/${encodeURIComponent(field.capability_id)}/${encodeURIComponent(field.name)}`), { method: 'DELETE' })).skill,
  check: (id: string) => apiRequest<{ skill: MySkill; check: SkillCheck }>(path(id, '/check'), { method: 'POST' }),
}

/** What identifies a field while its form is open. */
export const fieldKey = (field: Pick<SkillField, 'capability_id' | 'name'>) => `${field.capability_id}\u0000${field.name}`

/** How a status is shown: its tone, and whether it is the person's turn. */
export function statusTone(status: string): 'success' | 'warning' | 'info' | 'neutral' {
  return status === 'connected' ? 'success' : status === 'needs_you' ? 'warning' : status === 'waiting' ? 'info' : 'neutral'
}

/** The skills that wait for the person, first; the rest by name as the server sent them. */
export function inOrder(skills: MySkill[]): MySkill[] {
  return [...skills].sort((a, b) => Number(b.status === 'needs_you') - Number(a.status === 'needs_you'))
}

/** How many skills need something only this person can give. */
export function needingYou(skills: MySkill[] | undefined): number {
  return (skills ?? []).filter((skill) => skill.status === 'needs_you').length
}

/** What a form sends: only what was typed into. */
export function valuesToSend(fields: SkillField[], typed: Record<string, string>): FieldValue[] {
  return fields
    .map((field) => ({ capability_id: field.capability_id, name: field.name, value: (typed[fieldKey(field)] ?? '').trim() }))
    .filter((entry) => entry.value !== '')
}

/** The required fields that have neither a stored value nor a typed one. */
export function stillMissing(fields: SkillField[], typed: Record<string, string>): SkillField[] {
  return fields.filter((field) => field.required && !field.is_set && !(typed[fieldKey(field)] ?? '').trim())
}

/** Whether a field shows its input: not yet stored, or being replaced. */
export function showsInput(field: SkillField, replacing: ReadonlySet<string>): boolean {
  return !field.is_set || replacing.has(fieldKey(field))
}

/** The list with one skill replaced by what the server answered. */
export function withSkill(skills: MySkill[] | undefined, skill: MySkill): MySkill[] | undefined {
  return skills?.map((current) => current.id === skill.id ? skill : current)
}

/** How a check's sentence is shown. */
export function checkTone(check: Pick<SkillCheck, 'outcome'> | null | undefined): 'success' | 'error' | 'info' {
  return check?.outcome === 'worked' ? 'success' : check?.outcome === 'failed' ? 'error' : 'info'
}
