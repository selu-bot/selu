// The pose table and the parts catalogue are data: selu-character.json, the
// master copy of the file the iOS app carries too. This module only reads it,
// with the same rules as the iOS renderer (SeluKit/Character): it resolves a
// stored look into drawable parts, keeps free colours readable, works out the
// pose at an instant, and maps what is happening in the app to a state.
import rawCatalogue from './selu-character.json'

export type Point = { x: number; y: number }

export const POSE_KEYS = [
  'eye_dx', 'eye_dy', 'eye_open', 'smile_curve', 'smile_open', 'ear_tilt', 'ear_lift',
  'body_dx', 'body_dy', 'squash', 'scale', 'tilt', 'cheek', 'saturation',
] as const
export type PoseKey = typeof POSE_KEYS[number]
/** Where every moving part is at one instant, in the 64×64 space of the file. */
export type SeluPose = Record<PoseKey, number>

/** In priority order: when several apply, the first wins. */
export const SELU_STATES = ['asleep', 'sorry', 'listening', 'speaking', 'thinking', 'has-something', 'pleased', 'resting'] as const
export type SeluState = typeof SELU_STATES[number]
/** The states the web enters. Listening and speaking need a voice, which the web chat does not have. */
export const WEB_STATES: SeluState[] = SELU_STATES.filter((state) => state !== 'listening' && state !== 'speaking')
/** Entering these states is read out once. */
export const ANNOUNCED_STATES: SeluState[] = ['has-something', 'sorry']

/** Anchors every body must have. A body without one of them is not drawn. */
export const REQUIRED_BODY_ANCHORS = [
  'eye_left', 'eye_right', 'cheek_left', 'cheek_right', 'smile', 'face',
  'ear_left', 'ear_right', 'head_top', 'crown', 'side_left', 'side_right', 'neck',
] as const

/** Where something can be worn, one thing per place, in the order the editors offer them. */
export const ACCESSORY_SLOTS = ['head', 'face', 'cheek', 'mouth', 'neck', 'ear', 'back', 'tail', 'pattern', 'extra'] as const
export type AccessorySlot = typeof ACCESSORY_SLOTS[number]
/** 'back' is behind the body, 'skin' on the body under the face, 'front' over everything. */
export const ACCESSORY_LAYERS = ['back', 'skin', 'front'] as const
export type AccessoryLayer = typeof ACCESSORY_LAYERS[number]

export type LoopKind = 'float' | 'breathe' | 'bob' | 'talk' | 'hop'
export type SeluLoop = {
  kind: string
  period: number
  amplitude: number
  tilt: number
  duration: number
  squash: number
  idleOnly: boolean
  /** The loop adds nothing after this many periods. Null: it never stops. */
  count: number | null
}

export type StateEntry = {
  pose: SeluPose
  /** Shown instead of `pose` where nothing may move. */
  still: SeluPose
  loop: SeluLoop | null
  /** Added to the pose, multiplied by the level (0…1). */
  level: SeluPose | null
  blinks: boolean
  returnsTo: SeluState | null
}

export type BodyPart = { id: string; d: string; anchors: Record<string, Point> }
export type EarPart = {
  id: string; d: string | null; pivot: Point; offsets: Record<string, Point>
  /** A lighter shape on each ear, under the body. It turns with the ear. */
  inner: { d: string; fill: Paint; fillOpacity: number } | null
}
export type Palette = {
  id: string; from: string; to: string; shadow: string | null
  /** The version of the file this palette came with. An app from before version 2 does not know palettes from 2 on. */
  since: number
}
export type Paint = 'ink' | 'white' | 'blush' | 'body' | `#${string}`
export type AccessoryShape = {
  anchor: string
  d: string
  fill: Paint | null
  fillOpacity: number
  stroke: Paint | null
  strokeWidth: number
  clip: boolean
  /** 'outline': the body's own outline above its sides. 'body': the whole outline. Both grown by `grow`. */
  fit: 'outline' | 'body' | null
  grow: number
  layer: AccessoryLayer
}
export type AccessoryPart = { id: string; slot: AccessorySlot; follows: 'head' | 'ears' | 'none'; layer: AccessoryLayer; shapes: AccessoryShape[] }
/** A ready-made character: a whole look under a name. */
export type SeluCharacterPreset = { id: string; look: SeluLook }

export type BlushRule = { keepChroma: number; hueShift: number; minSaturation: number; lightness: number; minContrast: number }

