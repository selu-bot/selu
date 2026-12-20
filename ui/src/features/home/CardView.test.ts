import { describe, expect, it } from 'vitest'
import { closedLine, feedbackSide } from './CardView'
import { cardActions, type Card } from './forYouApi'
import { formatWhen, quietEntry } from './QuietLine'
import type { ActivityEntry } from './forYouApi'

const card = (extra: Partial<Card>): Card => ({
  id: 'a', kind: 'heads_up', title: 'Rain at five', body_md: 'Take an umbrella.', why: 'You are out then.', importance: 70, urgency: 'now',
  decision: 'notify', status: 'delivered', actions: [], created_at: '2026-12-14T08:00:00.000Z', delivered_at: null, seen_at: null,
  feedback: null, snoozed_until: null, ...extra,
})
const copy = { comesBack: 'back {time}', statusActed: 'acted', statusDismissed: 'dismissed', statusExpired: 'expired', statusAllowed: 'allowed', statusNotAllowed: 'not now', statusAskedTooLong: 'ran out' }

describe('what a card offers', () => {
  it('keeps the buttons the server sent, three at most', () => {
    const actions = [
      { id: 'a1', kind: 'tool', label: 'Move it to Thursday' },
      { id: 'a2', kind: 'reply', label: 'Tell me more' },
      { id: 'a3', kind: 'tool', label: 'Cancel it' },
      { id: 'a4', kind: 'tool', label: 'One too many' },
    ] as Card['actions']
    expect(cardActions(card({ actions })).map((action) => action.id)).toEqual(['a1', 'a2', 'a3'])
  })

  it('gives a card that asks its yes and its no, the yes first, and nothing else', () => {
    const actions = [
      { id: 'a2', kind: 'deny', label: 'Not now' },
      { id: 'a1', kind: 'approve', label: 'Allow' },
      { id: 'a3', kind: 'tool', label: 'Something a model added' },
    ] as Card['actions']
    expect(cardActions(card({ kind: 'approval', actions })).map((action) => action.kind)).toEqual(['approve', 'deny'])
    // On any other card a yes or a no means nothing.
    expect(cardActions(card({ actions })).map((action) => action.id)).toEqual(['a3'])
  })

  it('offers to link a skill again only when the button says which skill', () => {
    const actions = [
      { id: 'a1', kind: 'connect', label: 'Link again', skill_id: 'penpal' },
      { id: 'a2', kind: 'connect', label: 'Link nothing' },
    ] as Card['actions']
    expect(cardActions(card({ actions })).map((action) => action.id)).toEqual(['a1'])
  })

  it('says how a card that asked was answered', () => {
    const time = (value: string) => value
    expect(closedLine(card({ kind: 'approval', status: 'acted' }), copy, time)).toBe('allowed')
    expect(closedLine(card({ kind: 'approval', status: 'dismissed' }), copy, time)).toBe('not now')
    expect(closedLine(card({ kind: 'approval', status: 'expired' }), copy, time)).toBe('ran out')
    expect(closedLine(card({ kind: 'approval', status: 'pending' }), copy, time)).toBeNull()
  })

  it('ignores anything that is not a button it knows', () => {
    const actions = [{ id: 'a1', kind: 'device', label: 'Do it on the phone' }, { id: 'a2', kind: 'tool', label: ' ' }, null, { kind: 'tool', label: 'No id' }] as unknown as Card['actions']
    expect(cardActions(card({ actions }))).toEqual([])
    expect(cardActions(card({ actions: undefined as unknown as Card['actions'] }))).toEqual([])
  })
})

describe('what the person said about a card', () => {
  it('reads all four answers as one of two sides', () => {
    expect(feedbackSide('useful')).toBe('useful')
    expect(feedbackSide('more_like_this')).toBe('useful')
    expect(feedbackSide('less_like_this')).toBe('less')
    expect(feedbackSide('not_useful')).toBe('less')
    expect(feedbackSide(null)).toBeNull()
    expect(feedbackSide(undefined)).toBeNull()
  })
})

describe('a card that is no longer open', () => {
  const time = (value: string) => `<${value}>`
  it('says what became of it', () => {
    expect(closedLine(card({ status: 'acted' }), copy, time)).toBe('acted')
    expect(closedLine(card({ status: 'dismissed' }), copy, time)).toBe('dismissed')
    expect(closedLine(card({ status: 'expired' }), copy, time)).toBe('expired')
    expect(closedLine(card({ status: 'snoozed', snoozed_until: '2026-12-15T07:00:00Z' }), copy, time)).toBe('back <2026-12-15T07:00:00Z>')
  })

  it('says a card the Selu put away because it was dealt with is taken care of', () => {
    expect(closedLine(card({ status: 'dismissed', put_away_because: 'carried_out' }), copy, time)).toBe('acted')
    expect(closedLine(card({ status: 'dismissed', put_away_because: 'dealt_with_elsewhere' }), copy, time)).toBe('acted')
    // The person said it needs nothing, or put it away themselves: set aside.
    expect(closedLine(card({ status: 'dismissed', put_away_because: 'not_needed' }), copy, time)).toBe('dismissed')
    expect(closedLine(card({ status: 'dismissed', put_away_because: null }), copy, time)).toBe('dismissed')
  })

  it('says nothing while the card is open', () => {
    expect(closedLine(card({ status: 'seen' }), copy, time)).toBeNull()
    expect(closedLine(card({ status: 'snoozed' }), copy, time)).toBeNull()
  })
})

describe('the quiet line', () => {
  const entry = (id: string, kind: string, summary = `Entry ${id}`): ActivityEntry => ({ id, kind, summary, why: null, run_id: null, card_id: null, created_at: '2026-12-14T08:00:00.000Z' })

  it('is the newest thing the Selu did without telling', () => {
    expect(quietEntry([entry('1', 'told'), entry('2', 'stayed_quiet'), entry('3', 'looked')])?.id).toBe('2')
    expect(quietEntry([entry('1', 'held')])?.id).toBe('1')
  })

  it('is absent when it only told, did nothing, or nothing is known', () => {
    expect(quietEntry([entry('1', 'told'), entry('2', 'did')])).toBeNull()
    expect(quietEntry([entry('1', 'looked', ' ')])).toBeNull()
    expect(quietEntry([])).toBeNull()
    expect(quietEntry(undefined)).toBeNull()
  })

  it('gives the hour for today and the weekday too for other days', () => {
    const now = new Date('2026-12-14T12:00:00.000Z')
    expect(formatWhen('2026-12-14T08:05:00.000Z', 'de-DE', 'Europe/Berlin', now)).toMatch(/^0?9:05$/)
    expect(formatWhen('2026-12-13T08:05:00.000Z', 'de-DE', 'Europe/Berlin', now)).toMatch(/^So\.?,? 0?9:05$/)
    // Half past midnight in Berlin already belongs to the next day there.
    expect(formatWhen('2026-12-13T23:30:00.000Z', 'de-DE', 'Europe/Berlin', now)).toMatch(/^0?0:30$/)
  })
})
