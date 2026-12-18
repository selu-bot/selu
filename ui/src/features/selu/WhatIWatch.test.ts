import { describe, expect, it } from 'vitest'
import { ApiError } from '../../api'
import { addedByLine, alreadyRemoved, asLine, declaredThings, liveLine, namedOnce, providerNotice, shownAddress, watchLines } from './WhatIWatch'
import { anyRetrying, causeKind, destinationChoices, nextTryAt, problemHelp, withChangedItem, withoutItem, type WatchGroup, type WatchItem } from './watchingApi'

const copy = { stoppedByYou: 'You stopped this.', notWatching: 'Not looking here.', pausedLine: 'Taking a break.', suggestedLine: 'Shall I?' }
const item = (changes: Partial<WatchItem> = {}): WatchItem => ({
  id: 's-1', name: 'Movements', arrives: 'polled', state: 'watching', pace: 'slow', every_seconds: 1800,
  how_often: 'every 30 minutes', reason: 'I look in now and then so I don\'t miss anything.', last_checked_at: null, problem: null,
  stopped_by_user: false, only_on_my_machine: false, added_by_selu: false, very_busy: false, ...changes,
})
const group = (provider: Partial<WatchGroup['provider']> = {}, items: WatchItem[] = [item()]): WatchGroup => ({
  provider: { id: 'skill:ledger', origin: 'skill', name: 'Ledger', status: 'ok', needs_newer_selu: false, problems: [], ...provider }, items,
})

describe('a row of what is watched', () => {
  it('says how often and why in the server’s own words', () => {
    expect(watchLines(item(), copy)).toEqual({ often: 'Every 30 minutes', why: 'I look in now and then so I don\'t miss anything.' })
    expect(watchLines(item({ how_often: 'alle 2 Minuten', reason: 'Du wartest auf das Angebot.' }), copy)).toEqual({ often: 'Alle 2 Minuten', why: 'Du wartest auf das Angebot.' })
  })

  it('keeps a reason that is a whole sentence as it is', () => {
    expect(watchLines(item({ state: 'resting', pace: 'rest', how_often: 'once a day, before your day starts', reason: 'Nothing is going on here at the moment.' }), copy))
      .toEqual({ often: 'Once a day, before your day starts', why: 'Nothing is going on here at the moment.' })
  })

  it('leaves the reason out when there is none', () => {
    expect(watchLines(item({ arrives: 'device', pace: null, how_often: 'whenever your device checks in', reason: null }), copy)).toEqual({ often: 'Whenever your device checks in', why: null })
    expect(asLine('  ')).toBeNull()
    expect(asLine(null)).toBeNull()
  })

  it('says who stopped it instead of how often', () => {
    expect(watchLines(item({ state: 'stopped', stopped_by_user: true }), copy)).toEqual({ often: 'You stopped this.', why: null })
    expect(watchLines(item({ state: 'stopped' }), copy)).toEqual({ often: 'Not looking here.', why: null })
    expect(watchLines(item({ state: 'paused' }), copy)).toEqual({ often: 'Taking a break.', why: null })
  })

  it('still reads a state it does not know', () => {
    expect(watchLines(item({ state: 'listening' }), copy).often).toBe('Every 30 minutes')
  })
})

describe('what is said about a whole group', () => {
  it('says nothing when all is well', () => {
    expect(providerNotice(group())).toBeNull()
  })

  it('puts needing a newer Selu before everything else', () => {
    expect(providerNotice(group({ status: 'ignored', needs_newer_selu: true, problems: [{ code: 'contract_too_new', at: 'contract' }] }, []))).toBe('newer')
  })

  it('tells a skill that is not set up from one that could not be read', () => {
    expect(providerNotice(group({}, []))).toBe('not_set_up')
    expect(providerNotice(group({ status: 'partial' }, []))).toBe('not_set_up')
    expect(providerNotice(group({ status: 'ignored' }, []))).toBe('unreadable')
    expect(providerNotice(group({ status: 'partial' }))).toBe('partial')
  })

  it('names what a skill could watch before it is set up', () => {
    expect(declaredThings(group({ declared: [{ id: 'bookings', name: 'New bookings' }, { id: 'x', name: ' ' }] }, []))).toEqual([{ id: 'bookings', name: 'New bookings' }])
    expect(declaredThings(group({}, []))).toEqual([])
  })

  it('names what a skill reports by itself next to what is looked at, each name once', () => {
    // The server lists watchers, what is kept up to date and listeners that stand alone.
    const declared = [{ id: 'visits', name: 'Visits' }, { id: 'diary', name: 'Your diary' }, { id: 'doorbell', name: 'The doorbell' }, { id: 'visits_again', name: 'visits ' }]
    expect(declaredThings(group({ declared }, [])).map((thing) => thing.id)).toEqual(['visits', 'diary', 'doorbell'])
    expect(namedOnce([{ id: 'a', name: 'Inbox' }, { id: 'a', name: 'Inbox' }])).toHaveLength(1)
  })

  it('does not ask for set-up where there is nothing to set up', () => {
    expect(providerNotice(group({ id: 'device:calendar', origin: 'device' }, []))).toBe('nothing')
    expect(providerNotice(group({ id: 'core:feeds', origin: 'core' }, []))).toBe('nothing')
  })
})