export type SeluCatalogue = {
  version: number
  viewbox: number
  face: {
    ink: string
    white: string
    blush: string
    blushOpacity: number
    eye: { rx: number; ry: number; pupilR: number; highlightR: number; highlightDx: number; highlightDy: number; maxDx: number; maxDy: number; lidBelow: number; lidHalfWidth: number; lidDepth: number; lidStroke: number }
    cheek: { rx: number; ry: number; rule: BlushRule }
    smile: { halfWidth: number; depth: number; stroke: number; openDown: number; openUp: number }
  }
  fill: { gradientFrom: Point; gradientTo: Point; shadowOpacity: number; shadowRadius: number; shadowDy: number }
  tiltPivot: Point
  squashPivot: Point
  blink: { period: number; first: number; duration: number; closed: number }
  transition: { response: number; damping: number; crossfade: number }
  states: Record<SeluState, StateEntry>
  bodies: BodyPart[]
  ears: EarPart[]
  palettes: Palette[]
  accessories: AccessoryPart[]
  /** The slots in the order their accessories are drawn within a layer. */
  drawOrder: AccessorySlot[]
  /** The pale edge behind dark outlines, so they hold on a dark page; null: none. */
  rim: { color: string; opacity: number; width: number } | null
  characters: SeluCharacterPreset[]
  /** For "Surprise me": how likely each slot wears something, 0…1. */
  surprise: Partial<Record<AccessorySlot, number>>
  defaultBody: BodyPart
  defaultEars: EarPart
  defaultPalette: Palette
}

// ── Reading the file ─────────────────────────────────────────────────────────

type Json = Record<string, unknown>
const isObject = (value: unknown): value is Json => Boolean(value) && typeof value === 'object' && !Array.isArray(value)
const num = (value: unknown, fallback: number) => typeof value === 'number' && Number.isFinite(value) ? value : fallback
const list = (value: unknown): Json[] => Array.isArray(value) ? value.filter(isObject) : []
const point = (value: unknown): Point | null => Array.isArray(value) && value.length === 2 && value.every((part) => typeof part === 'number' && Number.isFinite(part)) ? { x: value[0], y: value[1] } : null
const points = (value: unknown): Record<string, Point> => Object.fromEntries(Object.entries(isObject(value) ? value : {}).flatMap(([name, raw]) => {
  const parsed = point(raw)
  return parsed ? [[name, parsed] as const] : []
}))
const isPath = (value: unknown): value is string => typeof value === 'string' && /^\s*[Mm]/.test(value)
const isSlot = (value: unknown): value is AccessorySlot => (ACCESSORY_SLOTS as readonly unknown[]).includes(value)
const isLayer = (value: unknown): value is AccessoryLayer => (ACCESSORY_LAYERS as readonly unknown[]).includes(value)
const PAINTS = ['ink', 'white', 'blush', 'body']

function readPose(raw: unknown, base: SeluPose): SeluPose {
  const source = isObject(raw) ? raw : {}
  return Object.fromEntries(POSE_KEYS.map((key) => [key, num(source[key], base[key])])) as SeluPose
}

const ZERO_POSE = Object.fromEntries(POSE_KEYS.map((key) => [key, 0])) as SeluPose
const BRAND_POSE: SeluPose = { eye_dx: 1.2, eye_dy: -1.2, eye_open: 1, smile_curve: 1, smile_open: 0, ear_tilt: 0, ear_lift: 0, body_dx: 0, body_dy: 0, squash: 0, scale: 1, tilt: 0, cheek: 1, saturation: 1 }

function readLoop(raw: unknown): SeluLoop | null {
  if (!isObject(raw) || typeof raw.kind !== 'string') return null
  const count = num(raw.count, 0)
  return {
    kind: raw.kind,
    period: num(raw.period, 1),
    amplitude: num(raw.amplitude, 0),
    tilt: num(raw.tilt, 0),
    duration: num(raw.duration, 0.5),
    squash: num(raw.squash, 0),
    idleOnly: raw.idle_only === true,
    count: Number.isInteger(count) && count > 0 ? count : null,
  }
}

function readPaint(value: unknown, known: readonly string[]): Paint | null {
  if (typeof value !== 'string') return null
  if (known.includes(value)) return value as Paint
  const hex = parseHexColor(value)
  return hex ? toHex(hex) as Paint : null
}

/** Reads a catalogue file. Entries that cannot be drawn (a body without all
 *  its anchors, an accessory for an unknown slot, a shape with no paint) are
 *  left out. Throws only when there is no usable default body, ears or palette. */
