import { afterEach, describe, expect, it, vi } from 'vitest'
import { decisionLine, outcomeBadge, whatCanBeSaid } from './WhatIDecided'
import { decisionsApi } from './decisionsApi'

const copy = { told: 'Told you', in_summary: 'In a summary', kept: 'Kept', not_told: 'Not told', looking: 'Still looking' }

describe('what became of a thing', () => {
  it('names each outcome and reads one it does not know as not told', () => {
    expect(outcomeBadge(copy, 'told')).toEqual({ label: 'Told you', tone: 'success' })
    expect(outcomeBadge(copy, 'in_summary').tone).toBe('success')
    expect(outcomeBadge(copy, 'kept')).toEqual({ label: 'Kept', tone: 'neutral' })
    expect(outcomeBadge(copy, 'looking').tone).toBe('info')
    expect(outcomeBadge(copy, 'something_new')).toEqual({ label: 'Not told', tone: 'neutral' })
  })

  it('offers "you should have told me" for what was not told and "I didn’t need this" for what was', () => {
    expect(whatCanBeSaid({ outcome: 'not_told' })).toBe('should_have_told')
    expect(whatCanBeSaid({ outcome: 'kept' })).toBe('should_have_told')
    expect(whatCanBeSaid({ outcome: 'told' })).toBe('not_needed')
    expect(whatCanBeSaid({ outcome: 'in_summary' })).toBe('not_needed')
    expect(whatCanBeSaid({ outcome: 'looking' })).toBeNull()
  })

  it('leaves out what is not known on the line below', () => {
    expect(decisionLine({ from: '', what: 'Mail', came_at: 'nonsense' }, 'en')).toBe('Mail')
    expect(decisionLine({ from: 'School', what: 'Letter', came_at: '2026-12-21T10:27:35Z' }, 'en')).toMatch(/^Letter · School · .*2026/)
    // A time without a zone is the server's UTC, not the browser's own time.
    expect(decisionLine({ from: '', what: '', came_at: '2026-12-21 10:27:35' }, 'en')).toBe(decisionLine({ from: '', what: '', came_at: '2026-12-21T10:27:35Z' }, 'en'))
    expect(decisionLine({ from: '', what: '', came_at: '2026-12-21 10:27:35' }, 'en')).not.toBe('')
  })
})

describe('the requests', () => {
  afterEach(() => vi.unstubAllGlobals())
  const answering = (body: unknown) => {
    const fetch = vi.fn(async (..._: unknown[]) => new Response(JSON.stringify(body), { status: 200, headers: { 'Content-Type': 'application/json' } }))
    vi.stubGlobal('fetch', fetch)
    vi.stubGlobal('document', { querySelector: () => null, cookie: '' })
    return fetch
  }
  const sent = (fetch: ReturnType<typeof answering>) => ({ url: String(fetch.mock.calls[0][0]), init: fetch.mock.calls[0][1] as RequestInit | undefined })

  it('asks for one kind of decision and the next page', async () => {
    const fetch = answering({ decisions: [], next_before: null, shown_days: 14 })
    await decisionsApi.list('not_told', '2026-12-20 10:00:00')
    const { url } = sent(fetch)
    expect(url).toContain('/api/v1/decisions?')
    expect(url).toContain('show=not_told')
    expect(url).toContain('before=2026-12-20')
    await decisionsApi.list('all')
    expect(String(fetch.mock.calls[1][0])).not.toContain('show=')
  })

  it('sends the person’s words only when there are some', async () => {
    const fetch = answering({ effect: 'boost', text: 'x', worded_by_selu: true })
    await decisionsApi.say('a/b', 'should_have_told', '   ')
    const { url, init } = sent(fetch)
    expect(url).toContain('/api/v1/decisions/a%2Fb/say')
    expect(JSON.parse(String(init?.body))).toEqual({ said: 'should_have_told' })
    await decisionsApi.say('a', 'not_needed', ' too much ')
    expect(JSON.parse(String((fetch.mock.calls[1][1] as RequestInit).body))).toEqual({ said: 'not_needed', words: 'too much' })
  })
})
