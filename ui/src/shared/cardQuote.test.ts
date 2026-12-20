import { describe, expect, it } from 'vitest'
import { splitCardQuote } from './cardQuote'

describe('a message that names its card in its text, as older ones do', () => {
  it('is read back as the words and the card', () => {
    expect(splitCardQuote('Tell her Friday works\n\n> Karin asks about Friday')).toEqual({ text: 'Tell her Friday works', about: 'Karin asks about Friday' })
    expect(splitCardQuote('> Karin asks about Friday')).toEqual({ text: '', about: 'Karin asks about Friday' })
    expect(splitCardQuote('One\n\n> not this\n\nTwo\n\n> This one')).toEqual({ text: 'One\n\n> not this\n\nTwo', about: 'This one' })
  })

  it('leaves everything else as it is', () => {
    expect(splitCardQuote('Just words')).toEqual({ text: 'Just words', about: null })
    expect(splitCardQuote('He said\n\n> one\n> two')).toEqual({ text: 'He said\n\n> one\n> two', about: null })
    expect(splitCardQuote('He said\n\n> one\n\nand left')).toEqual({ text: 'He said\n\n> one\n\nand left', about: null })
    expect(splitCardQuote('Words\n\n> ')).toEqual({ text: 'Words\n\n> ', about: null })
  })
})