export function readCatalogue(input: unknown): SeluCatalogue {
  const raw = isObject(input) ? input : {}
  const face = isObject(raw.face) ? raw.face : {}
  const eye = isObject(face.eye) ? face.eye : {}
  const cheek = isObject(face.cheek) ? face.cheek : {}
  const smile = isObject(face.smile) ? face.smile : {}
  const fill = isObject(raw.body_fill) ? raw.body_fill : {}
  const pivots = isObject(raw.pivots) ? raw.pivots : {}
  const blink = isObject(raw.blink) ? raw.blink : {}
  const transition = isObject(raw.transition) ? raw.transition : {}
  const defaults = isObject(raw.defaults) ? raw.defaults : {}
  const poseDefaults = readPose(raw.pose_defaults, BRAND_POSE)

  const bodies = list(raw.bodies).flatMap((body): BodyPart[] => {
    const anchors = points(body.anchors)
    if (typeof body.id !== 'string' || !isPath(body.d) || !REQUIRED_BODY_ANCHORS.every((name) => anchors[name])) return []
    return [{ id: body.id, d: body.d, anchors }]
  })
  const ears = list(raw.ears).flatMap((part): EarPart[] => {
    if (typeof part.id !== 'string' || (part.d != null && !isPath(part.d))) return []
    const innerFill = isObject(part.inner) ? readPaint(part.inner.fill, PAINTS) : null
    const inner = isObject(part.inner) && isPath(part.inner.d) && innerFill ? { d: part.inner.d, fill: innerFill, fillOpacity: num(part.inner.fill_opacity, 1) } : null
    return [{ id: part.id, d: isPath(part.d) ? part.d : null, pivot: point(part.pivot) ?? { x: 0, y: 0 }, offsets: points(part.offsets), inner: isPath(part.d) ? inner : null }]
  })
  const palettes = list(raw.palettes).flatMap((palette): Palette[] => {
    const from = parseHexColor(palette.from)
    const to = parseHexColor(palette.to)
    const shadow = parseHexColor(palette.shadow)
    if (typeof palette.id !== 'string' || !from || !to) return []
    return [{ id: palette.id, from: toHex(from), to: toHex(to), shadow: shadow ? toHex(shadow) : null, since: num(palette.since, 1) }]
  })
  const accessories = list(raw.accessories).flatMap((part): AccessoryPart[] => {
    if (typeof part.id !== 'string' || !isSlot(part.slot)) return []
    const layer: AccessoryLayer = isLayer(part.layer) ? part.layer : 'front'
    const shapes = list(part.shapes).flatMap((shape): AccessoryShape[] => {
      const fillPaint = readPaint(shape.fill, PAINTS)
      const stroke = readPaint(shape.stroke, PAINTS)
      if (typeof shape.anchor !== 'string' || !isPath(shape.d) || (!fillPaint && !stroke)) return []
      return [{
        anchor: shape.anchor, d: shape.d, fill: fillPaint, fillOpacity: num(shape.fill_opacity, 1),
        stroke, strokeWidth: num(shape.stroke_width, 1), clip: shape.clip === true,
        fit: shape.fit === 'outline' || shape.fit === 'body' ? shape.fit : null, grow: num(shape.grow, 0),
        layer: isLayer(shape.layer) ? shape.layer : layer,
      }]
    })
    if (shapes.length === 0) return []
    return [{
      id: part.id, slot: part.slot,
      follows: part.follows === 'ears' || part.follows === 'none' ? part.follows : 'head',
      layer,
      shapes,
    }]
  })
  // Slots the file does not order are drawn last, in the order the editors know them.
  const named = Array.isArray(raw.draw_order) ? raw.draw_order.filter(isSlot) : []
  const drawOrder = [...new Set([...named, ...ACCESSORY_SLOTS])]
  const characters = list(raw.characters).flatMap((entry): SeluCharacterPreset[] => typeof entry.id === 'string' && isObject(entry.look) ? [{ id: entry.id, look: parseLook(entry.look) }] : [])
  const surprise = Object.fromEntries(Object.entries(isObject(raw.surprise) ? raw.surprise : {}).filter(([slot, chance]) => isSlot(slot) && typeof chance === 'number' && Number.isFinite(chance)))

  const rimColor = isObject(raw.rim) ? parseHexColor(raw.rim.color) : null
  const rimWidth = isObject(raw.rim) ? num(raw.rim.width, 0) : 0
  const rim = isObject(raw.rim) && rimColor && rimWidth > 0 ? { color: toHex(rimColor), opacity: clamp(num(raw.rim.opacity, 1)), width: rimWidth } : null

  const defaultBody = bodies.find((body) => body.id === defaults.body)
  const defaultEars = ears.find((part) => part.id === defaults.ears)
  const defaultPalette = palettes.find((palette) => palette.id === defaults.palette)
  if (!defaultBody || !defaultEars || !defaultPalette) throw new Error('The character file has no usable default body, ears or palette.')

  const resting: StateEntry = { pose: poseDefaults, still: poseDefaults, loop: null, level: null, blinks: false, returnsTo: null }
  const states = Object.fromEntries(SELU_STATES.map((state) => [state, resting])) as Record<SeluState, StateEntry>
  for (const entry of list(raw.states)) {
    if (!isSeluState(entry.id)) continue
    const pose = readPose(entry.pose, poseDefaults)
    states[entry.id] = {
      pose,
      still: entry.still == null ? pose : readPose(entry.still, poseDefaults),
      loop: readLoop(entry.loop),
      level: isObject(entry.level) ? readPose(entry.level, ZERO_POSE) : null,
      blinks: entry.blink === true,
      returnsTo: isSeluState(entry.returns_to) ? entry.returns_to : null,
    }
  }

  return {
    version: num(raw.version, 1),
    viewbox: num(raw.viewbox, 64) > 0 ? num(raw.viewbox, 64) : 64,
    face: {
      ink: hexOr(face.ink, '#2d2b55'),
      white: hexOr(face.white, '#ffffff'),
      blush: hexOr(face.blush, '#ff4070'),
      blushOpacity: num(face.blush_opacity, 0.2),
      eye: {
        rx: num(eye.rx, 4.6), ry: num(eye.ry, 5.6), pupilR: num(eye.pupil_r, 2.6),
        highlightR: num(eye.highlight_r, 0.9), highlightDx: num(eye.highlight_dx, 1), highlightDy: num(eye.highlight_dy, -1.2),
        maxDx: num(eye.max_dx, 2.2), maxDy: num(eye.max_dy, 3),
        lidBelow: num(eye.lid_below, 0.12), lidHalfWidth: num(eye.lid_half_width, 4), lidDepth: num(eye.lid_depth, 2.4), lidStroke: num(eye.lid_stroke, 1.6),
      },
      cheek: {
        rx: num(cheek.rx, 4), ry: num(cheek.ry, 2),
        rule: {
          keepChroma: num(cheek.keep_chroma, 0.85), hueShift: num(cheek.hue_shift, 30), minSaturation: num(cheek.min_saturation, 0.75),
          lightness: num(cheek.lightness, 0.68), minContrast: num(cheek.min_contrast, 1.05),
        },
      },
      smile: { halfWidth: num(smile.half_width, 5), depth: num(smile.depth, 4.5), stroke: num(smile.stroke, 1.8), openDown: num(smile.open_down, 3.5), openUp: num(smile.open_up, 2.5) },
    },
    fill: {
      gradientFrom: point(fill.gradient_from) ?? { x: 3.2, y: 3.2 },
      gradientTo: point(fill.gradient_to) ?? { x: 60.8, y: 60.8 },
      shadowOpacity: num(fill.shadow_opacity, 0.2), shadowRadius: num(fill.shadow_radius, 5.5), shadowDy: num(fill.shadow_dy, 7),
    },
    tiltPivot: point(pivots.tilt) ?? { x: 32, y: 32 },
    squashPivot: point(pivots.squash) ?? { x: 32, y: 59 },
    blink: { period: num(blink.period, 6), first: num(blink.first, 2.8), duration: num(blink.duration, 0.24), closed: num(blink.closed, 0.12) },
    transition: { response: num(transition.response, 0.45), damping: num(transition.damping, 0.7), crossfade: num(transition.crossfade, 0.3) },
    states, bodies, ears, palettes, accessories, drawOrder, rim, characters, surprise, defaultBody, defaultEars, defaultPalette,
  }
}

