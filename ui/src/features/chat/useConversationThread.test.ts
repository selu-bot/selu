import { describe, expect, it, vi } from 'vitest'
import { ApiError, api } from '../../api'
import { aboutFields, cardIsGone, cardSentWith, isSomethingToSee, pageIsInFront, placeMessage } from './useConversationThread'

describe('telling the server that a conversation is on screen', () => {
  it('is for what the phone would otherwise be notified of', () => {
    expect(isSomethingToSee({ type: 'run.updated', payload: { status: 'completed' } })).toBe(true)
    expect(isSomethingToSee({ type: 'run.updated', payload: { status: 'failed' } })).toBe(true)
    expect(isSomethingToSee({ type: 'run.error', payload: {} })).toBe(true)
    expect(isSomethingToSee({ type: 'approval.requested', payload: {} })).toBe(true)
  })

  it('is not for a run that is still under way or for anything else', () => {
    expect(isSomethingToSee({ type: 'run.updated', payload: { status: 'running' } })).toBe(false)
    expect(isSomethingToSee({ type: 'run.updated', payload: { status: 'waiting_for_approval' } })).toBe(false)
    expect(isSomethingToSee({ type: 'run.updated', payload: {} })).toBe(false)
    expect(isSomethingToSee({ type: 'message.text_delta', payload: { text: 'Hi' } })).toBe(false)
    expect(isSomethingToSee({ type: 'approval.decided', payload: {} })).toBe(false)
    expect(isSomethingToSee({ type: 'card.created', payload: {} })).toBe(false)
  })

  it('only counts a page that shows and has the focus', () => {
    expect(pageIsInFront({ visibilityState: 'visible', hasFocus: () => true })).toBe(true)
    // Another window is in front, or the tab is in the background.
    expect(pageIsInFront({ visibilityState: 'visible', hasFocus: () => false })).toBe(false)
    expect(pageIsInFront({ visibilityState: 'hidden', hasFocus: () => true })).toBe(false)
  })
})

describe('a message that is announced', () => {
  const message = (id: string, created_at: string) => ({ id, role: 'assistant', content: id, created_at, spoken: true }) as Parameters<typeof placeMessage>[1]

  it('goes to the end when it is the newest', () => {
    const before = [message('a', '2026-12-19T21:17:01.000Z'), message('b', '2026-12-19T21:17:05.000Z')]
    expect(placeMessage(before, message('c', '2026-12-19T21:17:09.000Z')).map((entry) => entry.id)).toEqual(['a', 'b', 'c'])
  })

  it('stands where it was said when its words were recognised late', () => {
    // The answer began before the question's words had been written down.
    const before = [message('answer-1', '2026-12-19T21:17:01.000Z'), message('answer-2', '2026-12-19T21:17:09.000Z')]
    expect(placeMessage(before, message('objection', '2026-12-19T21:17:05.000Z')).map((entry) => entry.id)).toEqual(['answer-1', 'objection', 'answer-2'])
  })

  it('goes to the end when it was written, whatever the clocks say', () => {
    const before = [message('a', '2026-12-19T21:17:05.000Z')]
    const written = { ...message('b', '2026-12-19T21:17:01.000Z'), spoken: false }
    expect(placeMessage(before, written).map((entry) => entry.id)).toEqual(['a', 'b'])
  })

  it('goes to the end when a time cannot be read', () => {
    const before = [message('a', '2026-12-19T21:17:01.000Z')]
    expect(placeMessage(before, message('b', 'soon')).map((entry) => entry.id)).toEqual(['a', 'b'])
  })
})

describe('what is sent while a card is being answered', () => {
  const about = { cardId: 'card-1', title: 'Karin asks about Friday' }

  it('is sent with the card beside the words, which stay as they were typed', async () => {
    const fetch = vi.fn(async (_input: RequestInfo | URL, _init?: RequestInit) => new Response(JSON.stringify({ run: { id: 'r1' } }), { status: 200 }))
    vi.stubGlobal('document', { querySelector: () => ({ getAttribute: () => '' }) })
    vi.stubGlobal('fetch', fetch)
    try {
      await api.send('main', 'Tell her Friday works', 'm1', [], cardSentWith('Tell her Friday works', about)?.cardId ?? null)
      expect(String(fetch.mock.calls[0]?.[0])).toContain('/api/v1/conversations/main/messages')
      expect(JSON.parse(String(fetch.mock.calls[0]?.[1]?.body))).toEqual({ text: 'Tell her Friday works', client_message_id: 'm1', about_card_id: 'card-1' })
      // Photos with no words: still nothing but the card beside them.
      await api.send('main', '', 'm2', [], cardSentWith('', about)?.cardId ?? null)
      expect(JSON.parse(String(fetch.mock.calls[1]?.[1]?.body))).toEqual({ text: '', client_message_id: 'm2', about_card_id: 'card-1' })
    } finally {
      vi.unstubAllGlobals()
    }
  })

  it('names no card when none is being answered, and a command is about none', async () => {
    expect(cardSentWith('Tell her Friday works', null)).toBeNull()
    expect(cardSentWith('/new', about)).toBeNull()
    const fetch = vi.fn(async (_input: RequestInfo | URL, _init?: RequestInit) => new Response(JSON.stringify({ run: { id: 'r1' } }), { status: 200 }))
    vi.stubGlobal('document', { querySelector: () => ({ getAttribute: () => '' }) })
    vi.stubGlobal('fetch', fetch)
    try {
      await api.send('main', '/new', 'm1', [], cardSentWith('/new', about)?.cardId ?? null)
      expect(JSON.parse(String(fetch.mock.calls[0]?.[1]?.body))).toEqual({ text: '/new', client_message_id: 'm1' })
    } finally {
      vi.unstubAllGlobals()
    }
  })

  it('shows at once what the server will return: the card by id and its title on one line', () => {
    expect(aboutFields({ cardId: 'card-1', title: 'Two\nlines ' })).toEqual({ about_card_id: 'card-1', about_card_title: 'Two lines' })
    expect(aboutFields(null)).toEqual({ about_card_id: null, about_card_title: null })
  })

  it('tells a card that is gone from every other reason a message was not sent', () => {
    expect(cardIsGone(new ApiError(404, 'conversation.about_card_not_found', 'gone'))).toBe(true)
    expect(cardIsGone(new ApiError(404, 'conversation.not_found'))).toBe(false)
    expect(cardIsGone(new ApiError(409, 'conversation.run_in_progress'))).toBe(false)
    expect(cardIsGone(new Error('offline'))).toBe(false)
  })
})
