import { createElement, Fragment } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { afterEach, describe, expect, it } from 'vitest'
import { setLanguage } from '../i18n'
import { BrandMark } from './BrandMark'
import { SeluCharacter, describeSeluState } from './SeluCharacter'
import {
  SELU_STATES, contrastRatio, isReadableBodyColor, nudgeBodyColor, resolveLook, resolveSeluState, seluCatalogue, smilePath, stateEntry,
} from './seluCharacterModel'

afterEach(() => setLanguage('en'))

const render = (props: Parameters<typeof SeluCharacter>[0]) => renderToStaticMarkup(createElement(SeluCharacter, props))

describe('resolveLook', () => {
  it('gives the brand look when nothing is stored', () => {
    const look = resolveLook(undefined)
    expect(look.body.id).toBe('round')
    expect(look.ears.id).toBe('round')
    expect(look.palette).toBe('blush')
    expect(look.colors).toEqual({ from: '#ff7eb3', to: '#ff6b5a' })
    expect(look.accessories).toEqual([])
  })

  it('reads ids, a palette and accessories, from an object or from JSON text', () => {
    const stored = { body: 'tall', ears: 'pointed', palette: 'sky', accessories: ['glasses', 'scarf'] }
    for (const input of [stored, JSON.stringify(stored)]) {
      const look = resolveLook(input)
      expect(look.body.id).toBe('tall')
      expect(look.ears.id).toBe('pointed')
      expect(look.palette).toBe('sky')
      expect(look.accessories.map((part) => part.id).sort()).toEqual(['glasses', 'scarf'])
    }
  })

  it('accepts the palette inside colors as well', () => {
    expect(resolveLook({ colors: { palette: 'mint' } }).palette).toBe('mint')
    expect(resolveLook({ colors: 'lilac' }).palette).toBe('lilac')
  })

  it('falls back to the brand default for unknown ids and broken input', () => {
    const look = resolveLook({ body: 'cube', ears: 'antennae', palette: 'aurora', accessories: ['jetpack', 42, null] })
    expect(look).toEqual(resolveLook(undefined))
    expect(resolveLook('not json')).toEqual(resolveLook(undefined))
    expect(resolveLook([1, 2])).toEqual(resolveLook(undefined))
    expect(resolveLook({ colors: { from: 'red', to: '#12' } }).palette).toBe('blush')
  })

  it('wears one accessory per slot, several slots together', () => {
    const look = resolveLook({ accessories: ['hat', 'beanie', 'glasses', 'bow', 'headphones', 'scarf', 'bowtie'] })
    expect(look.accessories.map((part) => part.id).sort()).toEqual(['bow', 'glasses', 'hat', 'scarf'])
    const slots = look.accessories.map((part) => part.slot)
    expect(new Set(slots).size).toBe(slots.length)
  })

  it('every part of the catalogue has what the drawing needs', () => {
    for (const body of seluCatalogue.bodies) {
      expect(body.path).toMatch(/^M/)
      for (const anchor of ['face', 'head', 'neck', 'earLeft', 'earRight', 'sideLeft', 'sideRight'] as const) expect(body.anchors[anchor]).toEqual({ x: expect.any(Number), y: expect.any(Number) })
    }
    for (const part of seluCatalogue.accessories) {
      expect(['head', 'face', 'neck', 'ear']).toContain(part.slot)
      expect(part.shapes.length).toBeGreaterThan(0)
    }
    expect(seluCatalogue.ears.map((ears) => ears.id)).toEqual(['round', 'pointed', 'floppy', 'none'])
  })
})

