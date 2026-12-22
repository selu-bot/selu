import { describe, expect, it } from 'vitest'
import type { Message } from '../../api'
import { conversationRows, type Row } from '../chat/stepFolding'
import type { Card } from '../home/forYouApi'
import { asksSomething, cardLine, cardPlaces, chatCardsOf, type Visit } from './chatFolding'

const card = (id: string, extra: Partial<Card> = {}) => ({ id, kind: 'note', title: `Card ${id}`, body_md: 'Body.', status: 'delivered', actions: [], ...extra }) as unknown as Card
const cardMessage = (cardId: string) => ({ id: `m-${cardId}`, role: 'assistant', content: `**Card ${cardId}**\n\nBody.`, card_id: cardId, compacted: false, created_at: '' }) as Message
const said = (id: string, extra: Partial<Message> = {}) => ({ id, role: 'user', content: 'Hello', compacted: false, created_at: '', ...extra }) as Message
const answer = (id: string) => ({ id, role: 'assistant', content: 'Hello you', compacted: false, created_at: '' }) as Message
const step = (id: string) => ({ id, role: 'tool', content: 'ok', compacted: false, created_at: '' }) as Message
const nobody: Visit = { answering: null, ledTo: new Set() }
const shape = (rows: Row[]) => rows.map((row) => row.type === 'message' ? row.message.id : `${row.type}:${row.messages.map((message) => message.id).join('+')}`)

describe('the choice under "Cards in the chat"', () => {
  it('is a line for a Selu that does not say', () => {
    expect(chatCardsOf(undefined)).toBe('line')
    expect(chatCardsOf('something new')).toBe('line')
    expect(chatCardsOf('full')).toBe('full')
    expect(chatCardsOf('today')).toBe('today')
  })
})

describe('a card that belongs to the conversation stands whole, whatever was chosen', () => {
  const messages = [cardMessage('a')]
  const everywhere = (cards: Card[], visit: Visit, chat = messages) => (['full', 'line', 'today'] as const).map((choice) => cardPlaces(chat, cards, choice, visit).get('m-a'))
  const whole = ['whole', 'whole', 'whole']

  it('when it waits and asks something', () => {
    expect(everywhere([card('a', { kind: 'approval' })], nobody)).toEqual(whole)
    expect(everywhere([card('a', { kind: 'question' })], nobody)).toEqual(whole)
    expect(everywhere([card('a', { actions: [{ id: 'y', kind: 'approve', label: 'Yes' }, { id: 'n', kind: 'deny', label: 'No' }] })], nobody)).toEqual(whole)
  })

  it('but not once it was answered, and not for any other button', () => {
    expect(asksSomething(card('a', { kind: 'approval', status: 'acted' }))).toBe(false)
    expect(asksSomething(card('a', { kind: 'question', status: 'dismissed' }))).toBe(false)
    expect(asksSomething(card('a', { actions: [{ id: 'r', kind: 'reply', label: 'Reply' }] }))).toBe(false)
    expect(everywhere([card('a', { kind: 'approval', status: 'acted' })], nobody)).toEqual(['whole', 'folded', 'hidden'])
  })

  it('when something was said about it', () => {
    expect(everywhere([card('a')], nobody, [...messages, said('m-2', { about_card_id: 'a' })])).toEqual(whole)
    expect(everywhere([card('a')], nobody, [...messages, said('m-2', { about_card_id: 'b' })])).toEqual(['whole', 'folded', 'hidden'])
  })

  it('while it is being answered', () => {
    expect(everywhere([card('a')], { ...nobody, answering: 'a' })).toEqual(whole)
  })

  it('once the person was led to it', () => {
    expect(everywhere([card('a')], { ...nobody, ledTo: new Set(['a']) })).toEqual(whole)
  })
})