describe('after a change', () => {
  it('replaces only the row the server answered with', () => {
    const list = { watching: [group({}, [item(), item({ id: 's-2', name: 'Letters' })]), group({ id: 'device:calendar' }, [item({ id: 's-3' })])] }
    const changed = withChangedItem(list, item({ id: 's-2', name: 'Letters', state: 'stopped', stopped_by_user: true }))!
    expect(changed.watching[0].items.map((row) => [row.id, row.state])).toEqual([['s-1', 'watching'], ['s-2', 'stopped']])
    expect(changed.watching[1]).toEqual(list.watching[1])
    expect(withChangedItem(undefined, item())).toBeUndefined()
  })
})

describe('where new things go', () => {
  const phone = { provider_id: 'device:calendar', name: 'Calendar', on_device: true }
  const skill = { provider_id: 'skill:diary', name: 'Diary', on_device: false }

  it('only asks where more than one place could take something new', () => {
    const choices = destinationChoices([
      { concept: 'event', chosen: null, options: [skill, phone] },
      { concept: 'task', chosen: 'device:calendar', options: [phone] },
    ])
    expect(choices.map((entry) => entry.concept)).toEqual(['event'])
    expect(destinationChoices(undefined)).toEqual([])
  })

  it('leaves out a kind of thing it has no words for', () => {
    expect(destinationChoices([{ concept: 'thing', chosen: null, options: [skill, phone] }])).toEqual([])
  })
})

describe('what the Selu watches by itself', () => {
  const who = { addedBySelu: 'Added by me', addedByYou: 'Added by you' }
  const live = { liveReconnecting: 'Reconnecting.', liveWaiting: 'Waiting for a free place.' }

  it('asks before it looks at something it only suggests, and says why it thought of it', () => {
    expect(watchLines(item({ state: 'suggested', how_often: 'every hour', reason: 'you asked about the new firmware.' }), copy)).toEqual({ often: 'Shall I?', why: 'You asked about the new firmware.' })
  })

  it('says who added a page or a feed, and nothing for what came with a skill or a phone', () => {
    expect(addedByLine(item({ added_by: 'selu', added_by_selu: true }), who)).toBe('Added by me')
    expect(addedByLine(item({ added_by: 'user' }), who)).toBe('Added by you')
    expect(addedByLine(item({ added_by: null }), who)).toBeNull()
    // A server from before `added_by` still says so for what the Selu added.
    expect(addedByLine(item({ added_by_selu: true }), who)).toBe('Added by me')
  })

  it('leaves "the moment something happens" to the server and explains when that is not so right now', () => {
    expect(liveLine(item({ live: 'listening', how_often: 'the moment something happens', every_seconds: null }), live)).toBeNull()
    expect(liveLine(item({ live: 'reconnecting' }), live)).toBe('Reconnecting.')
    expect(liveLine(item({ live: 'waiting' }), live)).toBe('Waiting for a free place.')
    expect(liveLine(item(), live)).toBeNull()
  })

  it('shows an address the way people say it, and only links to web addresses', () => {
    expect(shownAddress('https://www.example.org/news/')).toEqual({ href: 'https://www.example.org/news/', text: 'example.org/news' })
    expect(shownAddress('javascript:alert(1)')).toBeNull()
    expect(shownAddress(null)).toBeNull()
  })

  it('takes a removed page out of the list, and its group with it when nothing else was in it', () => {
    const pages = group({ id: 'core:page', origin: 'core', name: 'Pages' }, [item({ id: 'p-1', removable: true })])
    const list = { watching: [group({}, [item()]), group({ id: 'skill:empty' }, []), pages] }
    const after = withoutItem(list, 'p-1')!
    expect(after.watching.map((entry) => entry.provider.id)).toEqual(['skill:ledger', 'skill:empty'])
    expect(after.watching.some((entry) => entry.items.some((row) => row.id === 'p-1'))).toBe(false)
    expect(withoutItem(undefined, 'p-1')).toBeUndefined()
  })

  it('treats a page that was already removed elsewhere as removed, and nothing else', () => {
    expect(alreadyRemoved(new ApiError(404, 'source.not_found'))).toBe(true)
    // The row then leaves the list exactly as after a removal that worked.
    const list = { watching: [group({ id: 'core:page', origin: 'core' }, [item({ id: 'p-1', removable: true }), item({ id: 'p-2', removable: true })])] }
    expect(withoutItem(list, 'p-1')!.watching[0].items.map((row) => row.id)).toEqual(['p-2'])
    // Anything else is still said: it may not be removed, the server is down, the network is gone.
    for (const other of [new ApiError(404, 'device.not_found'), new ApiError(404), new ApiError(409, 'source.not_found'), new ApiError(403, 'source.not_removable'), new ApiError(500), new Error('network'), null]) expect(alreadyRemoved(other)).toBe(false)
  })
})

