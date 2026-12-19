import { describe, expect, it } from 'vitest'
import type { ActivityEntry } from '../home/forYouApi'
import { groupActivityByDay, undoState, withEntry, withLiveEntry, withoutEntry } from './Activity'
import { activityEntryFromEvent } from './activityApi'
import { shareState, sharedThings } from './OnYourPhone'

const entry = (id: string, created_at: string, kind = 'looked'): ActivityEntry => ({ id, kind, summary: `Entry ${id}`, why: null, run_id: null, card_id: null, created_at })

describe('taking back what the Selu did', () => {
  const did = (extra: Partial<ActivityEntry> = {}): ActivityEntry => ({ ...entry('a', '2026-12-17T08:00:00.000Z', 'did'), can_undo: true, undone_at: null, ...extra })

  it('offers Undo only where the server says it can be taken back', () => {
    expect(undoState(did())).toBe('offered')
    expect(undoState(did({ can_undo: false }))).toBeNull()
    expect(undoState(entry('b', '2026-12-17T08:00:00.000Z', 'told'))).toBeNull()
  })

  it('reads from the entry itself that a phone still has to do it — also after a reload — and that it is taken back', () => {
    expect(undoState(did({ can_undo: false, undo: 'underway' }))).toBe('underway')
    expect(undoState(did({ can_undo: false, undo: null, undone_at: '2026-12-17T09:00:00.000Z' }))).toBe('undone')
    // The phone could not do it: it is offered again.
    expect(undoState(did({ can_undo: true, undo: null }))).toBe('offered')
  })

  it('puts the server’s answer in place of the entry it is about', () => {
    const pages = { pageParams: [''], pages: [{ entries: [did(), did({ id: 'b' })], next_before: null }] }
    const after = withEntry(pages, did({ can_undo: false, undone_at: '2026-12-17T09:00:00.000Z' }))
    expect(after?.pages[0].entries.map((item) => [item.id, item.undone_at ?? null])).toEqual([['a', '2026-12-17T09:00:00.000Z'], ['b', null]])
    expect(withEntry(undefined, did())).toBeUndefined()
  })

  it('takes a deleted entry out of every page and leaves the others', () => {
    const pages = { pageParams: ['', 'x'], pages: [{ entries: [did(), did({ id: 'b' })], next_before: 'x' }, { entries: [did({ id: 'c' })], next_before: null }] }
    expect(withoutEntry(pages, 'b')?.pages.map((page) => page.entries.map((item) => item.id))).toEqual([['a'], ['c']])
    expect(withoutEntry(pages, 'nobody')?.pages.map((page) => page.entries.length)).toEqual([2, 1])
    expect(withoutEntry(undefined, 'a')).toBeUndefined()
  })
})

describe('what arrives while the list is open', () => {
  const page = (ids: [string, string][], next_before: string | null = null) => ({ entries: ids.map(([id, at]) => entry(id, at)), next_before })
  const ids = (pages: ReturnType<typeof withLiveEntry>) => pages?.pages.map((item) => item.entries.map((current) => current.id))

  it('puts a new entry on top and an older one where its time puts it', () => {
    const pages = { pageParams: [''], pages: [page([['c', '2026-12-17T10:00:00.000Z'], ['a', '2026-12-17T08:00:00.000Z']])] }
    expect(ids(withLiveEntry(pages, entry('d', '2026-12-17T11:00:00.000Z')))).toEqual([['d', 'c', 'a']])
    expect(ids(withLiveEntry(pages, entry('b', '2026-12-17T09:00:00.000Z')))).toEqual([['c', 'b', 'a']])
    // The very first entry of an empty list.
    expect(ids(withLiveEntry({ pageParams: [''], pages: [page([])] }, entry('a', '2026-12-17T08:00:00.000Z')))).toEqual([['a']])
    expect(withLiveEntry(undefined, entry('a', '2026-12-17T08:00:00.000Z'))).toBeUndefined()
  })

  it('replaces an entry that changed, and moves it when its time did', () => {
    const pages = { pageParams: ['', 'x'], pages: [page([['c', '2026-12-17T10:00:00.000Z']], 'x'), page([['b', '2026-12-17T09:00:00.000Z'], ['a', '2026-12-17T08:00:00.000Z']])] }
    const taken = withLiveEntry(pages, { ...entry('b', '2026-12-17T09:00:00.000Z', 'did'), undo: 'underway', can_undo: false })
    expect(ids(taken)).toEqual([['c'], ['b', 'a']])
    expect(taken?.pages[1].entries[0].undo).toBe('underway')
    // Today's "looked through" line is brought up to date and moves to the top.
    expect(ids(withLiveEntry(pages, entry('a', '2026-12-17T12:00:00.000Z')))).toEqual([['a', 'c'], ['b']])
  })

  it('leaves an entry older than everything loaded for “Show older”', () => {
    const pages = { pageParams: [''], pages: [page([['c', '2026-12-17T10:00:00.000Z']], '2026-12-17T10:00:00.000Z')] }
    expect(ids(withLiveEntry(pages, entry('a', '2026-12-16T08:00:00.000Z')))).toEqual([['c']])
  })

  it('reads the entry out of an event and ignores anything else', () => {
    const found = activityEntryFromEvent(JSON.stringify({ id: 7, type: 'activity.created', payload: { entry: entry('a', '2026-12-17T08:00:00.000Z') } }))
    expect(found?.id).toBe('a')
    expect(activityEntryFromEvent('{"payload":{"card":{"id":"c"}}}')).toBeNull()
    expect(activityEntryFromEvent('not json')).toBeNull()
  })
})

