import { createElement, Fragment } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { afterEach, describe, expect, it } from 'vitest'
import { setLanguage } from '../i18n'
import { BrandMark } from './BrandMark'
import { SeluCharacter, describeSeluState, figureGeometry } from './SeluCharacter'
import rawCatalogue from './selu-character.json'
import {
  ACCESSORY_SLOTS, POSE_KEYS, REQUIRED_BODY_ANCHORS, SELU_STATES, WEB_STATES, blendedPose, blinkFactor, blushFor, contrastRatio,
  isReadableBodyColor, loopDelta, nudgeBodyColor, parseLook, readCatalogue, resolveLook, resolveSeluState, seluCatalogue, settlingOf, springProgress,
} from './seluCharacterModel'

afterEach(() => setLanguage('en'))

const render = (props: Parameters<typeof SeluCharacter>[0]) => renderToStaticMarkup(createElement(SeluCharacter, props))
const brand = resolveLook(undefined)

describe('the character file', () => {
  it('parses, and nothing in it is left out as undrawable', () => {
    const raw = rawCatalogue as unknown as { bodies: unknown[]; ears: unknown[]; palettes: unknown[]; accessories: { shapes: unknown[] }[]; states: { id: string }[] }
    const catalogue = readCatalogue(rawCatalogue)
    expect(catalogue.bodies).toHaveLength(raw.bodies.length)
    expect(catalogue.ears).toHaveLength(raw.ears.length)
    expect(catalogue.palettes).toHaveLength(raw.palettes.length)
    expect(catalogue.accessories).toHaveLength(raw.accessories.length)
    catalogue.accessories.forEach((part, index) => expect(part.shapes, part.id).toHaveLength(raw.accessories[index].shapes.length))
    expect(raw.states.map((state) => state.id)).toEqual([...SELU_STATES])
    expect(catalogue.viewbox).toBe(64)
  })

  it('has the parts both clients offer', () => {
    expect(seluCatalogue.bodies.map((part) => part.id)).toEqual(['round', 'square', 'tall', 'drop'])
    expect(seluCatalogue.ears.map((part) => part.id)).toEqual(['round', 'pointed', 'floppy', 'none'])
    expect(seluCatalogue.palettes.map((part) => part.id)).toEqual(['coral', 'sky', 'mint', 'lilac', 'sun', 'slate'])
    expect(Object.fromEntries(seluCatalogue.accessories.map((part) => [part.id, part.slot]))).toEqual({
      glasses: 'face', hat: 'head', bow: 'head', scarf: 'neck', headphones: 'ear', beanie: 'head', bowtie: 'neck',
    })
    for (const part of seluCatalogue.accessories) expect(ACCESSORY_SLOTS).toContain(part.slot)
  })

  it('gives every body every anchor the face and every accessory need', () => {
    const needed = new Set<string>(REQUIRED_BODY_ANCHORS)
    for (const part of seluCatalogue.accessories) {
      for (const shape of part.shapes) {
        needed.add(shape.anchor)
        if (shape.fit === 'outline') { needed.add('side_left'); needed.add('side_right') }
      }
    }
    for (const body of seluCatalogue.bodies) {
      for (const anchor of needed) expect(body.anchors[anchor], `${body.id}.${anchor}`).toEqual({ x: expect.any(Number), y: expect.any(Number) })
      expect(body.anchors.side_right.x, body.id).toBeGreaterThan(body.anchors.side_left.x)
    }
  })

  it('draws every accessory on every body with every ears', () => {
    for (const body of seluCatalogue.bodies) {
      for (const ears of seluCatalogue.ears) {
        for (const part of seluCatalogue.accessories) {
          const html = render({ look: { body: body.id, ears: ears.id, accessories: [part.id] } })
          expect(html, `${part.id} on ${body.id}/${ears.id}`).toContain(`data-part="${part.id}"`)
          const group = html.slice(html.indexOf(`data-part="${part.id}"`))
          expect((group.slice(0, group.indexOf('</g></g>')).match(/<path/g) ?? []).length, `${part.id} on ${body.id}`).toBe(part.shapes.length)
        }
      }
    }
  })

  it('leaves out what cannot be drawn instead of failing', () => {
    const raw = JSON.parse(JSON.stringify(rawCatalogue))
    delete raw.bodies[1].anchors.crown
    raw.accessories[0].slot = 'tail'
    raw.accessories[1].shapes[0].fill = 'sparkles'
    raw.palettes[1].from = 'blue'
    const catalogue = readCatalogue(raw)
    expect(catalogue.bodies.map((part) => part.id)).not.toContain('square')
    expect(catalogue.accessories.map((part) => part.id)).not.toContain('glasses')
    expect(catalogue.accessories.find((part) => part.id === 'hat')?.shapes).toHaveLength(2)
    expect(catalogue.palettes.map((part) => part.id)).not.toContain('sky')
    expect(() => readCatalogue({})).toThrow()
  })
})

