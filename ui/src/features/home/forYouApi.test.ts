import { describe, expect, it } from 'vitest'
import { afterEach, vi } from 'vitest'
import { QueryClient } from '@tanstack/react-query'
import { ALL_CARDS_KEY, HOME_KEY, applyCard, cardFromEvent, dropCardEverywhere, forYouApi, inOrder, isOpenCard, oldestWaitingApproval, removedIdFromEvent, type Card } from './forYouApi'
import { askedInConversations, whereAsked } from './ForYou'
import { EVENT_TYPES, api, type WaitingApproval } from '../../api'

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

  it('drops a card live when the Selu puts it away, and shows it again when that is taken back', () => {
    const before = [card('b', '2026-12-14T09:00:00.000Z'), card('a', '2026-12-14T08:00:00.000Z', 'opened')]
    // What the server sends when the Selu has dealt with a card: `card.updated`, in the state the person's own done uses.
    const putAway = cardFromEvent(JSON.stringify({ id: 7, conversation_id: 'main', type: 'card.updated', payload: { card: { ...card('a', '2026-12-14T08:00:00.000Z', 'dismissed'), put_away_because: 'carried_out' } } }))
    expect(EVENT_TYPES).toContain('card.updated')
    const after = applyCard(before, putAway!)
    expect(after.map((item) => item.id)).toEqual(['b'])
    // Undo under "What I did": the card is back as it was, in its place.
    const back = cardFromEvent(JSON.stringify({ id: 8, conversation_id: 'main', type: 'card.updated', payload: { card: { ...card('a', '2026-12-14T08:00:00.000Z', 'opened'), put_away_because: null } } }))
    expect(applyCard(after, back!).map((item) => [item.id, item.status])).toEqual([['b', 'pending'], ['a', 'opened']])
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

describe('a card that is gone for good', () => {
  it('reads which card or entry an event is about, and ignores anything else', () => {
    expect(removedIdFromEvent(JSON.stringify({ payload: { card_id: 'a' } }), 'card_id')).toBe('a')
    expect(removedIdFromEvent({ payload: { entry_id: 'e' } }, 'entry_id')).toBe('e')
    expect(removedIdFromEvent({ payload: { entry_id: 'e' } }, 'card_id')).toBeNull()
    expect(removedIdFromEvent('not json', 'card_id')).toBeNull()
    expect(removedIdFromEvent(JSON.stringify({ payload: { card_id: '' } }), 'card_id')).toBeNull()
    expect(EVENT_TYPES).toContain('card.removed')
    expect(EVENT_TYPES).toContain('activity.removed')
  })

  it('leaves every list that is on screen, and only that card', () => {
    const cache = new QueryClient()
    const cards = [card('b', '2026-12-14T09:00:00.000Z'), card('a', '2026-12-14T08:00:00.000Z')]
    cache.setQueryData(HOME_KEY, { cards, other: 'kept' })
    cache.setQueryData(ALL_CARDS_KEY, { cards })
    dropCardEverywhere(cache, 'a')
    expect(cache.getQueryData<{ cards: Card[]; other: string }>(HOME_KEY)).toMatchObject({ cards: [{ id: 'b' }], other: 'kept' })
    expect(cache.getQueryData<{ cards: Card[] }>(ALL_CARDS_KEY)?.cards.map((item) => item.id)).toEqual(['b'])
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

describe('what waits for the person’s okay', () => {
  afterEach(() => vi.unstubAllGlobals())
  const asking = (id: string, created_at: string, status: Card['status'] = 'pending'): Card => ({ ...card(id, created_at, status), kind: 'approval' })
  const waiting = (extra: Partial<WaitingApproval>): WaitingApproval => ({
    id: 'p1', status: 'pending', mode: 'chat', tool_name: 'Send it', summary: 'May I send it?', risk: 'external', conversation_id: 'c1', run_id: 'r1',
    card_id: null, created_at: '2026-12-17T08:00:00Z', expires_at: '2026-12-18T08:00:00Z', decided_at: null, decided_via: null, outcome: null, ...extra,
  })

  it('comes first under "For you", before a question and before anything newer', () => {
    const question: Card = { ...card('q', '2026-12-14T09:30:00.000Z'), kind: 'question' }
    const cards = inOrder([card('new', '2026-12-14T10:00:00.000Z'), question, asking('ask', '2026-12-14T08:00:00.000Z')])
    expect(cards.map((item) => item.id)).toEqual(['ask', 'q', 'new'])
    expect(applyCard([card('new', '2026-12-14T10:00:00.000Z')], asking('ask', '2026-12-14T08:00:00.000Z')).map((item) => item.id)).toEqual(['ask', 'new'])
  })

  it('keeps the one that has waited longest above the composer, and none once all are answered', () => {
    const cards = [asking('later', '2026-12-14T10:00:00.000Z'), asking('first', '2026-12-14T08:00:00.000Z'), asking('done', '2026-12-14T07:00:00.000Z', 'acted'), card('other', '2026-12-14T06:00:00.000Z')]
    expect(oldestWaitingApproval(cards)?.id).toBe('first')
    expect(oldestWaitingApproval([asking('done', '2026-12-14T07:00:00.000Z', 'dismissed'), card('other', '2026-12-14T06:00:00.000Z')])).toBeNull()
  })

  it('goes away the moment it was answered somewhere else', () => {
    // The card closes on the stream, and the event that says so is listened for.
    expect(applyCard([asking('ask', '2026-12-14T08:00:00.000Z')], asking('ask', '2026-12-14T08:00:00.000Z', 'acted'))).toEqual([])
    expect(EVENT_TYPES).toContain('approval.decided')
    expect(EVENT_TYPES).not.toContain('approval.queued')
  })

  it('lists what a conversation waits for, and leaves what is on a card to its card', () => {
    const list = [
      waiting({ id: 'chat', created_at: '2026-12-14 09:00:00' }),
      // Asked in another conversation: it carries that conversation, and it asked first.
      waiting({ id: 'earlier', conversation_id: 'conversation-other', created_at: '2026-12-14 08:00:00' }),
      // Nothing to show where it was asked: it waits here all the same.
      waiting({ id: 'nowhere', conversation_id: null, created_at: '2026-12-14 10:00:00' }),
      waiting({ id: 'on-card', mode: 'proactive', card_id: 'card-1' }),
      // The Selu asked on its own and the card is not made yet: the card will show it.
      waiting({ id: 'card-to-come', mode: 'proactive', card_id: null }),
      waiting({ id: 'answered', status: 'approved' }),
    ]
    expect(askedInConversations(list).map((approval) => approval.id)).toEqual(['earlier', 'chat', 'nowhere'])
    expect(EVENT_TYPES).toContain('approval.requested')
    expect(askedInConversations(undefined)).toEqual([])
  })

  it('names the conversation a question was asked in, when it has a title', () => {
    const copy = { askedInSeluChat: 'chat', askedInConversation: 'a conversation', askedInNamed: 'Asked in “{title}”' }
    expect(whereAsked({ conversation_title: 'Trip to Lisbon' }, false, copy)).toBe('Asked in “Trip to Lisbon”')
    expect(whereAsked({ conversation_title: '  ' }, false, copy)).toBe('a conversation')
    expect(whereAsked({ conversation_title: null }, false, copy)).toBe('a conversation')
    expect(whereAsked({}, false, copy)).toBe('a conversation')
    expect(whereAsked({ conversation_title: 'Trip to Lisbon' }, true, copy)).toBe('chat')
  })

  it('tells the server the answer was given in the browser', async () => {
    const fetch = vi.fn(async (_input: RequestInfo | URL, _init?: RequestInit) => new Response(null, { status: 204 }))
    vi.stubGlobal('document', { querySelector: () => null })
    vi.stubGlobal('fetch', fetch)
    await api.decideApproval('p1', true)
    expect(String(fetch.mock.calls[0]?.[0])).toContain('/api/v1/approvals/p1/decision')
    expect(JSON.parse(String(fetch.mock.calls[0]?.[1]?.body))).toEqual({ approved: true, via: 'web' })

    fetch.mockImplementationOnce(async () => new Response(JSON.stringify({ card: asking('ask', '2026-12-14T08:00:00.000Z', 'acted'), conversation_id: 'main', run: null }), { status: 200 }))
    await forYouApi.performAction('ask', 'a1')
    expect(String(fetch.mock.calls[1]?.[0])).toContain('/api/v1/cards/ask/actions/a1')
    expect(JSON.parse(String(fetch.mock.calls[1]?.[1]?.body))).toEqual({ via: 'web' })
  })
})