describe('the activity list', () => {
  it('groups by the person’s own day and keeps the newest first', () => {
    const days = groupActivityByDay([
      entry('c', '2026-12-14T08:00:00.000Z'),
      // Half past midnight in Berlin: already the 14th there.
      entry('b', '2026-12-13T23:30:00.000Z'),
      entry('a', '2026-12-13T10:00:00.000Z'),
    ], 'Europe/Berlin')
    expect(days.map((day) => [day.key, day.entries.map((item) => item.id)])).toEqual([
      ['2026-12-14', ['c', 'b']],
      ['2026-12-13', ['a']],
    ])
  })

  it('shows an entry once when two pages overlap, and skips one without a readable time', () => {
    const days = groupActivityByDay([entry('a', '2026-12-14T08:00:00.000Z'), entry('a', '2026-12-14T08:00:00.000Z'), entry('x', 'not a time')], 'UTC')
    expect(days).toHaveLength(1)
    expect(days[0].entries.map((item) => item.id)).toEqual(['a'])
  })

  it('keeps a kind it does not know', () => {
    expect(groupActivityByDay([entry('a', '2026-12-14T08:00:00.000Z', 'undone')], 'UTC')[0].entries[0].kind).toBe('undone')
  })
})

describe('what a paired phone shares', () => {

  it('reads the states a phone reports', () => {
    expect(shareState('full')).toBe('on')
    expect(shareState('provisional')).toBe('on')
    expect(shareState('limited')).toBe('some')
    expect(shareState('denied')).toBe('blocked')
    expect(shareState('restricted')).toBe('blocked')
    expect(shareState('unavailable')).toBe('unavailable')
    expect(shareState('off')).toBe('off')
    expect(shareState('not_asked')).toBe('off')
  })

  it('treats anything it does not know as not connected', () => {
    expect(shareState('something_new')).toBe('off')
    expect(shareState(null)).toBe('off')
    expect(shareState(3)).toBe('off')
    expect(shareState({ state: 'limited' })).toBe('some')
  })

  it('lists what the phone shares by the server’s names, notifications last', () => {
    const things = sharedThings({ shares: [
      { id: 'notifications', state: 'denied', label: 'Mitteilungen' },
      { id: 'music', state: 'not_asked', label: 'Musik' },
      { id: 'step_count', state: 'full', label: null },
      { id: 'calendar', state: 'full', label: 'Kalender' },
    ] })
    expect(things).toEqual([
      { id: 'calendar', label: 'Kalender', state: 'on' },
      { id: 'music', label: 'Musik', state: 'off' },
      { id: 'step_count', label: 'Step count', state: 'on' },
      { id: 'notifications', label: 'Mitteilungen', state: 'blocked' },
    ])
  })

  it('copes with a phone that has reported nothing', () => {
    expect(sharedThings({ shares: [] })).toEqual([])
    expect(sharedThings({ shares: null })).toEqual([])
    expect(sharedThings({})).toEqual([])
  })
})
