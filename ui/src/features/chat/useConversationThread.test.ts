import { describe, expect, it } from 'vitest'
import { isSomethingToSee, pageIsInFront, placeMessage } from './useConversationThread'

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