describe('reading a look', () => {
  it('gives the brand look when nothing is stored', () => {
    for (const input of [undefined, null, {}, '{}', '']) {
      const look = resolveLook(input)
      expect(look.body.id).toBe('round')
      expect(look.ears.id).toBe('round')
      expect(look.palette).toBe('coral')
      expect([look.from, look.to, look.shadow]).toEqual(['#ff7eb3', '#ff6b5a', '#ff695b'])
      expect(look.blush).toBe('#ff4070')
      expect(look.accessories).toEqual([])
    }
  })

  it('reads ids, a palette and accessories, from an object or from JSON text', () => {
    const stored = { body: 'tall', ears: 'pointed', palette: 'sky', accessories: ['glasses', 'scarf'] }
    for (const input of [stored, JSON.stringify(stored)]) {
      const look = resolveLook(input)
      expect(look.body.id).toBe('tall')
      expect(look.ears.id).toBe('pointed')
      expect(look.palette).toBe('sky')
      expect([look.from, look.to, look.shadow]).toEqual(['#6cc3ff', '#4a8cff', '#4a8cff'])
      expect(look.accessories.map((part) => part.id)).toEqual(['glasses', 'scarf'])
    }
  })

  it('lets colours win over the palette only when both stops are valid', () => {
    const free = resolveLook({ palette: 'mint', colors: { from: '#F6A13C', to: 'd9482b' } })
    expect(free.palette).toBeNull()
    expect([free.from, free.to, free.shadow, free.nudged]).toEqual(['#f6a13c', '#d9482b', '#d9482b', false])
    for (const colors of [{ from: 'red', to: '#d9482b' }, { from: '#f6a13c' }, { from: '#fa3', to: '#d9482b' }, 'mint', 7]) {
      expect(resolveLook({ palette: 'mint', colors }).palette, JSON.stringify(colors)).toBe('mint')
    }
  })

  it('falls back to the brand default for unknown ids and never throws', () => {
    const strange = { body: 'cube', ears: 'antennae', palette: 'aurora', accessories: ['jetpack', 42, null] }
    expect(resolveLook(strange)).toEqual(brand)
    for (const input of ['not json', [1, 2], 12, true, { body: 3, ears: {}, palette: [], accessories: 'hat' }]) expect(resolveLook(input)).toEqual(brand)
    // The old web ids are gone: no aliases.
    expect(resolveLook({ palette: 'blush' }).palette).toBe('coral')
    expect(resolveLook({ palette: 'sunrise' }).palette).toBe('coral')
  })

  it('keeps ids it does not know, so saving does not damage a newer look', () => {
    expect(parseLook({ body: 'cube', palette: 'aurora', accessories: ['jetpack', 4], extra: true })).toEqual({ body: 'cube', palette: 'aurora', accessories: ['jetpack'] })
    expect(parseLook('{"accessories":[]}')).toEqual({})
  })

  it('wears one accessory per slot, the first named wins, in the order given', () => {
    const look = resolveLook({ accessories: ['hat', 'beanie', 'glasses', 'bow', 'headphones', 'scarf', 'bowtie'] })
    expect(look.accessories.map((part) => part.id)).toEqual(['hat', 'glasses', 'headphones', 'scarf'])
    expect(resolveLook({ accessories: ['beanie', 'bowtie', 'hat', 'scarf'] }).accessories.map((part) => part.id)).toEqual(['beanie', 'bowtie'])
  })
})

