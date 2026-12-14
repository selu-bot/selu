import { describe, expect, it } from 'vitest'
import { aiServicesStatus, countText, messagingStatus, peopleStatus, skillsStatus, updatesStatus } from './overview'

describe('System overview statuses', () => {
  it('puts a skill that needs set-up before an update, and an update before "ready"', () => {
    const ready = { setup_complete: true, update_available: false }
    expect(skillsStatus([])).toEqual({ kind: 'none', tone: 'neutral', count: 0 })
    expect(skillsStatus([ready, ready])).toEqual({ kind: 'ready', tone: 'success', count: 2 })
    expect(skillsStatus([ready, { ...ready, update_available: true }])).toEqual({ kind: 'update', tone: 'info', count: 1 })
    expect(skillsStatus([{ ...ready, update_available: true }, { setup_complete: false, update_available: false }])).toEqual({ kind: 'setup', tone: 'warning', count: 1 })
  })

  it('warns when no AI service is connected or no main model is chosen', () => {
    expect(aiServicesStatus([{ configured: false }], true).kind).toBe('none')
    expect(aiServicesStatus([{ configured: true }, { configured: false }], false)).toEqual({ kind: 'no-model', tone: 'warning', count: 1 })
    expect(aiServicesStatus([{ configured: true }, { configured: true }], true)).toEqual({ kind: 'connected', tone: 'success', count: 2 })
  })

  it('does not warn about the model before the choice has loaded', () => {
    expect(aiServicesStatus([{ configured: true }], undefined).kind).toBe('connected')
  })

  it('counts people and only the messaging channels that are in use', () => {
    expect(peopleStatus([{}, {}, {}]).count).toBe(3)
    expect(messagingStatus([{ active: false }])).toEqual({ kind: 'none', tone: 'neutral', count: 0 })
    expect(messagingStatus([{ active: true }, { active: false }, { active: true }])).toEqual({ kind: 'active', tone: 'success', count: 2 })
  })

  it('says an update is running before it says one is waiting', () => {
    expect(updatesStatus({ active_job_id: 'job', update_available: true }).kind).toBe('working')
    expect(updatesStatus({ active_job_id: '', update_available: true })).toEqual({ kind: 'waiting', tone: 'warning', count: 1 })
    expect(updatesStatus({ active_job_id: '', update_available: false }).kind).toBe('current')
  })

  it('uses the singular text for exactly one', () => {
    expect(countText(1, '{count} person', '{count} people')).toBe('1 person')
    expect(countText(0, '{count} person', '{count} people')).toBe('0 people')
    expect(countText(4, '{count} Person', '{count} Personen')).toBe('4 Personen')
  })
})
