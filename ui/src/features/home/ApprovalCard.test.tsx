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
  copy: { why: 'Why you’re seeing this', okayNeeded: 'Your okay is needed', statusAllowed: 'You allowed this', statusNotAllowed: 'You said not now', statusAskedTooLong: 'Ran out', reply: 'Reply', gotIt: 'Got it', dismiss: 'Dismiss', later: 'Later', useful: 'Useful', lessLikeThis: 'Less like this', feedbackLabel: 'Worth it?' },
  locale: 'en-US', timezone: 'UTC', busyId: null, formatBackAt: String,
  seen: nothing, opened: nothing, dismiss: nothing, snooze: nothing, feedback: nothing, act: nothing, reply: nothing,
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
    expect(html).not.toContain('>Allow<')
    expect(renderToStaticMarkup(createElement(CardView, { card: { ...asks, status: 'dismissed' }, controls, time: '09:00' }))).toContain('You said not now')
  })

  it('stays above the composer with the no first and the yes where the hand ends up', () => {
    const html = renderToStaticMarkup(createElement(PinnedApprovalCard, { card: asks, controls }))
    expect(html).toContain('Your okay is needed')
    expect(html).toContain('May I do this for you?')
    expect(html.indexOf('>Not now<')).toBeLessThan(html.indexOf('>Allow<'))
    expect(html).toContain('class="is-primary"')
  })
})
