import { describe, expect, it } from 'vitest'
import { audienceLine, choiceOf, FOR_EVERYONE, losing, sameChoice, withAudience, withPerson } from './audience'

const people = [
  { id: 'jan', display_name: 'Jan', has: true },
  { id: 'annabell', display_name: 'Annabell', has: true },
  { id: 'later', display_name: 'Later', has: false },
]

describe('who has a skill', () => {
  it('starts as it is stored', () => {
    expect(choiceOf({ audience: 'everyone', people })).toEqual(FOR_EVERYONE)
    expect(choiceOf({ audience: 'chosen', people })).toEqual({ audience: 'chosen', ids: ['jan', 'annabell'] })
  })

  it('takes the skill from nobody just by switching to chosen people', () => {
    const chosen = withAudience(FOR_EVERYONE, 'chosen', ['jan', 'annabell'])
    expect(chosen).toEqual({ audience: 'chosen', ids: ['jan', 'annabell'] })
    expect(losing({ people: people.slice(0, 2) }, chosen)).toEqual([])
    expect(withAudience(chosen, 'chosen', [])).toBe(chosen)
    expect(withAudience(chosen, 'everyone', [])).toEqual(FOR_EVERYONE)
  })

  it('names the people who would lose it, the admin included', () => {
    const chosen = withPerson({ audience: 'chosen', ids: ['jan', 'annabell'] }, 'jan', false)
    expect(chosen.ids).toEqual(['annabell'])
    expect(losing({ people }, chosen)).toEqual(['Jan'])
    expect(losing({ people }, withPerson(chosen, 'later', true))).toEqual(['Jan'])
    expect(losing({ people }, FOR_EVERYONE)).toEqual([])
  })

  it('knows when nothing was changed', () => {
    expect(sameChoice(FOR_EVERYONE, { audience: 'everyone', ids: ['x'] })).toBe(true)
    expect(sameChoice({ audience: 'chosen', ids: ['a', 'b'] }, { audience: 'chosen', ids: ['b', 'a'] })).toBe(true)
    expect(sameChoice({ audience: 'chosen', ids: ['a'] }, { audience: 'chosen', ids: ['b'] })).toBe(false)
    expect(sameChoice({ audience: 'chosen', ids: [] }, FOR_EVERYONE)).toBe(false)
  })

  it('says on the card who it is for, and reads an older server as everyone', () => {
    expect(audienceLine({})).toEqual({ kind: 'everyone' })
    expect(audienceLine({ audience: 'everyone', people_count: 0 })).toEqual({ kind: 'everyone' })
    expect(audienceLine({ audience: 'chosen', people_count: 0 })).toEqual({ kind: 'nobody' })
    expect(audienceLine({ audience: 'chosen', people_count: 1 })).toEqual({ kind: 'one' })
    expect(audienceLine({ audience: 'chosen', people_count: 3 })).toEqual({ kind: 'many', count: 3 })
  })
})
