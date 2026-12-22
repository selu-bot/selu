import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it } from 'vitest'
import type { Message } from '../../api'
import { setLanguage } from '../../i18n'
import { LiveStepLine, StepLines } from './StepLines'
import type { Step } from './stepFolding'

const back = (id: string, content: string) => ({ id, role: 'tool', content, created_at: '', compacted: false }) as Message
const step = (kind: Step['kind'], failed = false, result: Message | null = null): Step => ({ kind, failed, result })
const render = (steps: Step[], open = false, failedOpen = false) => renderToStaticMarkup(createElement(StepLines, { steps, open, failedOpen, onToggle: () => undefined, onToggleFailed: () => undefined }))
const inGerman = (draw: () => string) => { setLanguage('de'); try { return draw() } finally { setLanguage('en') } }

describe('the line of a turn’s steps', () => {
  const five = [step('calendar'), step('other'), step('calendar'), step('calendar'), step('calendar')]

  it('is one button that says how many steps and what they worked with', () => {
    const html = render(five)
    expect(html.match(/<button/g)).toHaveLength(1)
    expect(html).toContain('aria-expanded="false"')
    expect(html).toContain('aria-label="5 steps, Calendar. Show the steps"')
    expect(html).toContain('<span>5 steps · Calendar</span>')
    expect(html).not.toContain('step-list')
  })

  it('says one step in the singular and leaves the dot out when there is nothing to name', () => {
    expect(render([step('other')])).toContain('<span>1 step</span>')
    expect(render([step('other')])).toContain('aria-label="1 step. Show the steps"')
  })

  it('lists the steps under itself when opened, equal ones once', () => {
    const html = render(five, true)
    expect(html).toContain('aria-expanded="true"')
    expect(html).toContain('aria-label="5 steps, Calendar. Hide the steps"')
    expect(html.match(/<li>/g)).toHaveLength(3)
    expect(html).toContain('Worked with the calendar ×3')
    expect(html).toContain('Completed another step')
  })

  it('opens what came back from the step itself, one level further in', () => {
    const html = render([step('webSearch', false, back('t1', '{"hits":3}'))], true)
    expect(html).toContain('<details><summary><span>Searched the web</span>')
    expect(html).toContain('<pre>{&quot;hits&quot;:3}</pre>')
    expect(html).not.toContain('Technical details')
    // Nothing came back: nothing to open.
    expect(render([step('webSearch')], true)).not.toContain('<details>')
  })

  it('keeps what did not work in sight, in a line of its own', () => {
    const html = render([step('calendar'), step('calendar', true, back('t1', 'no')), step('email', true)])
    expect(html.match(/<button/g)).toHaveLength(2)
    expect(html).toContain('<span>1 step · Calendar</span>')
    expect(html).toContain('<span>2 steps didn’t work · Calendar, Email</span>')
    expect(html.indexOf('1 step · Calendar')).toBeLessThan(html.indexOf('didn’t work'))
    expect(html).not.toContain('<pre>')
    expect(render([step('calendar'), step('calendar', true, back('t1', 'no'))], false, true)).toContain('<pre>no</pre>')
  })

  it('stands alone when nothing worked', () => {
    const html = render([step('calendar', true)])
    expect(html.match(/<button/g)).toHaveLength(1)
    expect(html).toContain('<span>1 step didn’t work · Calendar</span>')
  })

  it('reads in German', () => {
    const html = inGerman(() => render([step('calendar'), step('memory'), step('webSearch', true)], true))
    expect(html).toContain('<span>2 Schritte · Kalender, Gedächtnis</span>')
    expect(html).toContain('aria-label="2 Schritte, Kalender, Gedächtnis. Schritte ausblenden"')
    expect(html).toContain('<span>1 Schritt hat nicht geklappt · Web</span>')
    expect(html).toContain('Mit dem Kalender gearbeitet')
  })
})

describe('the line while the Selu works', () => {
  const live = (label: string | null, count: number) => renderToStaticMarkup(createElement(LiveStepLine, { label, count }))

  it('says what it is doing right now and how much it has done', () => {
    const html = live('Looking at your calendar…', 3)
    expect(html).toContain('aria-live="polite"')
    expect(html).toContain('Looking at your calendar… · 3 steps so far')
    expect(live('Still working on it (step 9)…', 1)).toContain('Still working on it (step 9)… · 1 step so far')
  })

  it('says that it is working before anything is known, and counts nothing at none', () => {
    expect(live(null, 0)).toContain('<span>Working</span>')
  })

  it('reads in German', () => {
    expect(inGerman(() => live(null, 2))).toContain('Ich kümmere mich · 2 Schritte bisher')
    expect(inGerman(() => live(null, 1))).toContain('1 Schritt bisher')
  })
})