export function isSeluState(value: unknown): value is SeluState {
  return typeof value === 'string' && (SELU_STATES as readonly string[]).includes(value)
}

// ── Colours ──────────────────────────────────────────────────────────────────

/** An sRGB colour with components from 0 to 1. */
type Rgb = { r: number; g: number; b: number }
const clamp = (value: number, low = 0, high = 1) => Math.min(Math.max(value, low), high)
const rgb = (r: number, g: number, b: number): Rgb => ({ r: clamp(r), g: clamp(g), b: clamp(b) })

/** Accepts `#rrggbb` or `rrggbb`, upper or lower case. Anything else is null. */
export function parseHexColor(value: unknown): Rgb | null {
  if (typeof value !== 'string') return null
  const match = /^#?([0-9a-f]{6})$/i.exec(value.trim())
  if (!match) return null
  const hex = parseInt(match[1], 16)
  return rgb(((hex >> 16) & 0xff) / 255, ((hex >> 8) & 0xff) / 255, (hex & 0xff) / 255)
}

function toHex({ r, g, b }: Rgb) {
  const part = (channel: number) => Math.round(channel * 255).toString(16).padStart(2, '0')
  return `#${part(r)}${part(g)}${part(b)}`
}

function hexOr(value: unknown, fallback: string) {
  const parsed = parseHexColor(value)
  return parsed ? toHex(parsed) : fallback
}

function luminance({ r, g, b }: Rgb) {
  const linear = (c: number) => c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4
  return 0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
}

function contrast(a: Rgb, b: Rgb) {
  const [light, dark] = [luminance(a), luminance(b)].sort((x, y) => y - x)
  return (light + 0.05) / (dark + 0.05)
}

/** WCAG contrast ratio of two `#rrggbb` colours, 1 (identical) to 21. */
export function contrastRatio(a: string, b: string): number {
  const first = parseHexColor(a)
  const second = parseHexColor(b)
  return first && second ? contrast(first, second) : 1
}

const chroma = ({ r, g, b }: Rgb) => Math.max(r, g, b) - Math.min(r, g, b)
const mix = (a: Rgb, b: Rgb, amount: number): Rgb => {
  const t = clamp(amount)
  return rgb(a.r + (b.r - a.r) * t, a.g + (b.g - a.g) * t, a.b + (b.b - a.b) * t)
}

