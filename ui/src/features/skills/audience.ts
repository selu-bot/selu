import type { AudienceKind, InstalledSkill, SkillAudience } from './api'

/** What the admin has picked in the form: who it is for, and which people when it is not for everyone. */
export type AudienceChoice = { audience: AudienceKind; ids: string[] }

export const FOR_EVERYONE: AudienceChoice = { audience: 'everyone', ids: [] }

/** The form as it starts for an installed skill. */
export function choiceOf(current: Pick<SkillAudience, 'audience' | 'people'>): AudienceChoice {
  return { audience: current.audience, ids: current.audience === 'chosen' ? current.people.filter((person) => person.has).map((person) => person.id) : [] }
}

/** Switching to "chosen" starts with everyone ticked, so nobody loses the skill by the switch alone. */
export function withAudience(choice: AudienceChoice, audience: AudienceKind, everyone: string[]): AudienceChoice {
  if (audience === choice.audience) return choice
  return audience === 'everyone' ? FOR_EVERYONE : { audience, ids: [...everyone] }
}

export function withPerson(choice: AudienceChoice, id: string, has: boolean): AudienceChoice {
  const ids = choice.ids.filter((item) => item !== id)
  return { ...choice, ids: has ? [...ids, id] : ids }
}

export function sameChoice(left: AudienceChoice, right: AudienceChoice) {
  if (left.audience !== right.audience) return false
  if (left.audience === 'everyone') return true
  return left.ids.length === right.ids.length && left.ids.every((id) => right.ids.includes(id))
}

/** The people who have the skill now and would not after saving. */
export function losing(current: Pick<SkillAudience, 'people'>, choice: AudienceChoice): string[] {
  if (choice.audience === 'everyone') return []
  return current.people.filter((person) => person.has && !choice.ids.includes(person.id)).map((person) => person.display_name)
}

export type AudienceLine = { kind: 'everyone' } | { kind: 'nobody' } | { kind: 'one' } | { kind: 'many'; count: number }

/** What a skill's card says about who has it. A server that does not say is one where every skill is for everyone. */
export function audienceLine(skill: Pick<InstalledSkill, 'audience' | 'people_count'>): AudienceLine {
  if (skill.audience !== 'chosen') return { kind: 'everyone' }
  const count = skill.people_count ?? 0
  return count === 0 ? { kind: 'nobody' } : count === 1 ? { kind: 'one' } : { kind: 'many', count }
}