describe('a card that arrived by itself', () => {
  const cards = [card('a'), card('b'), card('c', { kind: 'approval' })]

  it('stands whole when cards show in full', () => {
    expect([...cardPlaces([cardMessage('a'), cardMessage('b')], cards, 'full', nobody).values()]).toEqual(['whole', 'whole'])
  })

  it('folds into a line, and is not shown at all when cards are only on Today', () => {
    expect([...cardPlaces([cardMessage('a'), cardMessage('b')], cards, 'line', nobody).values()]).toEqual(['folded', 'folded'])
    expect([...cardPlaces([cardMessage('a'), cardMessage('b')], cards, 'today', nobody).values()]).toEqual(['hidden', 'hidden'])
  })

  it('says nothing about messages that are no card', () => {
    const places = cardPlaces([said('m-1'), answer('m-2'), cardMessage('a')], cards, 'line', nobody)
    expect([...places.keys()]).toEqual(['m-a'])
  })

  it('is found by the text the server writes for it, too', () => {
    const byText = { ...cardMessage('a'), card_id: null }
    expect(cardPlaces([byText], cards, 'line', nobody).get('m-a')).toBe('folded')
  })

  it('counts as a card when it names one that was not read', () => {
    expect(cardPlaces([cardMessage('gone')], cards, 'line', nobody).get('m-gone')).toBe('folded')
    expect(cardPlaces([cardMessage('gone')], cards, 'today', nobody).get('m-gone')).toBe('hidden')
    expect(cardPlaces([cardMessage('gone')], cards, 'full', nobody).get('m-gone')).toBe('whole')
    expect(cardPlaces([cardMessage('gone')], cards, 'today', { ...nobody, ledTo: new Set(['gone']) }).get('m-gone')).toBe('whole')
  })
})

describe('the rows of the Selu chat', () => {
  const cards = [card('a'), card('b'), card('c', { kind: 'approval' }), card('d')]
  const rows = (messages: Message[], choice: 'full' | 'line' | 'today', visit = nobody) => shape(conversationRows(messages, cardPlaces(messages, cards, choice, visit)))

  it('folds cards that follow each other into one line at their place', () => {
    const messages = [said('m-1'), answer('m-2'), cardMessage('a'), cardMessage('b')]
    expect(rows(messages, 'line')).toEqual(['m-1', 'm-2', 'fold:m-a+m-b'])
    expect(rows(messages, 'full')).toEqual(['m-1', 'm-2', 'm-a', 'm-b'])
    expect(rows(messages, 'today')).toEqual(['m-1', 'm-2'])
  })

  it('cuts the line where a card stays', () => {
    const messages = [cardMessage('a'), cardMessage('c'), cardMessage('b'), cardMessage('d')]
    expect(rows(messages, 'line')).toEqual(['fold:m-a', 'm-c', 'fold:m-b+m-d'])
    expect(rows(messages, 'today')).toEqual(['m-c'])
  })

  it('cuts the line where something was said', () => {
    expect(rows([cardMessage('a'), said('m-1'), cardMessage('b')], 'line')).toEqual(['fold:m-a', 'm-1', 'fold:m-b'])
  })

  it('takes a card out of its line once the person was led to it', () => {
    const messages = [cardMessage('a'), cardMessage('b'), cardMessage('d')]
    expect(rows(messages, 'line', { ...nobody, ledTo: new Set(['b']) })).toEqual(['fold:m-a', 'm-b', 'fold:m-d'])
    expect(rows(messages, 'today', { ...nobody, ledTo: new Set(['b']) })).toEqual(['m-b'])
  })

  it('does not split a turn’s steps by a card that is only on Today', () => {
    const messages = [said('m-1'), step('t-1'), cardMessage('a'), step('t-2'), answer('m-2')]
    expect(rows(messages, 'today')).toEqual(['m-1', 'steps:t-1+t-2', 'm-2'])
    expect(rows(messages, 'line')).toEqual(['m-1', 'steps:t-1', 'fold:m-a', 'steps:t-2', 'm-2'])
  })
})

describe('what the line of folded cards says', () => {
  const cards = [card('a'), card('b', { status: 'dismissed' }), card('c', { status: 'acted' }), card('d', { status: 'seen' })]

  it('counts the ones that still wait', () => {
    expect(cardLine([cardMessage('a'), cardMessage('b'), cardMessage('d')], cards)).toEqual({ kind: 'new', count: 2 })
    expect(cardLine([cardMessage('a')], cards)).toEqual({ kind: 'new', count: 1 })
  })

  it('counts all of them once none waits', () => {
    expect(cardLine([cardMessage('b'), cardMessage('c')], cards)).toEqual({ kind: 'earlier', count: 2 })
    // One that was not read does not wait.
    expect(cardLine([cardMessage('gone')], cards)).toEqual({ kind: 'earlier', count: 1 })
  })
})