function toHsl({ r, g, b }: Rgb) {
  const max = Math.max(r, g, b)
  const min = Math.min(r, g, b)
  const lightness = (max + min) / 2
  const delta = max - min
  if (delta <= 0) return { hue: 0, saturation: 0, lightness }
  const saturation = delta / (1 - Math.abs(2 * lightness - 1))
  let hue = max === r ? ((g - b) / delta) % 6 : max === g ? (b - r) / delta + 2 : (r - g) / delta + 4
  hue /= 6
  if (hue < 0) hue += 1
  return { hue, saturation, lightness }
}

function fromHsl(hue: number, saturation: number, lightness: number): Rgb {
  const c = (1 - Math.abs(2 * lightness - 1)) * saturation
  const h = hue * 6
  const x = c * (1 - Math.abs(h % 2 - 1))
  const [r, g, b] = h < 1 ? [c, x, 0] : h < 2 ? [x, c, 0] : h < 3 ? [0, c, x] : h < 4 ? [0, x, c] : h < 5 ? [x, 0, c] : [c, 0, x]
  const m = lightness - c / 2
  return rgb(r + m, g + m, b + m)
}

const WHITE = rgb(1, 1, 1)
const BLACK = rgb(0, 0, 0)

/** What a body colour is checked against, and the smallest ratio accepted:
 *  the white of the eyes, the ink of the pupils and smile, a light page and a
 *  dark page. The same numbers as `SeluContrast` on iOS. */
function contrastFailures(color: Rgb, ink: Rgb) {
  const requirements: [Rgb, number][] = [[WHITE, 1.6], [ink, 2.5], [WHITE, 1.3], [BLACK, 3]]
  return requirements.filter(([reference, minimum]) => contrast(color, reference) < minimum).map(([reference]) => reference)
}

/** The closest colour of the same hue the face is readable on. */
function nudge(color: Rgb, ink: Rgb): Rgb {
  let failing = contrastFailures(color, ink)
  if (failing.length === 0) return color
  const { hue, saturation, lightness: start } = toHsl(color)
  let lightness = start
  let candidate = color
  // 200 steps of half a percent cover the whole lightness range.
  for (let step = 0; step < 200; step += 1) {
    const tooLight = failing.some((reference) => luminance(reference) > 0.5)
    lightness += tooLight ? -0.005 : 0.005
    if (lightness < 0 || lightness > 1) break
    candidate = fromHsl(hue, saturation, lightness)
    failing = contrastFailures(candidate, ink)
    if (failing.length === 0) return candidate
  }
  return candidate
}

export function isReadableBodyColor(color: string, catalogue = seluCatalogue): boolean {
  const parsed = parseHexColor(color)
  const ink = parseHexColor(catalogue.face.ink)
  return Boolean(parsed && ink && contrastFailures(parsed, ink).length === 0)
}

/** Moves a free colour lighter or darker, same hue, until the face is readable
 *  on it. Readable colours come back unchanged; a colour is never rejected. */
export function nudgeBodyColor(color: string, catalogue = seluCatalogue): { color: string; nudged: boolean } {
  const parsed = parseHexColor(color)
  const ink = parseHexColor(catalogue.face.ink)
  if (!parsed || !ink) return { color, nudged: false }
  const moved = nudge(parsed, ink)
  return { color: toHex(moved), nudged: moved !== parsed }
}

/** The cheek colour for a body with this gradient: the brand blush where it
 *  stays clean, otherwise a deeper, warmer shade of the body, or null when no
 *  blush would read (`face.cheek` in the file; `SeluBlush` on iOS). */
export function blushFor(from: string, to: string, catalogue = seluCatalogue): string | null {
  const { blush, blushOpacity, cheek: { rule } } = catalogue.face
  const start = parseHexColor(from)
  const end = parseHexColor(to)
  const brand = parseHexColor(blush)
  if (!start || !end || !brand) return blush
  const skin = mix(start, end, 0.5)
  if (chroma(mix(skin, brand, blushOpacity)) >= chroma(skin) * rule.keepChroma) return blush
  const { hue, saturation, lightness } = toHsl(skin)
  // The short way round the colour wheel, and never past the blush itself.
  let turn = (toHsl(brand).hue - hue) % 1
  if (turn > 0.5) turn -= 1
  if (turn < -0.5) turn += 1
  const limit = Math.max(0, rule.hueShift) / 360
  let shifted = (hue + clamp(turn, -limit, limit)) % 1
  if (shifted < 0) shifted += 1
  const deeper = fromHsl(shifted, Math.min(1, Math.max(saturation, rule.minSaturation)), clamp(lightness * rule.lightness))
  return contrast(mix(skin, deeper, blushOpacity), skin) >= rule.minContrast ? toHex(deeper) : null
}

// ── Looks ────────────────────────────────────────────────────────────────────

/** What the server stores as `look_json`. It is not interpreted there, so
 *  everything in it is treated as untrusted here. Every key is optional and
 *  `{}` is the brand look. */
