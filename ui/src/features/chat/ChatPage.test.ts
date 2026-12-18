import { describe, expect, it } from 'vitest'
import { isReadOnly } from './ChatPage'

describe('a conversation held over a connection that is gone', () => {
  it('can only be read', () => {
    expect(isReadOnly('closed')).toBe(true)
    // Anything that is not the web chat is not written into either.
    expect(isReadOnly('something-else')).toBe(true)
  })

  it('keeps the composer for the web chat and while nothing says what it is', () => {
    expect(isReadOnly('web')).toBe(false)
    expect(isReadOnly(undefined)).toBe(false)
    expect(isReadOnly(null)).toBe(false)
  })
})
