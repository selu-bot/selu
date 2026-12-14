import { describe, expect, it } from 'vitest'
import { applyCard, cardFromEvent, isOpenCard, type Card } from './forYouApi'

const card = (id: string, created_at: string, status: Card['status'] = 'pending'): Card => ({
  id, kind: 'heads_up', title: `Card ${id}`, body_md: 'Body', why: 'Why', importance: 70, urgency: 'now',
  decision: 'notify', status, actions: [], created_at, delivered_at: null, seen_at: null,
})

describe('For you cards from the events stream', () => {
  it('adds a new card on top, newest first', () => {
    const cards = applyCard([card('a', '2026-12-14T08:00:00.000Z')], card('b', '2026-12-14T09:00:00.000Z'))
    expect(cards.map((item) => item.id)).toEqual(['b', 'a'])
  })

  it('updates a card in place instead of showing it twice', () => {
    const before = [card('b', '2026-12-14T09:00:00.000Z'), card('a', '2026-12-14T08:00:00.000Z')]
    const cards = applyCard(before, { ...card('a', '2026-12-14T08:00:00.000Z', 'seen'), title: 'Changed' })
    expect(cards.map((item) => item.id)).toEqual(['b', 'a'])
    expect(cards[1].title).toBe('Changed')
    expect(cards[1].status).toBe('seen')
  })

  it('drops a card that was dismissed somewhere else', () => {
    const before = [card('a', '2026-12-14T08:00:00.000Z')]
    expect(applyCard(before, card('a', '2026-12-14T08:00:00.000Z', 'dismissed'))).toEqual([])
    expect(applyCard(before, card('c', '2026-12-14T10:00:00.000Z', 'expired'))).toEqual(before)
  })

  it('keeps what needs an answer in front, as the server orders it', () => {
    const question = { ...card('q', '2026-12-14T07:00:00.000Z'), kind: 'question' }
    const cards = applyCard([card('b', '2026-12-14T09:00:00.000Z'), card('a', '2026-12-14T08:00:00.000Z')], question)
    expect(cards.map((item) => item.id)).toEqual(['q', 'b', 'a'])
  })

  it('takes a card out when it is put away and back in when it returns', () => {
    const before = [card('a', '2026-12-14T08:00:00.000Z')]
    const away = applyCard(before, { ...card('a', '2026-12-14T08:00:00.000Z', 'snoozed'), snoozed_until: '2026-12-15T07:00:00.000Z' })
    expect(away).toEqual([])
    expect(applyCard(away, card('a', '2026-12-14T08:00:00.000Z', 'delivered')).map((item) => item.id)).toEqual(['a'])
  })

  it('knows which cards are still in front of the user', () => {
    expect(isOpenCard(card('a', '', 'delivered'))).toBe(true)
    expect(isOpenCard(card('a', '', 'opened'))).toBe(true)
    expect(isOpenCard(card('a', '', 'acted'))).toBe(false)
  })

  it('reads the card out of a stream event and ignores anything else', () => {
    const event = { id: 4, conversation_id: 'main', type: 'card.created', payload: { card: card('a', '2026-12-14T08:00:00.000Z') } }
    expect(cardFromEvent(JSON.stringify(event))?.id).toBe('a')
    expect(cardFromEvent(JSON.stringify({ payload: {} }))).toBeNull()
    expect(cardFromEvent('not json')).toBeNull()
    expect(cardFromEvent(undefined)).toBeNull()
  })
})

describe('times the server writes without a zone', () => {
  it('are read as UTC', async () => {
    const { serverTime } = await import('./ForYou')
    expect(serverTime('2026-12-14 09:30:00')).toBe('2026-12-14T09:30:00Z')
    expect(serverTime('2026-12-14T09:30:00.000Z')).toBe('2026-12-14T09:30:00.000Z')
    expect(serverTime('2026-12-14T09:30:00+01:00')).toBe('2026-12-14T09:30:00+01:00')
  })
})
