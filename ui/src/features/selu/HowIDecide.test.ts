import { describe, expect, it } from 'vitest'
import { choiceLine, ruleGroups, ruleLines, ruleSentence, weekNumbers } from './HowIDecide'
import type { Rule, Week } from './rulesApi'

const rule = (id: string, state: string, changes: Partial<Rule> = {}): Rule => ({ id, effect: 'never_tell', text: 'football results', origin: 'stated', state, card_id: null, created_at: '2026-12-10 10:00:00', ...changes })
const sentences = { sentence_own_words: '“{text}”', sentence_always_tell: 'Always: {text}', sentence_never_tell: 'Never: {text}', sentence_digest_only: 'Summary: {text}', sentence_boost: 'More: {text}', sentence_damp: 'Less: {text}', sentence_other: '{text}' }
const labels = { told: 'Told', opened: 'Opened', acted: 'Acted', putAside: 'Aside', notLookedAt: 'Unseen', useful: 'Useful', lessLikeThis: 'Less' }
const week = (changes: Partial<Week> = {}): Week => ({ told: 0, opened: 0, acted: 0, put_aside: 0, not_looked_at: 0, useful: 0, less_like_this: 0, ...changes })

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
