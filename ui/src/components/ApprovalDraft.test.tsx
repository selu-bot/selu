import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it } from 'vitest'
import { changedDraft, draftHint, draftProblem } from './ApprovalDraft'
import { ApprovalCard } from './ConversationMessage'
import { changedDrafts, draftsBlocked, draftsOnCard } from '../features/home/CardView'
import { choiceWhat } from '../features/selu/HowIDecide'
import type { WaitingApproval } from '../api'

const draft = { text: 'Yes, at noon.', answers: 'Are you coming on Sunday?', max_chars: 20, edited: false }
const nothing = () => undefined

describe('a question about something to send', () => {
  it('shows whom it reaches, what it answers and the draft, with Not now, Edit and Send', () => {
    const html = renderToStaticMarkup(createElement(ApprovalCard, {
      approval: { approval_id: 'a', tool_name: 'Send a letter', message: 'Answer Mara', arguments: { to: 'x' }, draft, recipient: { name: 'Mara' } }, busy: false, onDecision: nothing,
    }))
    expect(html).toContain('To Mara')
    expect(html).toContain('Are you coming on Sunday?')
    expect(html).toContain('Yes, at noon.')
    expect(html.indexOf('>Not now<')).toBeLessThan(html.indexOf('>Edit<'))
    expect(html.indexOf('>Edit<')).toBeLessThan(html.indexOf('>Send<'))
    // The person reads a message, not what the tool is called with.
    expect(html).not.toContain('<pre>')
    expect(html).not.toContain('>Allow<')
  })

  it('stays the plain yes or no when there is no text to change', () => {
    const html = renderToStaticMarkup(createElement(ApprovalCard, { approval: { approval_id: 'a', tool_name: 'Add an entry', arguments: { title: 'Dentist' } }, busy: false, onDecision: nothing }))
    expect(html).toContain('>Allow<')
    expect(html).toContain('<pre>')
    for (const absent of ['>Edit<', '>Send<']) expect(html).not.toContain(absent)
  })

  it('sends the person’s wording only when they changed it, and never an empty or overlong one', () => {
    expect(changedDraft(draft, null)).toBeUndefined()
    expect(changedDraft(draft, ' Yes, at noon. ')).toBeUndefined()
    expect(changedDraft(draft, ' Sorry, no. ')).toBe('Sorry, no.')
    expect(changedDraft(null, 'Anything')).toBeUndefined()
    expect(draftProblem('  ', 20)).toBe('empty')
    expect(draftProblem('x'.repeat(21), 20)).toBe('too_long')
    expect(draftProblem('x'.repeat(20), 20)).toBeNull()
    expect(draftHint('Hello', 20)).toBe('15 characters left')
    expect(draftHint('x'.repeat(23), 20)).toBe('3 characters too many')
    expect(draftHint('', 20)).toBe('Write something to send.')
  })
})

describe('a card that asks about something to send', () => {
  const waits = (id: string, card_id: string | null, withDraft = true, status = 'pending') => ({ id, card_id, status, draft: withDraft ? draft : null, recipient: { name: 'Mara' } }) as unknown as WaitingApproval
  const waiting = [waits('one', 'card'), waits('two', 'card', false), waits('three', 'other'), waits('four', null), waits('five', 'card', true, 'approved')]

  it('offers to change only the texts that wait on this very card', () => {
    expect(draftsOnCard(waiting, { id: 'card' }).map((entry) => entry.id)).toEqual(['one'])
    expect(draftsOnCard(undefined, { id: 'card' })).toEqual([])
  })

  it('sends along only what was changed, and holds the yes back while a text cannot be sent', () => {
    const drafts = draftsOnCard(waiting, { id: 'card' })
    expect(changedDrafts(drafts, null)).toBeUndefined()
    expect(changedDrafts(drafts, { one: 'Yes, at noon.' })).toBeUndefined()
    expect(changedDrafts(drafts, { one: 'Sorry, no.', three: 'Not mine' })).toEqual({ one: 'Sorry, no.' })
    expect(draftsBlocked(drafts, null)).toBe(false)
    expect(draftsBlocked(drafts, { one: '' })).toBe(true)
    expect(draftsBlocked(drafts, { one: 'Fine' })).toBe(false)
  })
})

describe('what the Selu does without asking', () => {
  it('says for whom when it only holds for one person', () => {
    const copy = { choiceFor: '{what} — for {name}' }
    expect(choiceWhat(copy, { what: 'Send a letter', recipient: 'Mara' })).toBe('Send a letter — for Mara')
    expect(choiceWhat(copy, { what: 'Add to the list', recipient: null })).toBe('Add to the list')
    expect(choiceWhat(copy, { what: 'Add to the list' })).toBe('Add to the list')
  })
})