export type SeluLook = {
  body?: string
  ears?: string
  /** A free pick of the two gradient stops as `#rrggbb`. Wins over `palette` when both stops are valid. */
  colors?: { from: string; to: string }
  palette?: string
  accessories?: string[]
}

export type ResolvedLook = {
  body: BodyPart
  ears: EarPart
  /** The preset in use, or null for a free choice of colours. A look that names a preset and exactly its two colours uses that preset. */
  palette: string | null
  from: string
  to: string
  shadow: string
  /** The cheek colour for these body colours; null when the cheeks stay bare. */
  blush: string | null
  /** True when a free colour was moved to keep the face readable. */
  nudged: boolean
  accessories: AccessoryPart[]
}

/** Reads `look_json`, as an object or as its JSON text. Never throws: a key
 *  of the wrong type is ignored, anything unreadable is the brand look. Ids
 *  this version does not know are kept, so saving does not damage a newer look. */
export function parseLook(input: unknown): SeluLook {
  let value = input
  if (typeof value === 'string') {
    try { value = JSON.parse(value) } catch { return {} }
  }
  if (!isObject(value)) return {}
  const look: SeluLook = {}
  if (typeof value.body === 'string') look.body = value.body
  if (typeof value.ears === 'string') look.ears = value.ears
  if (isObject(value.colors) && typeof value.colors.from === 'string' && typeof value.colors.to === 'string') look.colors = { from: value.colors.from, to: value.colors.to }
  if (typeof value.palette === 'string') look.palette = value.palette
  if (Array.isArray(value.accessories)) {
    const ids = value.accessories.filter((id): id is string => typeof id === 'string')
    if (ids.length > 0) look.accessories = ids
  }
  return look
}

/** The parts and colours to draw, with every fallback applied: an unknown
 *  body, ears or palette becomes the brand default; unknown accessories are
 *  dropped; of two accessories for the same slot the first wins; free colours
 *  that are not valid fall back to the palette, and valid ones are nudged
 *  until the face is readable on them. The accessories come back in the
 *  order they are drawn, whatever order the look names them in. */
export function resolveLook(input?: unknown, catalogue = seluCatalogue): ResolvedLook {
  const look = parseLook(input)
  const body = catalogue.bodies.find((part) => part.id === look.body) ?? catalogue.defaultBody
  const ears = catalogue.ears.find((part) => part.id === look.ears) ?? catalogue.defaultEars

  let colors: Pick<ResolvedLook, 'palette' | 'from' | 'to' | 'shadow' | 'nudged'>
  const pickedFrom = parseHexColor(look.colors?.from)
  const pickedTo = parseHexColor(look.colors?.to)
  const ink = parseHexColor(catalogue.face.ink) ?? BLACK
  if (pickedFrom && pickedTo) {
    const from = nudge(pickedFrom, ink)
    const to = nudge(pickedTo, ink)
    // Drawn from the two colours as always; the preset is only named, so the editors can mark it.
    const named = catalogue.palettes.find((palette) => palette.id === look.palette)
    const isPreset = named !== undefined && named.from === toHex(pickedFrom) && named.to === toHex(pickedTo)
    colors = { palette: isPreset ? named.id : null, from: toHex(from), to: toHex(to), shadow: toHex(to), nudged: from !== pickedFrom || to !== pickedTo }
  } else {
    const preset = catalogue.palettes.find((palette) => palette.id === look.palette) ?? catalogue.defaultPalette
    colors = { palette: preset.id, from: preset.from, to: preset.to, shadow: preset.shadow ?? preset.to, nudged: false }
  }

  const usedSlots = new Set<AccessorySlot>()
  const accessories: AccessoryPart[] = []
  for (const id of look.accessories ?? []) {
    const part = catalogue.accessories.find((accessory) => accessory.id === id)
    if (!part || usedSlots.has(part.slot)) continue
    usedSlots.add(part.slot)
    accessories.push(part)
  }
  accessories.sort((a, b) => catalogue.drawOrder.indexOf(a.slot) - catalogue.drawOrder.indexOf(b.slot))

  return { body, ears, ...colors, blush: blushFor(colors.from, colors.to, catalogue), accessories }
}

/** Whether a shape gets the rim: it is on the page (not on the skin, not kept
 *  inside the body) and its edge is ink. */
export function isRimmed(shape: AccessoryShape): boolean {
  if (shape.layer === 'skin' || shape.clip) return false
  return shape.stroke ? shape.stroke === 'ink' : shape.fill === 'ink'
}

/** Where a named anchor is for this body and these ears; null when the body has none. */
export function anchorPoint(look: Pick<ResolvedLook, 'body' | 'ears'>, name: string): Point | null {
  const at = look.body.anchors[name]
  if (!at) return null
  const offset = look.ears.offsets[name] ?? { x: 0, y: 0 }
  return { x: at.x + offset.x, y: at.y + offset.y }
}

