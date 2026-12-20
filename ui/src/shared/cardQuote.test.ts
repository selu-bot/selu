import { describe, expect, it } from 'vitest'
import { composeCardQuote, splitCardQuote } from './cardQuote'

describe('a message about a card', () => {
  it('ends with the card’s title as one quoted line, as the server writes it for a button', () => {
    expect(composeCardQuote('Tell her Friday works', 'Karin asks about Friday')).toBe('Tell her Friday works\n\n> Karin asks about Friday')
  })

  it('is only the quoted line when nothing was typed (photos alone)', () => {
    expect(composeCardQuote('', 'Karin asks about Friday')).toBe('> Karin asks about Friday')
  })

  it('keeps a title on one line and adds nothing for an empty one', () => {
    expect(composeCardQuote('Yes', 'Two\nlines ')).toBe('Yes\n\n> Two lines')
    expect(composeCardQuote('Yes', ' \n ')).toBe('Yes')
  })

  it('is read back as the words and the card', () => {
    expect(splitCardQuote('Tell her Friday works\n\n> Karin asks about Friday')).toEqual({ text: 'Tell her Friday works', about: 'Karin asks about Friday' })
    expect(splitCardQuote('> Karin asks about Friday')).toEqual({ text: '', about: 'Karin asks about Friday' })
    expect(splitCardQuote(composeCardQuote('One\n\n> not this\n\nTwo', 'This one'))).toEqual({ text: 'One\n\n> not this\n\nTwo', about: 'This one' })
  })

  it('leaves everything else as it is', () => {
    expect(splitCardQuote('Just words')).toEqual({ text: 'Just words', about: null })
    expect(splitCardQuote('He said\n\n> one\n> two')).toEqual({ text: 'He said\n\n> one\n> two', about: null })
    expect(splitCardQuote('He said\n\n> one\n\nand left')).toEqual({ text: 'He said\n\n> one\n\nand left', about: null })
    expect(splitCardQuote('Words\n\n> ')).toEqual({ text: 'Words\n\n> ', about: null })
  })
})