describe('a row that could not be read', () => {
  const problem = (changes: Partial<NonNullable<WatchItem['problem']>> = {}) => ({ code: 'tool_failed', message: 'I can\'t read this at the moment.', can_retry: true, retrying: false, since: '2026-12-18T09:00:00Z', next_try_at: '2026-12-18T15:00:00Z', ...changes })
  const now = Date.parse('2026-12-18T10:00:00Z')

  it('offers one more look where a look can help', () => {
    expect(problemHelp(item())).toBeNull()
    expect(problemHelp(item({ problem: problem() }))).toBe('retry')
    expect(problemHelp(item({ problem: problem({ code: 'bad_result' }) }))).toBe('retry')
  })

  it('leads to where it is put right instead when something has to be set up or allowed first', () => {
    expect(problemHelp(item({ problem: problem({ code: 'not_set_up', can_retry: false }) }))).toBe('fix')
    expect(problemHelp(item({ problem: problem({ code: 'blocked', can_retry: true }) }))).toBe('fix')
  })

  it('offers nothing on a server that does not say a look can help', () => {
    expect(problemHelp(item({ problem: { code: 'tool_failed', message: 'I can\'t read this at the moment.' } }))).toBeNull()
    expect(problemHelp(item({ problem: problem({ can_retry: false }) }))).toBeNull()
  })

  it('says when the next try by itself is only while that is ahead and nothing is running', () => {
    expect(nextTryAt(item({ problem: problem() }), now)).toBe('2026-12-18T15:00:00Z')
    expect(nextTryAt(item({ problem: problem({ next_try_at: '2026-12-18T09:30:00Z' }) }), now)).toBeNull()
    expect(nextTryAt(item({ problem: problem({ retrying: true }) }), now)).toBeNull()
    expect(nextTryAt(item({ problem: problem({ can_retry: false }) }), now)).toBeNull()
    expect(nextTryAt(item({ problem: problem({ next_try_at: null }) }), now)).toBeNull()
    expect(nextTryAt(item(), now)).toBeNull()
  })

  it('keeps asking for the list only while a look is running somewhere', () => {
    expect(anyRetrying(undefined)).toBe(false)
    expect(anyRetrying({ watching: [group()] })).toBe(false)
    expect(anyRetrying({ watching: [group({}, [item({ problem: problem() })])] })).toBe(false)
    expect(anyRetrying({ watching: [group(), group({ id: 'skill:letters' }, [item(), item({ id: 's-2', problem: problem({ retrying: true }) })])] })).toBe(true)
  })

  it('words every cause for an administrator, also one it does not know', () => {
    expect(causeKind('timed_out')).toBe('timedOut')
    expect(causeKind('start_failed')).toBe('startFailed')
    expect(causeKind('call_failed.unavailable')).toBe('callFailed')
    expect(causeKind('tool_error')).toBe('toolError')
    expect(causeKind('not_json')).toBe('badAnswer')
    expect(causeKind('items_missing')).toBe('badAnswer')
    expect(causeKind('unreachable')).toBe('unreachable')
    expect(causeKind('no_longer_declared')).toBe('notOffered')
    expect(causeKind('something_new')).toBe('other')
  })
})
