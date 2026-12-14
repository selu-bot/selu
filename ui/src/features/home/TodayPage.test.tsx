import { describe, expect, it } from 'vitest'
import type { Conversation } from '../../api'
import { canSaveTopic, filterConversations, groupConversationsByDay } from './TodayPage'

const conversation: Conversation = {
  id: 'conversation',
  channel_id: 'web',
  channel_name: 'Web',
  title: 'Result',
  status: 'open',
  kind: 'conversation',
  created_at: '2026-09-09T08:00:00.000Z',
  last_activity_at: '2026-09-09T08:00:00.000Z',
  active_run_id: null,
}

describe('Continuous Dayline save eligibility', () => {
  it('never allows an automation-owned scheduled result to be saved', () => {
    expect(canSaveTopic({ ...conversation, kind: 'schedule', can_save: true })).toBe(false)
    expect(canSaveTopic({ ...conversation, kind: 'schedule', can_save: undefined })).toBe(false)
  })

  it('preserves the API save guard for ordinary conversations', () => {
    expect(canSaveTopic(conversation)).toBe(true)
    expect(canSaveTopic({ ...conversation, can_save: false })).toBe(false)
  })
})


describe('The conversation list on Today', () => {
  const withActivity = (id: string, lastActivityAt: string, extra: Partial<Conversation> = {}): Conversation => ({
    ...conversation, id, created_at: lastActivityAt, last_activity_at: lastActivityAt, ...extra,
  })

  it('groups by the day in the person\'s timezone, newest day and newest conversation first', () => {
    const items = [
      withActivity('early', '2026-09-09T08:00:00Z'),
      withActivity('late-evening', '2026-09-08T22:30:00Z'),
      withActivity('late', '2026-09-09T11:30:00Z'),
      withActivity('working', '2026-09-09T10:00:00Z', { active_run_id: 'run-1' }),
      withActivity('broken', 'not a date'),
    ]
    expect(groupConversationsByDay(items, 'UTC').map((day) => [day.key, day.items.map((item) => item.id)])).toEqual([
      ['2026-09-09', ['late', 'working', 'early']],
      ['2026-09-08', ['late-evening']],
    ])
    // Half past ten in the evening UTC is already the next day in Berlin.
    expect(groupConversationsByDay(items, 'Europe/Berlin').map((day) => day.key)).toEqual(['2026-09-09'])
  })

  it('finds conversations by title, preview or channel, whatever the case', () => {
    const items = [
      withActivity('a', '2026-09-09T08:00:00Z', { title: 'Holiday plans' }),
      withActivity('b', '2026-09-09T09:00:00Z', { title: null, preview: 'Book the HOLIDAY flat' }),
      withActivity('c', '2026-09-09T10:00:00Z', { title: 'Taxes', channel_name: 'Telegram' }),
    ]
    expect(filterConversations(items, ' holiday ').map((item) => item.id)).toEqual(['a', 'b'])
    expect(filterConversations(items, 'telegram').map((item) => item.id)).toEqual(['c'])
    expect(filterConversations(items, '  ')).toBe(items)
  })
})