// ── Changing a look ──────────────────────────────────────────────────────────

/** A look with this preset palette. A palette an app from before version 2
 *  does not know is written with its two colours beside its id, so that app
 *  draws the same colours instead of the brand's; the palettes it knows are
 *  written by id alone, as they always were. */
export function withPalette(look: SeluLook, id: string, catalogue = seluCatalogue): SeluLook {
  const { colors: _dropped, ...rest } = look
  const palette = catalogue.palettes.find((each) => each.id === id)
  if (!palette || palette.since < 2) return { ...rest, palette: id }
  return { ...rest, palette: id, colors: { from: palette.from, to: palette.to } }
}

/** A look with two colours picked freely. The preset underneath is kept
 *  when every app knows it, as it always was; a preset from version 2 on is
 *  dropped, because it is written with colours of its own and would
 *  otherwise still be taken for the preset. */
export function withOwnColours(look: SeluLook, colors: { from: string; to: string }, catalogue = seluCatalogue): SeluLook {
  const { palette, ...rest } = look
  const named = catalogue.palettes.find((each) => each.id === palette)
  return palette !== undefined && (!named || named.since < 2) ? { ...rest, palette, colors } : { ...rest, colors }
}

/** The look of a ready-made character, the way it is stored; null for an id this version does not know. */
export function characterLook(id: string, catalogue = seluCatalogue): SeluLook | null {
  const preset = catalogue.characters.find((each) => each.id === id)
  if (!preset) return null
  return preset.look.palette ? withPalette(preset.look, preset.look.palette, catalogue) : { ...preset.look }
}

/** Whether two looks are drawn the same: the same parts and the same colours. */
export function sameLook(a: unknown, b: unknown, catalogue = seluCatalogue): boolean {
  const key = (input: unknown) => {
    const look = resolveLook(input, catalogue)
    return JSON.stringify([look.body.id, look.ears.id, look.from, look.to, look.shadow, look.accessories.map((part) => part.id)])
  }
  return key(a) === key(b)
}

/** The ready-made character a look is, if it is exactly one of them. */
export function characterOf(look: unknown, catalogue = seluCatalogue): string | null {
  return catalogue.characters.find((preset) => sameLook(look, characterLook(preset.id, catalogue), catalogue))?.id ?? null
}

/** "Surprise me": a body, ears and a preset palette picked at random, and in
 *  each slot something with the probability the file gives it. `random`
 *  returns numbers from 0 up to (not including) 1. */
export function surpriseLook(random: () => number = Math.random, catalogue = seluCatalogue): SeluLook {
  const pick = <T,>(items: T[]): T => items[Math.min(items.length - 1, Math.floor(random() * items.length))]
  const accessories: string[] = []
  for (const slot of ACCESSORY_SLOTS) {
    const parts = catalogue.accessories.filter((part) => part.slot === slot)
    if (parts.length > 0 && random() < (catalogue.surprise[slot] ?? 0)) accessories.push(pick(parts).id)
  }
  const look: SeluLook = { body: pick(catalogue.bodies).id, ears: pick(catalogue.ears).id }
  if (accessories.length > 0) look.accessories = accessories
  return withPalette(look, pick(catalogue.palettes).id, catalogue)
}

// ── Poses over time ──────────────────────────────────────────────────────────

const addPose = (a: SeluPose, b: SeluPose, factor = 1): SeluPose => Object.fromEntries(POSE_KEYS.map((key) => [key, a[key] + b[key] * factor])) as SeluPose

/** Seconds after the state began at which a counted loop is over: a hop when
 *  its last jump lands, every other kind after its last full period. */
export function loopFinishesAt(loop: SeluLoop): number | null {
  if (!loop.count || !isLoopKind(loop.kind) || loop.period <= 0) return null
  if (loop.kind === 'hop' && loop.duration > 0) return (loop.count - 1) * loop.period + Math.min(loop.duration, loop.period)
  return loop.count * loop.period
}

function isLoopKind(kind: string): kind is LoopKind {
  return kind === 'float' || kind === 'breathe' || kind === 'bob' || kind === 'talk' || kind === 'hop'
}

/** What the loop adds to the pose `time` seconds after the state began (`loops` in the file). */
export function loopDelta(loop: SeluLoop, time: number): SeluPose {
  const delta = { ...ZERO_POSE }
  if (!isLoopKind(loop.kind) || loop.period <= 0 || !Number.isFinite(time)) return delta
  const t = Math.max(0, time)
  const finishesAt = loopFinishesAt(loop)
  if (finishesAt !== null && t >= finishesAt) return delta
  const turn = 2 * Math.PI * t / loop.period
  if (loop.kind === 'float') {
    const w = (1 - Math.cos(turn)) / 2
    delta.body_dy = -loop.amplitude * w
    delta.tilt = loop.tilt * w
  } else if (loop.kind === 'breathe') {
    delta.squash = -loop.amplitude * Math.sin(turn)
  } else if (loop.kind === 'bob') {
    delta.body_dy = loop.amplitude * Math.sin(turn)
    delta.tilt = loop.tilt * Math.sin(turn)
  } else if (loop.kind === 'talk') {
    delta.smile_open = loop.amplitude * Math.abs(Math.sin(turn / 2)) * (0.65 + 0.35 * Math.sin(turn * 0.31))
  } else if (loop.duration > 0) {
    const v = (t % loop.period) / loop.duration
    if (v < 1) {
      delta.body_dy = -loop.amplitude * Math.sin(Math.PI * v)
      delta.squash = -loop.squash * Math.sin(Math.PI * v)
    }
  }
  return delta
}

