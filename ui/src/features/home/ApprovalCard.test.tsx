import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it } from 'vitest'
import { CardView, PinnedApprovalCard, type CardControls } from './CardView'
import type { Card } from './forYouApi'

const asks: Card = {
  id: 'ask', kind: 'approval', title: 'May I do this for you?', body_md: 'Send the offer to **Anna**', why: 'I ask before anything other people see.', importance: 80, urgency: 'today',
  decision: 'ask', status: 'delivered', created_at: '2026-12-17T08:00:00.000Z', delivered_at: null, seen_at: null, feedback: null, snoozed_until: null,
  actions: [{ id: 'a1', kind: 'approve', label: 'Allow' }, { id: 'a2', kind: 'deny', label: 'Not now' }],
}
const nothing = () => undefined
const controls = {
  copy: { why: 'Why you’re seeing this', answerBelow: 'Waiting for your answer below.', okayNeeded: 'Your okay is needed', statusAllowed: 'You allowed this', statusNotAllowed: 'You said not now', statusAskedTooLong: 'Ran out', reply: 'Reply', gotIt: 'Got it', dismiss: 'Dismiss', later: 'Later', useful: 'Useful', lessLikeThis: 'Less like this', feedbackLabel: 'Worth it?', remove: 'Delete', removeWhat: 'Delete: {what}', removeTitle: 'Delete this for good?', removeBody: 'It disappears.', removeAsking: 'Nothing is done.', removeCancel: 'Keep it' },
  locale: 'en-US', timezone: 'UTC', busyId: null, formatBackAt: String,
  seen: nothing, opened: nothing, dismiss: nothing, remove: nothing, snooze: nothing, feedback: nothing, act: nothing, reply: nothing,
} as unknown as CardControls

describe('a card that asks for the person’s okay', () => {
  it('shows what is asked with its yes and its no, and nothing to rate, put away or reply to', () => {
    const html = renderToStaticMarkup(createElement(CardView, { card: asks, controls, time: '09:00' }))
    expect(html).toContain('Your okay is needed')
    expect(html).toContain('<strong>Anna</strong>')
    expect(html.indexOf('>Allow<')).toBeGreaterThan(-1)
    expect(html.indexOf('>Allow<')).toBeLessThan(html.indexOf('>Not now<'))
    for (const absent of ['Reply', 'Got it', 'Dismiss', 'Later', 'Useful', 'Less like this']) expect(html).not.toContain(absent)
  })

  it('says how it was answered once it is', () => {
    const html = renderToStaticMarkup(createElement(CardView, { card: { ...asks, status: 'acted' }, controls, time: '09:00' }))
    expect(html).toContain('You allowed this')
    // Answered or not, a card can be deleted for good.
    expect(html).toContain('aria-label="Delete: May I do this for you?"')
    expect(html).not.toContain('>Allow<')
    expect(renderToStaticMarkup(createElement(CardView, { card: { ...asks, status: 'dismissed' }, controls, time: '09:00' }))).toContain('You said not now')
  })

  it('loses its yes and its no in the chat while the same question is kept above the composer', () => {
    const html = renderToStaticMarkup(createElement(CardView, { card: asks, controls, time: '09:00', answeredBelow: true }))
    expect(html).toContain('May I do this for you?')
    expect(html).toContain('Waiting for your answer below.')
    for (const absent of ['>Allow<', '>Not now<', 'Reply']) expect(html).not.toContain(absent)
    // Once it is answered it says how, as everywhere.
    const answered = renderToStaticMarkup(createElement(CardView, { card: { ...asks, status: 'acted' }, controls, time: '09:00', answeredBelow: true }))
    expect(answered).toContain('You allowed this')
    expect(answered).not.toContain('Waiting for your answer below.')
    // A card that does not ask keeps its buttons whatever is pinned.
    const plain = renderToStaticMarkup(createElement(CardView, { card: { ...asks, kind: 'heads_up', actions: [{ id: 't1', kind: 'tool', label: 'Move it' }] }, controls, time: '09:00', answeredBelow: true }))
    expect(plain).toContain('>Move it<')
  })

  it('stays above the composer with the no first and the yes where the hand ends up', () => {
    const html = renderToStaticMarkup(createElement(PinnedApprovalCard, { card: asks, controls }))
    expect(html).toContain('Your okay is needed')
    expect(html).toContain('May I do this for you?')
    expect(html.indexOf('>Not now<')).toBeLessThan(html.indexOf('>Allow<'))
    expect(html).toContain('class="is-primary"')
  })
})