describe('colour contrast', () => {
  it('keeps every preset readable without touching it', () => {
    for (const palette of seluCatalogue.palettes) {
      expect(isReadableBodyColor(palette.from), palette.id).toBe(true)
      expect(isReadableBodyColor(palette.to), palette.id).toBe(true)
    }
  })

  it('leaves a readable free colour alone', () => {
    const look = resolveLook({ colors: { from: '#F6A13C', to: '#d9482b' } })
    expect(look.palette).toBeNull()
    expect(look.nudged).toBe(false)
    expect(look.colors).toEqual({ from: '#f6a13c', to: '#d9482b' })
  })

  it('darkens a colour that would hide the eyes', () => {
    const { color, nudged } = nudgeBodyColor('#fdfdfd')
    expect(nudged).toBe(true)
    expect(color).not.toBe('#fdfdfd')
    expect(contrastRatio(color, '#ffffff')).toBeGreaterThanOrEqual(seluCatalogue.contrast.minAgainstWhite)
    expect(isReadableBodyColor(color)).toBe(true)
  })

  it('lightens a colour that would hide the smile', () => {
    const { color, nudged } = nudgeBodyColor('#1b1a33')
    expect(nudged).toBe(true)
    expect(contrastRatio(color, seluCatalogue.face.ink)).toBeGreaterThanOrEqual(seluCatalogue.contrast.minAgainstInk)
    expect(isReadableBodyColor(color)).toBe(true)
  })

  it('reports the nudge on the look', () => {
    const look = resolveLook({ colors: { from: '#fff6c9', to: '#000000' } })
    expect(look.nudged).toBe(true)
    expect(isReadableBodyColor(look.colors.from)).toBe(true)
    expect(isReadableBodyColor(look.colors.to)).toBe(true)
  })
})

describe('resolveSeluState', () => {
  it('rests when nothing is going on', () => {
    expect(resolveSeluState({})).toBe('resting')
  })

  it('follows the priority order, the first that applies wins', () => {
    expect(SELU_STATES).toEqual(['asleep', 'sorry', 'thinking', 'has-something', 'pleased', 'resting'])
    const everything = { streamDown: true, hasError: true, runActive: true, pendingCards: 2, pendingApproval: true, justCompleted: true }
    expect(resolveSeluState(everything)).toBe('asleep')
    expect(resolveSeluState({ ...everything, streamDown: false })).toBe('sorry')
    expect(resolveSeluState({ ...everything, streamDown: false, hasError: false })).toBe('thinking')
    expect(resolveSeluState({ ...everything, streamDown: false, hasError: false, runActive: false })).toBe('has-something')
    expect(resolveSeluState({ pendingApproval: true, justCompleted: true })).toBe('has-something')
    expect(resolveSeluState({ justCompleted: true })).toBe('pleased')
  })

  it('sleeps in quiet hours only while nothing is waiting', () => {
    expect(resolveSeluState({ quietHours: true })).toBe('asleep')
    expect(resolveSeluState({ quietHours: true, justCompleted: true })).toBe('asleep')
    expect(resolveSeluState({ quietHours: true, pendingCards: 1 })).toBe('has-something')
    expect(resolveSeluState({ quietHours: true, runActive: true })).toBe('thinking')
    expect(resolveSeluState({ quietHours: true, hasError: true })).toBe('sorry')
  })
})

describe('pose table', () => {
  it('rests in the brand pose', () => {
    const { pose } = stateEntry('resting')
    expect(smilePath(pose)).toBe('M-5 11.5 Q0 16 5 11.5')
    expect(pose).toMatchObject({ eyeX: 1.2, eyeY: -1.2, eyeOpen: 1, cheek: 1, muted: 0, bodyX: 0, bodyY: 0, tilt: 0, squash: 0, earTilt: 0 })
  })

  it('has a full pose for every state and lets pleased return to resting', () => {
    const keys = Object.keys(stateEntry('resting').pose).sort()
    for (const state of Object.values(seluCatalogue.states)) expect(Object.keys(state.pose).sort()).toEqual(keys)
    expect(stateEntry('pleased').returnsTo).toBe('resting')
    expect(stateEntry('pleased').durationMs).toBeGreaterThan(0)
  })
})

