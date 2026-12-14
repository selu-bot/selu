/**
 * What each card on the System overview says about its area. These functions
 * turn the data the area's own page already loads into one short status; the
 * page turns the status into words.
 */
export type AreaTone = 'neutral' | 'success' | 'warning' | 'info'
export type AreaStatus<Kind extends string> = { kind: Kind; tone: AreaTone; count: number }

type SkillLike = { setup_complete: boolean; update_available: boolean }
export function skillsStatus(installed: readonly SkillLike[]): AreaStatus<'none' | 'setup' | 'update' | 'ready'> {
  const waiting = installed.filter((skill) => !skill.setup_complete).length
  if (waiting) return { kind: 'setup', tone: 'warning', count: waiting }
  const updates = installed.filter((skill) => skill.update_available).length
  if (updates) return { kind: 'update', tone: 'info', count: updates }
  if (!installed.length) return { kind: 'none', tone: 'neutral', count: 0 }
  return { kind: 'ready', tone: 'success', count: installed.length }
}

type ServiceLike = { configured: boolean }
export function aiServicesStatus(services: readonly ServiceLike[], mainModelChosen: boolean | undefined): AreaStatus<'none' | 'no-model' | 'connected'> {
  const connected = services.filter((service) => service.configured).length
  if (!connected) return { kind: 'none', tone: 'warning', count: 0 }
  // `undefined` means the model choice has not loaded; do not warn about it.
  if (mainModelChosen === false) return { kind: 'no-model', tone: 'warning', count: connected }
  return { kind: 'connected', tone: 'success', count: connected }
}

export function peopleStatus(people: readonly unknown[]): AreaStatus<'people'> {
  return { kind: 'people', tone: 'neutral', count: people.length }
}

type ChannelLike = { active: boolean }
export function messagingStatus(channels: readonly ChannelLike[]): AreaStatus<'none' | 'active'> {
  const active = channels.filter((channel) => channel.active).length
  return active ? { kind: 'active', tone: 'success', count: active } : { kind: 'none', tone: 'neutral', count: 0 }
}

type UpdateLike = { update_available: boolean; active_job_id: string }
export function updatesStatus(update: UpdateLike): AreaStatus<'working' | 'waiting' | 'current'> {
  if (update.active_job_id) return { kind: 'working', tone: 'info', count: 0 }
  if (update.update_available) return { kind: 'waiting', tone: 'warning', count: 1 }
  return { kind: 'current', tone: 'success', count: 0 }
}

/** Fill `{count}` and pick the singular text when there is exactly one. */
export function countText(count: number, one: string, many: string) {
  return (count === 1 ? one : many).replace('{count}', String(count))
}
