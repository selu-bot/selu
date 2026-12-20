import { describe, expect, it } from 'vitest'
import { seluSearch } from './router'

describe('the address of the Selu chat', () => {
  it('names the card to arrive at', () => {
    expect(seluSearch({ card: 'card-1' })).toEqual({ card: 'card-1' })
    expect(seluSearch({})).toEqual({})
    expect(seluSearch({ card: 7 })).toEqual({})
  })

  it('says when the person arrives answering it, and only with a card', () => {
    expect(seluSearch({ card: 'card-1', reply: true })).toEqual({ card: 'card-1', reply: true })
    expect(seluSearch({ card: 'card-1', reply: 'true' })).toEqual({ card: 'card-1', reply: true })
    expect(seluSearch({ card: 'card-1', reply: 'no' })).toEqual({ card: 'card-1' })
    expect(seluSearch({ reply: true })).toEqual({})
  })
})
