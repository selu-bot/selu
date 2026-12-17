import { describe, expect, it } from 'vitest'
import { EMPTY_RULE_FORM, choiceLine, isWish, newRule, ruleGroups, ruleLines, ruleSentence, sharedChoices, weekNumbers, type RuleForm } from './HowIDecide'
import type { Offered, Rule, Week } from './rulesApi'

const rule = (id: string, state: string, changes: Partial<Rule> = {}): Rule => ({ id, effect: 'never_tell', text: 'football results', origin: 'stated', state, card_id: null, created_at: '2026-12-10 10:00:00', ...changes })
const sentences = { sentence_own_words: '“{text}”', sentence_always_tell: 'Always: {text}', sentence_never_tell: 'Never: {text}', sentence_digest_only: 'Summary: {text}', sentence_boost: 'More: {text}', sentence_damp: 'Less: {text}', sentence_other: '{text}' }
const labels = { told: 'Told', opened: 'Opened', acted: 'Acted', putAside: 'Aside', notLookedAt: 'Unseen', useful: 'Useful', lessLikeThis: 'Less' }
const week = (changes: Partial<Week> = {}): Week => ({ told: 0, opened: 0, acted: 0, put_aside: 0, not_looked_at: 0, useful: 0, less_like_this: 0, ...changes })

const place = { field: 'place', label: 'Place', values: ['Home', 'Work'], seen_lately: [] }
const offered: Offered = {
  kinds: [
    { kind: 'place.arrived', label: 'Arriving at a place', from: null, fields: [place], person: false, watch: false },
    { kind: 'place.left', label: 'Leaving a place', from: null, fields: [place], person: false, watch: false },
    { kind: 'event.added', label: 'A new appointment', from: null, fields: [], person: true, watch: true },
    { kind: 'skill:mail.message', label: 'A message', from: 'Mail', fields: [], person: true, watch: true },
  ],
  people: [{ id: 'p-anna', name: 'Anna' }], watches: [{ id: 'w-1', name: 'Inbox' }],
}
const form = (changes: Partial<RuleForm>): RuleForm => ({ ...EMPTY_RULE_FORM, ...changes })

describe('adding a rule', () => {
  it('offers a detail, a person or something watched only when everything picked has it', () => {
    expect(sharedChoices(offered.kinds, [])).toEqual({ fields: [], person: false, watch: false })
    expect(sharedChoices(offered.kinds, ['place.arrived', 'place.left'])).toEqual({ fields: [place], person: false, watch: false })
    expect(sharedChoices(offered.kinds, ['event.added', 'skill:mail.message'])).toEqual({ fields: [], person: true, watch: true })
    expect(sharedChoices(offered.kinds, ['place.arrived', 'event.added'])).toEqual({ fields: [], person: false, watch: false })
  })

  it('sends what was picked as a rule that is kept, with the two switches only for "always"', () => {
    const picked = form({ kinds: ['place.left', 'place.arrived'], where: { place: 'Home' }, evenAtNight: true })
    expect(newRule(picked, offered)).toEqual({ rule: { effect: 'always_tell', match: { kinds: ['place.arrived', 'place.left'], where: { place: 'Home' } }, each_time: true, even_in_quiet_hours: true } })
    expect(newRule(form({ effect: 'never_tell', kinds: ['skill:mail.message'], person: 'p-anna', watch: 'w-1', text: ' nothing from Anna ' }), offered))
      .toEqual({ rule: { effect: 'never_tell', text: 'nothing from Anna', match: { kinds: ['skill:mail.message'], person: 'p-anna', watch: 'w-1' } } })
  })

  it('does not carry along a detail the picked things no longer share', () => {
    const mixed = form({ kinds: ['place.arrived', 'event.added'], where: { place: 'Home' }, person: 'p-anna' })
    expect(newRule(mixed, offered)).toEqual({ rule: { effect: 'always_tell', match: { kinds: ['place.arrived', 'event.added'] }, each_time: true, even_in_quiet_hours: false } })
    expect(newRule(form({ kinds: ['place.arrived'], where: { place: '  ' } }), offered)).toEqual({ rule: { effect: 'always_tell', match: { kinds: ['place.arrived'] }, each_time: true, even_in_quiet_hours: false } })
  })

  it('does not send a place, a person or something watched that is no longer offered', () => {
    const stale = form({ kinds: ['place.arrived'], where: { place: 'Office' } })
    expect(newRule(stale, offered)).toEqual({ rule: { effect: 'always_tell', match: { kinds: ['place.arrived'] }, each_time: true, even_in_quiet_hours: false } })
    expect(newRule(form({ effect: 'never_tell', kinds: ['event.added'], person: 'p-gone', watch: 'w-gone' }), offered)).toEqual({ rule: { effect: 'never_tell', match: { kinds: ['event.added'] } } })
    // A detail that takes any text is sent as typed.
    const free: Offered = { ...offered, kinds: [{ ...offered.kinds[0], fields: [{ ...place, values: null }] }] }
    expect(newRule(stale, free)).toEqual({ rule: { effect: 'always_tell', match: { kinds: ['place.arrived'], where: { place: 'Office' } }, each_time: true, even_in_quiet_hours: false } })
  })

  it('says what is missing instead of sending half a rule', () => {
    expect(newRule(form({}), offered)).toEqual({ missing: 'kinds' })
    expect(newRule(form({ kinds: ['gone.kind'] }), offered)).toEqual({ missing: 'kinds' })
    expect(newRule(form({ picking: false, text: '  ' }), offered)).toEqual({ missing: 'text' })
    expect(newRule(form({ effect: 'boost' }), offered)).toEqual({ missing: 'text' })
  })

  it('sends words alone as before when the person describes it or the effect is not a promise', () => {
    expect(newRule(form({ picking: false, text: ' mail from school ', kinds: ['place.arrived'] }), offered)).toEqual({ rule: { effect: 'always_tell', text: 'mail from school' } })
    expect(newRule(form({ effect: 'damp', text: 'football results', kinds: ['place.arrived'] }), offered)).toEqual({ rule: { effect: 'damp', text: 'football results' } })
  })

  it('calls "always" and "never" in words only a wish, and nothing else', () => {
    const rule = (effect: string, match: Rule['match']) => ({ effect, match })
    expect(isWish(rule('always_tell', null))).toBe(true)
    expect(isWish(rule('never_tell', undefined))).toBe(true)
    expect(isWish(rule('always_tell', { summary: 'Every time: …', each_time: true, even_in_quiet_hours: false }))).toBe(false)
    expect(isWish(rule('boost', null))).toBe(false)
    expect(isWish(rule('digest_only', null))).toBe(false)
  })
})

