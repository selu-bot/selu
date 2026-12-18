import { describe, expect, it } from 'vitest'
import { isSomethingToSee, pageIsInFront } from './useConversationThread'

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
