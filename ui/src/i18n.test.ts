import { describe, expect, it } from 'vitest'
import { translations } from './i18n'

// People have their Selu, it has skills, it shows cards and tells them what
// it watches. The words of the machinery stay out of what they read.
const MACHINERY = /\b(agents?|agenten?|triggers?|schedules?|zeitpl[aä]ne?|sources?|quellen?|connectors?|konnektor(en)?|plugins?|signals?|signale?)\b/i

describe('the shared strings', () => {
  it('never use a word of the machinery, in either language', () => {
    for (const [language, strings] of Object.entries(translations)) {
      for (const [key, text] of Object.entries(strings)) {
        expect(MACHINERY.test(text), `${language}.${key}: "${text}"`).toBe(false)
      }
    }
  })

  it('call the chat what people call it: their Selu', () => {
    expect(translations.en.yourSelu).toBe('Your Selu')
    expect(translations.de.yourSelu).toBe('Dein Selu')
  })
})
