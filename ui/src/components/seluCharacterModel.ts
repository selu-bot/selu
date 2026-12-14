// The pose table and the parts catalogue are data (selu-character.json, shared
// with the iOS client). This module only interprets them: it resolves a stored
// look into drawable parts, keeps free colours readable, and maps what is
// happening in the app to one of the character's states.
import rawCatalogue from './selu-character.json'

export type Point = { x: number; y: number }

export type SeluPose = {
  eyeX: number
  eyeY: number
  eyeOpen: number
  smileCurve: number
  smileWidth: number
  smileOpen: number
  earTilt: number
  bodyX: number
  bodyY: number
  tilt: number
  squash: number
  cheek: number
  muted: number
}

export type SeluState = 'asleep' | 'sorry' | 'thinking' | 'has-something' | 'pleased' | 'resting'

export type AnchorName = 'face' | 'head' | 'neck' | 'earLeft' | 'earRight' | 'sideLeft' | 'sideRight'
export type AccessorySlot = 'head' | 'face' | 'neck' | 'ear'

export type BodyPart = { id: string; path: string; anchors: Record<AnchorName, Point> }
export type EarPart = { id: string; path: string; pivot: Point; anchors: { hat: { dy: number } } }
export type Palette = { id: string; from: string; to: string }
export type AccessoryShape = { at: AnchorName; d: string; fill: string; stroke?: string; strokeWidth?: number; fit?: 'sides' }
export type AccessoryPart = { id: string; slot: AccessorySlot; follows: 'body' | 'ears'; shapes: AccessoryShape[] }

export type StateEntry = {
  platforms: string[]
  pose: SeluPose
  loop: string | null
  entry: string | null
  durationMs?: number
  returnsTo?: string
  announce?: boolean
}

type Catalogue = {
  version: number
  space: number
  defaults: { name: string; body: string; ears: string; palette: string }
  gradient: { x1: number; y1: number; x2: number; y2: number }
  pivot: Point
  mutedTowards: string
  face: {
    ink: string
    white: string
    blush: string
    blushOpacity: number
    eye: { gap: number; rx: number; ry: number; pupil: number; highlight: number; highlightOffset: Point }
    cheek: { gap: number; dy: number; rx: number; ry: number }
    smile: { dy: number; halfWidth: number; stroke: number }
  }
  contrast: { minAgainstWhite: number; minAgainstInk: number }
  priority: string[]
  states: Record<string, StateEntry>
  palettes: Palette[]
  bodies: BodyPart[]
  ears: EarPart[]
  accessories: AccessoryPart[]
}

export const seluCatalogue = rawCatalogue as unknown as Catalogue

/** The states the web shows, in priority order (the first that applies wins). */
export const SELU_STATES: SeluState[] = seluCatalogue.priority.filter(
  (id) => seluCatalogue.states[id]?.platforms.includes('web'),
) as SeluState[]

export function isSeluState(value: unknown): value is SeluState {
  return typeof value === 'string' && (SELU_STATES as string[]).includes(value)
}

export function stateEntry(state: SeluState): StateEntry {
  return seluCatalogue.states[state] ?? seluCatalogue.states.resting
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
    thinking: Boolean(signals.runActive),
    'has-something': waiting,
    pleased: Boolean(signals.justCompleted),
    resting: true,
  }
  return SELU_STATES.find((state) => applies[state]) ?? 'resting'
}

// ── Colours ──────────────────────────────────────────────────────────────────

type Rgb = { r: number; g: number; b: number }

export function parseHexColor(value: unknown): Rgb | null {
  if (typeof value !== 'string') return null
  const match = /^#?([0-9a-f]{3}|[0-9a-f]{6})$/i.exec(value.trim())
  if (!match) return null
  const hex = match[1].length === 3 ? match[1].replace(/./g, (digit) => digit + digit) : match[1]
  return { r: parseInt(hex.slice(0, 2), 16), g: parseInt(hex.slice(2, 4), 16), b: parseInt(hex.slice(4, 6), 16) }
}

function toHex({ r, g, b }: Rgb) {
  const part = (channel: number) => Math.round(Math.min(255, Math.max(0, channel))).toString(16).padStart(2, '0')
  return `#${part(r)}${part(g)}${part(b)}`
}

export function relativeLuminance(color: string): number {
  const rgb = parseHexColor(color)
  if (!rgb) return 0
  const linear = (channel: number) => {
    const value = channel / 255
    return value <= 0.04045 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4
  }
  return 0.2126 * linear(rgb.r) + 0.7152 * linear(rgb.g) + 0.0722 * linear(rgb.b)
}

export function contrastRatio(a: string, b: string): number {
  const [light, dark] = [relativeLuminance(a), relativeLuminance(b)].sort((x, y) => y - x)
  return (light + 0.05) / (dark + 0.05)
}

/** A body colour keeps the face readable when the white of the eyes and the
 *  dark smile both stand out on it. Colours in that band also stand out on the
 *  light and on the dark page background. */
export function isReadableBodyColor(color: string): boolean {
  const { face, contrast } = seluCatalogue
  return contrastRatio(color, face.white) >= contrast.minAgainstWhite && contrastRatio(color, face.ink) >= contrast.minAgainstInk
}

