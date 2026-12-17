import { describe, expect, it } from 'vitest'
import { answerElsewhereLine } from './ChatPage'

describe('a conversation that takes place in a messenger', () => {
  const copy = { answerInTelegram: 'telegram', answerInImessage: 'imessage', answerInMessenger: 'messenger', connectionGone: 'gone' }

  it('says where to answer instead of offering the composer', () => {
    expect(answerElsewhereLine('telegram', copy)).toBe('telegram')
    expect(answerElsewhereLine('imessage', copy)).toBe('imessage')
    // The connection was removed: it can still be read, and nothing says to write somewhere that is gone.
    expect(answerElsewhereLine('closed', copy)).toBe('gone')
    // A messenger this version does not know by name is still not written into here.
    expect(answerElsewhereLine('something-new', copy)).toBe('messenger')
  })

  it('keeps the composer for the web chat and for a server that does not say', () => {
    expect(answerElsewhereLine('web', copy)).toBeNull()
    expect(answerElsewhereLine(undefined, copy)).toBeNull()
    expect(answerElsewhereLine(null, copy)).toBeNull()
  })
})