/** What `eye_open` is multiplied by `time` seconds after the state began. */
export function blinkFactor(time: number, catalogue = seluCatalogue): number {
  const { period, first, duration, closed } = catalogue.blink
  if (period <= 0 || duration <= 0 || !(time >= first)) return 1
  const phase = (time - first) % period
  if (phase >= duration) return 1
  const dip = 1 - Math.abs(2 * phase / duration - 1)
  return 1 - (1 - closed) * dip * dip * (3 - 2 * dip)
}

/** When and into what a state settles by itself; null for a state that lasts
 *  until the caller changes it. */
export function settlingOf(state: SeluState, catalogue = seluCatalogue): { after: number; into: SeluState } | null {
  const entry = catalogue.states[state]
  const after = entry.loop ? loopFinishesAt(entry.loop) : null
  if (!entry.returnsTo || entry.returnsTo === state || after === null || !(after > 0)) return null
  return { after, into: entry.returnsTo }
}

export type StateWeights = Partial<Record<SeluState, number>>

/** A weighted mix of moving states: each state's pose, plus its loop, plus
 *  what the level adds, with the blink applied. While a spring carries the
 *  weights from one state to the next, the poses and their loops blend. */
export function blendedPose(weights: StateWeights, level: number, elapsed: (state: SeluState) => number, catalogue = seluCatalogue): SeluPose {
  const loudness = Number.isFinite(level) ? clamp(level) : 0
  let total = { ...ZERO_POSE }
  let eyeFactor = 0
  for (const state of SELU_STATES) {
    const weight = weights[state] ?? 0
    if (weight === 0) continue
    const entry = catalogue.states[state]
    const time = elapsed(state)
    let pose = entry.pose
    if (entry.loop && !(entry.loop.idleOnly && loudness > 0)) pose = addPose(pose, loopDelta(entry.loop, time))
    if (loudness > 0 && entry.level) pose = addPose(pose, entry.level, loudness)
    total = addPose(total, pose, weight)
    eyeFactor += weight * (entry.blinks ? blinkFactor(time, catalogue) : 1)
  }
  total.eye_open *= eyeFactor
  return total
}

/** How far a spring has travelled `time` seconds after it was released: 0 at
 *  the start, 1 at rest, a little past 1 on the way when it is underdamped. */
export function springProgress(time: number, catalogue = seluCatalogue): number {
  const { response, damping } = catalogue.transition
  if (!(time > 0)) return 0
  if (response <= 0) return 1
  const omega = 2 * Math.PI / response
  const zeta = clamp(damping, 0.05, 1)
  if (zeta >= 1) return 1 - Math.exp(-omega * time) * (1 + omega * time)
  const damped = omega * Math.sqrt(1 - zeta * zeta)
  return 1 - Math.exp(-zeta * omega * time) * (Math.cos(damped * time) + zeta * omega / damped * Math.sin(damped * time))
}

// ── State from what is happening ─────────────────────────────────────────────

export type SeluSignals = {
  /** The live connection to the server is down. */
  streamDown?: boolean
  /** Inside the quiet hours the person chose. Only sleeps when nothing is waiting. */
  quietHours?: boolean
  /** Something just went wrong (a failed send, a failed reply). */
  hasError?: boolean
  /** Selu is working on a reply. */
  runActive?: boolean
  /** Number of open cards waiting for the person. */
  pendingCards?: number
  /** Selu is waiting for a yes or no. */
  pendingApproval?: boolean
  /** A reply or a task finished a moment ago. */
  justCompleted?: boolean
}

export function resolveSeluState(signals: SeluSignals): SeluState {
  const waiting = (signals.pendingCards ?? 0) > 0 || Boolean(signals.pendingApproval)
  const applies: Record<SeluState, boolean> = {
    asleep: Boolean(signals.streamDown) || (Boolean(signals.quietHours) && !waiting && !signals.runActive && !signals.hasError),
    sorry: Boolean(signals.hasError),
    listening: false,
    speaking: false,
    thinking: Boolean(signals.runActive),
    'has-something': waiting,
    pleased: Boolean(signals.justCompleted),
    resting: true,
  }
  return SELU_STATES.find((state) => applies[state]) ?? 'resting'
}

export const seluCatalogue = readCatalogue(rawCatalogue)