function mixRgb(a: Rgb, b: Rgb, amount: number): Rgb {
  return { r: a.r + (b.r - a.r) * amount, g: a.g + (b.g - a.g) * amount, b: a.b + (b.b - a.b) * amount }
}

export function mixColors(a: string, b: string, amount: number): string {
  const from = parseHexColor(a)
  const to = parseHexColor(b)
  if (!from || !to) return a
  return toHex(mixRgb(from, to, Math.min(1, Math.max(0, amount))))
}

/** Moves a free colour just far enough towards dark or light for the face to
 *  stay readable. Returns the colour unchanged when it already is. */
export function nudgeBodyColor(color: string): { color: string; nudged: boolean } {
  const rgb = parseHexColor(color)
  if (!rgb) return { color, nudged: false }
  const normalized = toHex(rgb)
  if (isReadableBodyColor(normalized)) return { color: normalized, nudged: false }
  const { face, contrast } = seluCatalogue
  const tooLight = contrastRatio(normalized, face.white) < contrast.minAgainstWhite
  const target: Rgb = tooLight ? { r: 0, g: 0, b: 0 } : { r: 255, g: 255, b: 255 }
  for (let step = 1; step <= 100; step += 1) {
    const candidate = toHex(mixRgb(rgb, target, step / 100))
    if (isReadableBodyColor(candidate)) return { color: candidate, nudged: true }
  }
  return { color: defaultPalette().to, nudged: true }
}

// ── Looks ────────────────────────────────────────────────────────────────────

/** What the server stores as `look_json`. It is not interpreted there, so
 *  everything in it is treated as untrusted here. */
export type SeluLook = {
  body?: string
  ears?: string
  palette?: string
  colors?: { from?: string; to?: string; palette?: string } | string
  accessories?: string[]
}

export type ResolvedLook = {
  body: BodyPart
  ears: EarPart
  colors: { from: string; to: string }
  /** The preset in use, or null for a free choice of colours. */
  palette: string | null
  /** True when a free colour was moved to keep the face readable. */
  nudged: boolean
  accessories: AccessoryPart[]
}

const SLOT_ORDER: AccessorySlot[] = ['neck', 'face', 'head', 'ear']

function byId<T extends { id: string }>(parts: T[], id: unknown, fallback: string): T {
  return parts.find((part) => part.id === id) ?? parts.find((part) => part.id === fallback) ?? parts[0]
}

function defaultPalette(): Palette {
  return byId(seluCatalogue.palettes, seluCatalogue.defaults.palette, seluCatalogue.defaults.palette)
}

function resolveColors(look: SeluLook): Pick<ResolvedLook, 'colors' | 'palette' | 'nudged'> {
  const fallback = defaultPalette()
  const colors = look.colors
  const paletteId = typeof colors === 'string' ? colors : colors && typeof colors === 'object' && colors.palette ? colors.palette : look.palette
  if (colors && typeof colors === 'object' && parseHexColor(colors.from) && parseHexColor(colors.to)) {
    const from = nudgeBodyColor(colors.from as string)
    const to = nudgeBodyColor(colors.to as string)
    return { colors: { from: from.color, to: to.color }, palette: null, nudged: from.nudged || to.nudged }
  }
  const palette = byId(seluCatalogue.palettes, paletteId, fallback.id)
  return { colors: { from: palette.from, to: palette.to }, palette: palette.id, nudged: false }
}

/** Accepts the stored look as an object or as its JSON text. */
export function parseLook(input: unknown): SeluLook {
  let value = input
  if (typeof value === 'string') {
    try { value = JSON.parse(value) } catch { return {} }
  }
  return value && typeof value === 'object' && !Array.isArray(value) ? value as SeluLook : {}
}

/** Unknown ids fall back to the brand default, so a look made by a newer
 *  client is still shown safely. One accessory per slot: the first one named
 *  for a slot is worn, later ones for the same slot are left off. */
export function resolveLook(input?: unknown): ResolvedLook {
  const look = parseLook(input)
  const { defaults } = seluCatalogue
  const worn = new Map<AccessorySlot, AccessoryPart>()
  for (const id of Array.isArray(look.accessories) ? look.accessories : []) {
    const part = seluCatalogue.accessories.find((accessory) => accessory.id === id)
    if (part && !worn.has(part.slot)) worn.set(part.slot, part)
  }
  return {
    body: byId(seluCatalogue.bodies, look.body, defaults.body),
    ears: byId(seluCatalogue.ears, look.ears, defaults.ears),
    ...resolveColors(look),
    accessories: SLOT_ORDER.flatMap((slot) => worn.get(slot) ?? []),
  }
}

/** Where a shape of an accessory sits on this body with these ears. */
export function anchorPoint(look: Pick<ResolvedLook, 'body' | 'ears'>, at: AnchorName): Point {
  const point = look.body.anchors[at] ?? look.body.anchors.head
  return at === 'head' ? { x: point.x, y: point.y + look.ears.anchors.hat.dy } : point
}

export function smilePath(pose: Pick<SeluPose, 'smileCurve' | 'smileWidth'>, closed = false): string {
  const { dy, halfWidth } = seluCatalogue.face.smile
  const half = round(halfWidth * pose.smileWidth)
  return `M${-half} ${dy} Q0 ${round(dy + pose.smileCurve)} ${half} ${dy}${closed ? 'Z' : ''}`
}

function round(value: number) {
  return Math.round(value * 100) / 100
}