describe('how the Selu decides', () => {
  it('says a rule as one sentence', () => {
    expect(ruleSentence(sentences, rule('a', 'active'))).toBe('Never: football results')
    expect(ruleSentence(sentences, rule('a', 'active', { effect: 'boost', text: 'mail from school' }))).toBe('More: mail from school')
  })

  it('shows a rule that says what it matches in the person\'s words, with what it holds to under them', () => {
    const summary = 'Every time: Arriving at a place, Leaving a place · Place: Home · During quiet hours it waits for the morning'
    const stated = rule('a', 'active', { effect: 'always_tell', text: 'message me every time I arrive at or leave Home', match: { summary, each_time: true, even_in_quiet_hours: false } })
    expect(ruleLines(sentences, stated)).toEqual({ words: '“message me every time I arrive at or leave Home”', holdsTo: summary })
  })

  it('shows a rule in words only as before, with no second line', () => {
    expect(ruleLines(sentences, rule('a', 'active'))).toEqual({ words: 'Never: football results', holdsTo: null })
    expect(ruleLines(sentences, rule('a', 'active', { match: null }))).toEqual({ words: 'Never: football results', holdsTo: null })
  })

  it('shows the words alone for an effect it does not know', () => {
    expect(ruleSentence(sentences, rule('a', 'active', { effect: 'whisper' }))).toBe('football results')
  })

  it('puts the question first, then what applies, then what is off', () => {
    const groups = ruleGroups([rule('on', 'active'), rule('off', 'off'), rule('ask', 'proposed'), rule('odd', 'later')])
    expect(groups.asking.map((item) => item.id)).toEqual(['ask'])
    expect(groups.on.map((item) => item.id)).toEqual(['on'])
    expect(groups.off.map((item) => item.id)).toEqual(['off'])
  })

  it('has no numbers for a week in which nothing was told', () => {
    expect(weekNumbers(labels, week({ opened: 2 }))).toEqual([])
  })

  it('lists the marks only when they were used', () => {
    expect(weekNumbers(labels, week({ told: 5, opened: 3, acted: 1, put_aside: 1, not_looked_at: 1 })).map((line) => line.label)).toEqual(['Told', 'Opened', 'Acted', 'Aside', 'Unseen'])
    expect(weekNumbers(labels, week({ told: 5, useful: 2, less_like_this: 1 })).slice(-2)).toEqual([{ label: 'Useful', value: 2 }, { label: 'Less', value: 1 }])
  })
})

describe('what the Selu does without asking', () => {
  const copy = { choiceSince: '{skill} · since {date}', choiceSinceOnly: 'Since {date}' }

  it('says which skill it belongs to and since when', () => {
    expect(choiceLine(copy, { skill: 'Shopping' }, '17 Dec')).toBe('Shopping · since 17 Dec')
  })

  it('leaves the skill out once it is gone, and the date when it cannot be read', () => {
    expect(choiceLine(copy, { skill: null }, '17 Dec')).toBe('Since 17 Dec')
    expect(choiceLine(copy, { skill: 'Shopping' }, '')).toBe('Shopping')
    expect(choiceLine(copy, { skill: null }, '')).toBe('')
  })
})