describe('SeluCharacter', () => {
  it('draws the brand mark when resting with no look', () => {
    const html = render({})
    expect(html).toContain('data-state="resting"')
    expect(html).toContain('viewBox="0 0 64 64"')
    expect(html).toContain('d="M8 35a24 24 0 1 0 48 0a24 24 0 1 0-48 0Z"')
    expect(html).toContain('translate(21 14)')
    expect(html).toContain('translate(43 14)')
    expect(html).toContain('stop-color:#ff7eb3')
    expect(html).toContain('stop-color:#ff6b5a')
    expect(html).toContain('--selu-eye-x:1.2')
    expect(html).not.toContain('selu-accessory')
    expect(html).not.toContain('--selu-shadow')
  })

  it('gives two instances their own gradient', () => {
    const html = renderToStaticMarkup(createElement(Fragment, null, createElement(SeluCharacter, {}), createElement(SeluCharacter, {})))
    const ids = [...html.matchAll(/<linearGradient id="([^"]+)"/g)].map((match) => match[1])
    expect(ids).toHaveLength(2)
    expect(new Set(ids).size).toBe(2)
    for (const id of ids) {
      expect(id).toMatch(/^[A-Za-z][\w-]*$/)
      expect(html).toContain(`fill="url(#${id})"`)
    }
  })

  it('puts the pose of the state on the SVG', () => {
    const html = render({ state: 'asleep' })
    expect(html).toContain('data-state="asleep"')
    expect(html).toContain(`--selu-eye-open:${stateEntry('asleep').pose.eyeOpen}`)
    expect(html).not.toContain('stop-color:#ff7eb3')
  })

  it('draws a look with another body, ears, free colours and two accessories', () => {
    const html = render({ look: { body: 'tall', ears: 'pointed', colors: { from: '#8fd3ff', to: '#3a6ff2' }, accessories: ['glasses', 'scarf'] } })
    expect(html).toContain(resolveLook({ body: 'tall' }).body.path)
    expect(html).toContain(resolveLook({ ears: 'pointed' }).ears.path)
    expect(html).toContain('data-part="glasses"')
    expect(html).toContain('data-part="scarf"')
    expect(html).toContain('--selu-shadow')
  })

  it('draws an unknown look exactly like the brand look', () => {
    const strip = (html: string) => html.replace(/selu-face-[\w-]+/g, 'id')
    expect(strip(render({ look: { body: 'cube', ears: 'antennae', palette: 'aurora', accessories: ['jetpack'] } }))).toBe(strip(render({})))
  })

  it('is one image labelled with the name and the state, in English and German', () => {
    expect(describeSeluState('thinking', 'Mira', 'en')).toBe('Mira is thinking')
    expect(describeSeluState('thinking', 'Mira', 'de')).toBe('Mira denkt nach')
    expect(describeSeluState('has-something', 'Mira', 'de')).toBe('Mira hat etwas für dich')
    expect(describeSeluState('resting', '  ', 'en')).toBe('Selu is here')
    for (const language of ['en', 'de'] as const) {
      for (const state of SELU_STATES) expect(describeSeluState(state, 'Mira', language)).toMatch(/^Mira \S/)
    }

    const english = render({ state: 'thinking', name: 'Mira' })
    expect(english.match(/role="img"/g)).toHaveLength(1)
    expect(english).toContain('aria-label="Mira is thinking"')
    setLanguage('de')
    expect(render({ state: 'asleep', name: 'Mira' })).toContain('aria-label="Mira schläft"')
  })

  it('has a quiet live region that says nothing until something changes', () => {
    const html = render({ state: 'has-something', name: 'Mira' })
    expect(html).toContain('<span class="sr-only" role="status" aria-live="polite"></span>')
    expect(render({ state: 'has-something', announce: false })).not.toContain('aria-live')
  })

  it('stays silent inside the brand lockup, which carries the label', () => {
    const html = renderToStaticMarkup(createElement(BrandMark, { animated: true }))
    expect(html).toContain('aria-label="selu"')
    expect(html).toContain('aria-hidden="true"')
    expect(html).toContain('class="selu-character is-animated brand-face"')
    expect(html).not.toContain('role="img"')
    expect(html).not.toContain('aria-live')
    expect(renderToStaticMarkup(createElement(BrandMark, { compact: true }))).not.toContain('is-animated')
  })
})
