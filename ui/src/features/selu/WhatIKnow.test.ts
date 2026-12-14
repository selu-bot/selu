import { describe, expect, it } from 'vitest'
import type { ProfileFact } from './aboutApi'
import type { Note } from './memoriesApi'
import { knowledgeGroups } from './WhatIKnow'

const fact = (id: string): ProfileFact => ({ id, fact: `Fact ${id}`, category: '', source: 'manual', updated_at: '2026-12-01T10:00:00Z' })
const note = (id: string, source: string, changes: Partial<Note> = {}): Note => ({ id, memory: `Note ${id}`, tags: '', source, origin_line: null, seen_at: null, expires_at: null, confirmed_at: null, updated_at: '2026-12-10T10:00:00Z', ...changes })

describe('what the Selu knows, in two groups', () => {
  it('keeps what was told apart from what was noticed', () => {
    const groups = knowledgeGroups([fact('f1')], [note('a', 'observed'), note('b', 'manual'), note('c', 'agent'), note('d', 'observed')])
    expect(groups.told.map((entry) => entry.kind === 'fact' ? entry.fact.id : entry.note.id)).toEqual(['f1', 'b', 'c'])
    expect(groups.noticed.map((item) => item.id)).toEqual(['a', 'd'])
  })

  it('lists a confirmed note as told, with where it was seen', () => {
    const confirmed = note('a', 'agent', { origin_line: 'Seen in a mail on 12 Dec', confirmed_at: '2026-12-13T08:00:00Z' })
    const groups = knowledgeGroups([], [confirmed])
    expect(groups.noticed).toEqual([])
    expect(groups.told).toEqual([{ kind: 'note', note: confirmed }])
  })

  it('never offers a kind of note it does not know for confirmation', () => {
    const groups = knowledgeGroups([], [note('a', 'imported')])
    expect(groups.noticed).toEqual([])
    expect(groups.told).toHaveLength(1)
  })

  it('copes with nothing at all', () => {
    expect(knowledgeGroups([], [])).toEqual({ told: [], noticed: [] })
  })
})
