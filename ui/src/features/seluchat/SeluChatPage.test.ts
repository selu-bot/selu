import { describe, expect, it } from 'vitest'
import type { Message } from '../../api'
import type { Card } from '../home/forYouApi'
import { cardForMessage, cardToShow, foldedCardsLine, statusLine } from './SeluChatPage'

const card = (id: string, title: string, body: string) => ({ id, title, body_md: body, status: 'delivered' }) as unknown as Card
const message = (content: string, extra: Partial<Message> = {}) => ({ id: 'm1', role: 'assistant', content, ...extra }) as unknown as Message
const copy = {
  quiet: 'quiet', oneThing: 'one', manyThings: '{count} things', needsOk: 'ok?', thinking: 'thinking', done: 'done',
  wentWrong: 'wrong', reconnecting: 'reconnecting', resting: 'resting',
  cardsNewOne: '1 new card · also on Today', cardsNewMany: '{count} new cards · also on Today', cardsEarlierOne: '1 earlier card', cardsEarlierMany: '{count} earlier cards',
  cardsShowOne: 'Show it here', cardsShowMany: 'Show them here', cardsHideOne: 'Hide it', cardsHideMany: 'Hide them',
} as unknown as Parameters<typeof statusLine>[2]

describe('cards in the Selu chat', () => {
  const cards = [card('a', 'Rain at five', 'Take an umbrella.'), card('b', 'Parcel', 'It arrives today.')]

  it('finds the card a message names', () => {
    expect(cardForMessage(message('anything', { card_id: 'b' }), cards)?.id).toBe('b')
  })

  it('falls back to the text the server writes for a card', () => {
    expect(cardForMessage(message('**Rain at five**\n\nTake an umbrella.'), cards)?.id).toBe('a')
  })

  it('leaves ordinary messages alone', () => {
    expect(cardForMessage(message('Rain at five'), cards)).toBeNull()
    expect(cardForMessage(message('**Rain at five**\n\nTake an umbrella.', { role: 'user' }), cards)).toBeNull()
    expect(cardForMessage(message('x', { card_id: 'gone' }), cards)).toBeNull()
  })
})

describe('going from a message to the card it is about', () => {
  const cards = [card('a', 'Rain at five', 'Take an umbrella.'), card('b', 'Rain at five', 'Take an umbrella.')]
  const chat = [message('**Rain at five**\n\nTake an umbrella.', { id: 'm-a', card_id: 'a' }), message('Thanks', { id: 'm-2', role: 'user', about_card_id: 'a', about_card_title: 'Rain at five' })]

  it('leads to exactly that card when it stands in the chat', () => {
    expect(cardToShow('a', cards, chat)?.id).toBe('a')
  })

  it('leads nowhere for a card that is gone', () => {
    expect(cardToShow('gone', cards, chat)).toBeNull()
    expect(cardToShow('a', [], chat)).toBeNull()
  })

  it('leads nowhere for a card whose place is not among the messages on screen', () => {
    // Same title and words as the one that is there, but another card.
    expect(cardToShow('b', cards, chat)).toBeNull()
    expect(cardToShow('a', cards, [])).toBeNull()
  })

  it('may lead further back while there are older messages to read', () => {
    expect(cardToShow('b', cards, chat, true)?.id).toBe('b')
    expect(cardToShow('a', cards, [], true)?.id).toBe('a')
    // A card that is gone is gone, however far back the chat goes.
    expect(cardToShow('gone', cards, chat, true)).toBeNull()
  })
})

describe('the status line', () => {
  const facts = { openCards: 0, streamDown: false, pendingApproval: false }

  it('counts what is waiting', () => {
    expect(statusLine('has-something', { ...facts, openCards: 1 }, copy)).toBe('one')
    expect(statusLine('has-something', { ...facts, openCards: 3 }, copy)).toBe('3 things')
    expect(statusLine('has-something', { ...facts, pendingApproval: true }, copy)).toBe('ok?')
  })

  it('uses the server’s own sentence for what is waiting and for quiet', () => {
    expect(statusLine('has-something', { ...facts, openCards: 2, serverLine: 'I need an answer from you.' }, copy)).toBe('I need an answer from you.')
    expect(statusLine('resting', { ...facts, serverLine: 'All quiet.' }, copy)).toBe('All quiet.')
    // What the chat itself is doing is never replaced by it.
    expect(statusLine('thinking', { ...facts, serverLine: 'All quiet.' }, copy)).toBe('thinking')
    expect(statusLine('has-something', { ...facts, pendingApproval: true, serverLine: 'All quiet.' }, copy)).toBe('ok?')
  })

  it('tells sleeping from a lost connection', () => {
    expect(statusLine('asleep', facts, copy)).toBe('resting')
    expect(statusLine('asleep', { ...facts, streamDown: true }, copy)).toBe('reconnecting')
  })

  it('is quiet when nothing is going on', () => {
    expect(statusLine('resting', facts, copy)).toBe('quiet')
  })
})

describe('the line of cards that came by themselves', () => {
  it('says how many wait and that they are on Today as well', () => {
    expect(foldedCardsLine({ kind: 'new', count: 2 }, false, copy)).toEqual({ text: '2 new cards · also on Today', label: '2 new cards, also on Today. Show them here' })
    expect(foldedCardsLine({ kind: 'new', count: 1 }, false, copy)).toEqual({ text: '1 new card · also on Today', label: '1 new card, also on Today. Show it here' })
  })

  it('says how many there were once none waits', () => {
    expect(foldedCardsLine({ kind: 'earlier', count: 3 }, false, copy).text).toBe('3 earlier cards')
    expect(foldedCardsLine({ kind: 'earlier', count: 1 }, false, copy).label).toBe('1 earlier card. Show it here')
  })

  it('says that it closes while it is open', () => {
    expect(foldedCardsLine({ kind: 'earlier', count: 3 }, true, copy).label).toBe('3 earlier cards. Hide them')
  })
})
