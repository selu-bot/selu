// "What I can do" (`GET /api/v1/skills`): the skills a person has, what each
// needs from them, and giving it (`PUT /api/v1/skills/{id}/connection`).
// Names, labels, hints and every sentence are the server's own wording in the
// person's language; a field's `capability_id` and `name` are only ever sent
// back, never shown.
import { apiRequest } from '../../api'

export type SkillStatus = 'connected' | 'needs_you' | 'waiting' | 'nothing_needed' | 'paused'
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
  /** What this skill connects by steps it leads through itself, and where each stands. */
  connections?: SkillLink[]
}
/** One thing a skill connects by its own steps. `capability_id` is only ever sent back. */
export type SkillLink = {
  capability_id: string
  state: 'not_connected' | 'connected' | 'needs_connecting' | 'paused' | (string & {})
  /** What the skill calls the connected account. */
  account?: string | null
  /** Why it ended, in the skill's own words. */
  message?: string | null
  /** `paused`: when it carries on by itself. */
  until?: string | null
  can_connect: boolean
  can_disconnect: boolean
}
export type StepField = { name: string; label: string; type: 'text' | 'secret' | 'phone' | 'email' | 'number' | 'code' | (string & {}); hint?: string | null; required: boolean }
/** One step of connecting, as the skill decided it. `rev` goes up whenever the step changed. */
export type ConnectStep = {
  session: string
  capability_id: string
  rev: number
  state: 'input' | 'show' | 'done' | 'failed' | (string & {})
  title?: string | null
  text?: string | null
  code?: string | null
  image?: { media_type: string; data: string } | null
  link?: { url: string; label?: string | null } | null
  fields: StepField[]
  expires_at?: string | null
  can_refresh: boolean
  account?: string | null
  can_retry: boolean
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
  /** Begin the steps a skill leads through itself. */
  startConnect: async (id: string, capabilityId: string) => (await apiRequest<{ step: ConnectStep }>(path(id, '/connect'), json('POST', { capability_id: capabilityId }))).step,
  /** The step a session is at; waits up to 20 seconds for one newer than `after`. */
  connectStep: async (id: string, session: string, after: number, signal?: AbortSignal) =>
    (await apiRequest<{ step: ConnectStep }>(path(id, `/connect/${encodeURIComponent(session)}?after=${after}&wait_s=20`), { signal })).step,
  submitStep: async (id: string, session: string, values: Record<string, string>) =>
    (await apiRequest<{ step: ConnectStep }>(path(id, `/connect/${encodeURIComponent(session)}`), json('POST', { values }))).step,
  refreshStep: async (id: string, session: string) =>
    (await apiRequest<{ step: ConnectStep }>(path(id, `/connect/${encodeURIComponent(session)}/refresh`), { method: 'POST' })).step,
  cancelStep: async (id: string, session: string) =>
    (await apiRequest<{ step: ConnectStep }>(path(id, `/connect/${encodeURIComponent(session)}`), { method: 'DELETE' })).step,
  /** End the link: the skill undoes it on its side, then what it kept here is deleted. */
  disconnect: async (id: string, capabilityId: string) => (await apiRequest<{ skill: MySkill }>(path(id, '/disconnect'), json('POST', { capability_id: capabilityId }))).skill,
}

/** Whether a step is the end of connecting, one way or the other. */
/**
 * What leaving now would cost: while a step shows something to use on the
 * other side, giving the attempt up makes it stop working. `code` when it
 * is a code to type in, `shown` for anything else, `null` when nothing is
 * lost (nothing asked for yet, or the steps are over).
 */
export type LeavingLoses = 'code' | 'shown'
export function lostByLeaving(step: Pick<ConnectStep, 'state' | 'code'> | null | undefined): LeavingLoses | null {
  if (!step || step.state !== 'show') return null
  return step.code?.trim() ? 'code' : 'shown'
}
/** What a sheet with several things under way would lose: a code before anything else. */
export function worstLoss(losses: Iterable<LeavingLoses>): LeavingLoses | null {
  let worst: LeavingLoses | null = null
  for (const loss of losses) { if (loss === 'code') return 'code'; worst = loss }
  return worst
}

export const stepIsOver = (step: Pick<ConnectStep, 'state'>) => step.state === 'done' || step.state === 'failed'

/** How a step's field is typed: the input's type and the keyboard a phone shows for it. */
export function inputFor(field: Pick<StepField, 'type'>): { type: 'text' | 'tel' | 'email' | 'password'; inputMode?: 'numeric' | 'tel' | 'email' | 'text'; secret: boolean } {
  switch (field.type) {
    case 'secret': return { type: 'password', secret: true }
    case 'phone': return { type: 'tel', inputMode: 'tel', secret: false }
    case 'email': return { type: 'email', inputMode: 'email', secret: false }
    case 'number': return { type: 'text', inputMode: 'numeric', secret: false }
    default: return { type: 'text', inputMode: 'text', secret: false }
  }
}

/** What a step's form sends: every field that was typed into, trimmed. */
export function stepValues(fields: StepField[], typed: Record<string, string>): Record<string, string> {
  return Object.fromEntries(fields.map((field) => [field.name, (typed[field.name] ?? '').trim()] as const).filter(([, value]) => value !== ''))
}

/** The required fields of a step that are still empty. */
export function stepMissing(fields: StepField[], typed: Record<string, string>): string[] {
  return fields.filter((field) => field.required && !(typed[field.name] ?? '').trim()).map((field) => field.name)
}

/** Whole seconds until what a step shows runs out; `null` when it does not. Never below zero. */
export function secondsLeft(expiresAt: string | null | undefined, now: number): number | null {
  if (!expiresAt) return null
  const at = Date.parse(expiresAt)
  return Number.isNaN(at) ? null : Math.max(0, Math.ceil((at - now) / 1000))
}

/** `2:05` for what is left of a code. */
export function countdown(seconds: number): string {
  return `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, '0')}`
}

/** The picture of a step as something an `<img>` can show. Only the kinds the server lets through. */
export function imageSource(image: ConnectStep['image']): string | null {
  if (!image || !/^image\/(png|jpeg|gif|webp)$/.test(image.media_type) || !/^[A-Za-z0-9+/=]+$/.test(image.data)) return null
  return `data:${image.media_type};base64,${image.data}`
}

/** A step's link, only when it is a secure web address. */
export function safeLink(link: ConnectStep['link']): string | null {
  if (!link) return null
  try { return new URL(link.url).protocol === 'https:' ? link.url : null } catch { return null }
}

/** What identifies a field while its form is open. */
export const fieldKey = (field: Pick<SkillField, 'capability_id' | 'name'>) => `${field.capability_id}\u0000${field.name}`

/** How a status is shown: its tone, and whether it is the person's turn. */
export function statusTone(status: string): 'success' | 'warning' | 'info' | 'neutral' {
  return status === 'connected' ? 'success' : status === 'needs_you' ? 'warning' : status === 'waiting' || status === 'paused' ? 'info' : 'neutral'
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