describe('colours', () => {
  it('keeps every preset readable without touching it', () => {
    for (const palette of seluCatalogue.palettes) {
      expect(isReadableBodyColor(palette.from), palette.id).toBe(true)
      expect(isReadableBodyColor(palette.to), palette.id).toBe(true)
    }
  })

  it('darkens a colour that would hide the eyes and lightens one that would hide the smile, keeping the hue', () => {
    const pale = nudgeBodyColor('#fdfdfd')
    expect(pale.nudged).toBe(true)
    expect(contrastRatio(pale.color, '#ffffff')).toBeGreaterThanOrEqual(1.6)
    const dark = nudgeBodyColor('#1b1a33')
    expect(dark.nudged).toBe(true)
    expect(contrastRatio(dark.color, seluCatalogue.face.ink)).toBeGreaterThanOrEqual(2.5)
    expect(contrastRatio(dark.color, '#000000')).toBeGreaterThanOrEqual(3)
    for (const { color } of [pale, dark]) expect(isReadableBodyColor(color)).toBe(true)
    expect(nudgeBodyColor('#ff6b5a')).toEqual({ color: '#ff6b5a', nudged: false })
    expect(resolveLook({ colors: { from: '#fff6c9', to: '#000000' } }).nudged).toBe(true)
  })

  it('derives the blush from the body: the brand pink where it stays clean, a deeper shade of the body elsewhere', () => {
    expect(blushFor('#ff7eb3', '#ff6b5a')).toBe('#ff4070')
    for (const id of ['sky', 'mint']) {
      const palette = seluCatalogue.palettes.find((part) => part.id === id)!
      const blush = blushFor(palette.from, palette.to)
      expect(blush, id).toMatch(/^#[0-9a-f]{6}$/)
      expect(blush, id).not.toBe('#ff4070')
      expect(resolveLook({ palette: id }).blush).toBe(blush)
    }
    // On grey the brand pink adds colour instead of taking it away.
    expect(blushFor('#808080', '#808080')).toBe('#ff4070')
  })
})

describe('poses over time', () => {
  const resting = seluCatalogue.states.resting

  it('rests in the brand pose, with a full pose for every state', () => {
    expect(resting.pose).toEqual({ eye_dx: 1.2, eye_dy: -1.2, eye_open: 1, smile_curve: 1, smile_open: 0, ear_tilt: 0, ear_lift: 0, body_dx: 0, body_dy: 0, squash: 0, scale: 1, tilt: 0, cheek: 1, saturation: 1 })
    expect(resting.still).toEqual(resting.pose)
    for (const state of SELU_STATES) {
      expect(Object.keys(seluCatalogue.states[state].pose), state).toEqual([...POSE_KEYS])
      expect(Object.keys(seluCatalogue.states[state].still), state).toEqual([...POSE_KEYS])
    }
    expect(seluCatalogue.states.asleep.pose).toMatchObject({ eye_open: 0, saturation: 0.45 })
    expect(seluCatalogue.states.listening.level).toMatchObject({ ear_lift: 3, ear_tilt: 7, scale: 0.05, eye_dx: 0 })
  })

  it('floats, bobs and hops as the file says', () => {
    expect(loopDelta(resting.loop!, 0).body_dy).toBeCloseTo(0)
    expect(loopDelta(resting.loop!, 1.9)).toMatchObject({ body_dy: -3, tilt: 1.5 })
    const bob = seluCatalogue.states.thinking.loop!
    expect(loopDelta(bob, 1.7 / 4).body_dy).toBeCloseTo(1.3)
    const hop = seluCatalogue.states.pleased.loop!
    expect(loopDelta(hop, 0.25)).toMatchObject({ body_dy: -6, squash: -0.06 })
    expect(loopDelta(hop, 1).body_dy).toBe(0)
    expect(loopDelta(hop, 1.75).body_dy).toBeCloseTo(-6)
    expect(loopDelta(hop, 2.1).body_dy).toBe(0)
    expect(loopDelta(hop, 3.25).body_dy).toBe(0)
  })

  it('lets pleased settle to resting after the same time as on iOS: when the second hop lands', () => {
    expect(settlingOf('pleased')).toEqual({ after: 2, into: 'resting' })
    for (const state of SELU_STATES.filter((each) => each !== 'pleased')) expect(settlingOf(state), state).toBeNull()
  })

  it('blinks at 2.8 s and then every 6 s, only in states that blink', () => {
    expect(blinkFactor(1)).toBe(1)
    expect(blinkFactor(2.92)).toBeCloseTo(0.12)
    expect(blinkFactor(3.2)).toBe(1)
    expect(blinkFactor(8.92)).toBeCloseTo(0.12)
    expect(blendedPose({ resting: 1 }, 0, () => 2.92).eye_open).toBeCloseTo(0.12)
    expect(blendedPose({ pleased: 1 }, 0, () => 2.92).eye_open).toBeCloseTo(0.92)
  })

  it('blends two states while a spring carries one into the other', () => {
    const half = blendedPose({ resting: 0.5, sorry: 0.5 }, 0, () => 0)
    expect(half.body_dy).toBeCloseTo(1.25)
    expect(half.smile_curve).toBeCloseTo(0.4)
    expect(springProgress(0)).toBe(0)
    expect(springProgress(0.2)).toBeGreaterThan(0.5)
    expect(Math.max(...[0.3, 0.4, 0.5].map((time) => springProgress(time)))).toBeGreaterThan(1)
    expect(springProgress(3)).toBeCloseTo(1, 3)
  })

  it('follows the level while listening and speaking', () => {
    const loud = blendedPose({ listening: 1 }, 1, () => 0)
    expect(loud.ear_lift).toBeCloseTo(3.8)
    expect(loud.scale).toBeCloseTo(1.05)
    // A real level replaces the fixed talking rhythm.
    expect(blendedPose({ speaking: 1 }, 0.5, () => 0.19).smile_open).toBeCloseTo(0.52)
    expect(blendedPose({ speaking: 1 }, 0, () => 0.19).smile_open).toBeGreaterThan(0.52)
  })
})

describe('resolveSeluState', () => {
  it('rests when nothing is going on', () => {
    expect(resolveSeluState({})).toBe('resting')
  })

  it('follows the priority order, the first that applies wins', () => {
    expect(WEB_STATES).toEqual(['asleep', 'sorry', 'thinking', 'has-something', 'pleased', 'resting'])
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

describe('SeluCharacter', () => {
  it('draws the brand mark when resting with no look', () => {
    const html = render({})
    expect(html).toContain('data-state="resting"')
    expect(html).toContain('viewBox="0 0 64 64"')
    expect(html).toContain(`d="${brand.body.d}"`)
    expect(html).toContain('translate(21 14) scale(1 1) rotate(0 3 6)')
    expect(html).toContain('translate(43 14) scale(-1 1) rotate(0 3 6)')
    expect(html).toContain('stop-color="#ff7eb3"')
    expect(html).toContain('stop-color="#ff6b5a"')
    expect(html).toContain('flood-color="#ff695b"')
    expect(html).toContain('d="M27 42.5 Q32 47 37 42.5"')
    expect(html).toContain('translate(1.2 -1.2)')
    expect(html).toContain('filter:none')
    expect(html).not.toContain('selu-accessory')
  })

  it('gives two instances their own gradient, shadow and clip', () => {
    const html = renderToStaticMarkup(createElement(Fragment, null, createElement(SeluCharacter, {}), createElement(SeluCharacter, {})))
    const ids = [...html.matchAll(/ id="([^"]+)"/g)].map((match) => match[1])
    expect(ids).toHaveLength(6)
    expect(new Set(ids).size).toBe(6)
    for (const id of ids) {
      expect(id).toMatch(/^[A-Za-z][\w-]*$/)
      expect(html).toContain(`url(#${id})`)
    }
  })

  it('shows the still pose of every state', () => {
    const asleep = render({ state: 'asleep' })
    expect(asleep).toContain('data-state="asleep"')
    expect(asleep).toContain('filter:saturate(0.45)')
    expect(asleep).toContain('class="selu-lid"')
    const pleased = figureGeometry(seluCatalogue.states.pleased.still, brand)
    expect(pleased.head).toContain('translate(0 -2)')
    expect(pleased.mouth).toMatch(/Z$/)
    expect(pleased.mouthFill).toBe(seluCatalogue.face.ink)
    expect(figureGeometry(seluCatalogue.states.asleep.still, brand)).toMatchObject({ eyeOpacity: '0', lidOpacity: '1' })
    expect(figureGeometry(seluCatalogue.states.resting.still, brand)).toMatchObject({ eyeOpacity: '1', lidOpacity: '0', mouthFill: 'none', cheekOpacity: '0.2' })
    // The pupil stays inside the white of the eye.
    expect(figureGeometry({ ...seluCatalogue.states.resting.pose, eye_dx: 9, eye_dy: -9 }, brand).pupil).toBe('translate(2.2 -3)')
    for (const state of SELU_STATES) expect(render({ state }), state).toContain(`data-state="${state}"`)
  })

  it('draws a look with another body, ears, free colours and two accessories', () => {
    const html = render({ look: { body: 'tall', ears: 'pointed', colors: { from: '#8fd3ff', to: '#3a6ff2' }, accessories: ['glasses', 'scarf'] } })
    expect(html).toContain(seluCatalogue.bodies.find((part) => part.id === 'tall')!.d)
    expect(html).toContain(seluCatalogue.ears.find((part) => part.id === 'pointed')!.d)
    expect(html).toContain('data-part="glasses"')
    expect(html).toContain('data-part="scarf"')
    expect(html).toContain('stop-color="#8fd3ff"')
    expect(html).toContain('flood-color="#3a6ff2"')
    // The scarf is kept inside the body outline.
    expect(html).toMatch(/<clipPath id="[^"]+-body">/)
  })

  it('fits the headband to the head of whatever body wears it', () => {
    for (const body of seluCatalogue.bodies) {
      const html = render({ look: { body: body.id, accessories: ['headphones'] } })
      expect(html, body.id).toMatch(/<clipPath id="[^"]+-above">/)
      expect(html.match(new RegExp(`d="${body.d.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}"`, 'g')), body.id).toHaveLength(2)
    }
    expect(render({ look: { ears: 'none' } })).not.toContain('class="selu-ear"')
  })

  it('leaves no gap between a fitted band and the head, and describes it truthfully for a renderer that cannot trace', () => {
    const bands = seluCatalogue.accessories.flatMap((part) => part.shapes.filter((shape) => shape.fit === 'outline'))
    expect(bands.length).toBeGreaterThan(0)
    const body = seluCatalogue.defaultBody
    const left = body.anchors.side_left, right = body.anchors.side_right, top = body.anchors.head_top
    const middle = { x: (left.x + right.x) / 2, y: (left.y + right.y) / 2, half: (right.x - left.x) / 2 }
    for (const band of bands) {
      // The inner edge of the stroke lies behind the body wherever the band is.
      expect(band.strokeWidth / 2).toBeGreaterThan(band.grow)
      // The fallback path is the default body's outline (a circle of radius
      // 24 around 32,35) grown by 'grow', above the line through its sides.
      const grown = 1 + band.grow / middle.half
      const radius = 24 * grown
      const centreY = middle.y + (35 - middle.y) * grown
      const reach = Math.sqrt(radius ** 2 - (centreY - middle.y) ** 2)
      const [, startX, startY, rx, ry, endX, endY] = band.d.match(/^M(-?[\d.]+) (-?[\d.]+) A([\d.]+) ([\d.]+) 0 0 1 (-?[\d.]+) (-?[\d.]+)$/)!.map(Number)
      expect(rx).toBeCloseTo(radius, 1)
      expect(ry).toBeCloseTo(radius, 1)
      expect(startX).toBeCloseTo(-reach, 1)
      expect(endX).toBeCloseTo(reach, 1)
      expect(startY).toBeCloseTo(middle.y - top.y, 1)
      expect(endY).toBeCloseTo(middle.y - top.y, 1)
    }
  })

  it('draws an unknown look exactly like the brand look', () => {
    const strip = (html: string) => html.replace(/selu-[\w-]+?-(fill|shadow|eye)/g, 'id-$1')
    expect(strip(render({ look: { body: 'cube', ears: 'antennae', palette: 'aurora', accessories: ['jetpack'] } }))).toBe(strip(render({})))
  })

  it('is one image labelled with the name and the state, in English and German', () => {
    expect(describeSeluState('thinking', 'Mira', 'en')).toBe('Mira is thinking')
    expect(describeSeluState('thinking', 'Mira', 'de')).toBe('Mira denkt nach')
    expect(describeSeluState('has-something', 'Mira', 'de')).toBe('Mira hat etwas für dich')
    expect(describeSeluState('resting', '  ', 'en')).toBe('Selu is here for you')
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
    expect(html).toContain('brand-face')
    expect(html).not.toContain('role="img"')
    expect(html).not.toContain('aria-live')
  })
})
