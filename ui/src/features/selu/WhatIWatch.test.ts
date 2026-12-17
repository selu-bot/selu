import { describe, expect, it } from 'vitest'
import { asLine, declaredThings, providerNotice, watchLines } from './WhatIWatch'
import { withChangedItem, type WatchGroup, type WatchItem } from './watchingApi'

const copy = { stoppedByYou: 'You stopped this.', notWatching: 'Not looking here.', pausedLine: 'Taking a break.' }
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
