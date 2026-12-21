import { useEffect, useId, useMemo, useRef, useState, useSyncExternalStore, type CSSProperties } from 'react'
import { defineTranslations, useLanguage, type Language } from '../i18n'
import {
  ANNOUNCED_STATES, anchorPoint, blendedPose, isRimmed, isSeluState, resolveLook, seluCatalogue, settlingOf, springProgress, SELU_STATES,
  type AccessoryLayer, type AccessoryPart, type AccessoryShape, type Paint, type ResolvedLook, type SeluPose, type SeluState, type StateWeights,
} from './seluCharacterModel'

const stateMessages = defineTranslations(
  {
    resting: '{name} is here for you',
    thinking: '{name} is thinking',
    'has-something': '{name} has something for you',
    pleased: '{name} is pleased',
    sorry: '{name} is sorry — something went wrong',
    asleep: '{name} is asleep',
    listening: '{name} is listening',
    speaking: '{name} is speaking',
  },
  {
    resting: '{name} ist für dich da',
    thinking: '{name} denkt nach',
    'has-something': '{name} hat etwas für dich',
    pleased: '{name} freut sich',
    sorry: '{name} tut es leid – da ist etwas schiefgelaufen',
    asleep: '{name} schläft',
    listening: '{name} hört zu',
    speaking: '{name} spricht',
  },
)

/** The state in words, e.g. "Mira is thinking" / "Mira denkt nach". */
export function describeSeluState(state: SeluState, name: string | undefined, language: Language): string {
  return stateMessages[language][state].replace('{name}', name?.trim() || 'Selu')
}

export type SeluCharacterProps = {
  /** The stored look (`look_json`), as an object or as JSON text. Empty means the brand look. */
  look?: unknown
  state?: SeluState
  /** 0…1. While listening the ears follow it, while speaking the mouth does. */
  level?: number
  /** What this Selu is called. Read out together with the state. */
  name?: string
  /** Width and height in pixels. Left out, the size comes from CSS. */
  size?: number
  /** Read out the changes that matter (something is waiting, something went wrong). */
  announce?: boolean
  /** False shows the still pose of the state and starts nothing that runs over time. */
  animated?: boolean
  /** Hide from screen readers, for places where a label nearby already says it. */
  decorative?: boolean
  className?: string
}

const reducedMotionQuery = '(prefers-reduced-motion: reduce)'
const canMatchMedia = typeof window !== 'undefined' && typeof window.matchMedia === 'function'
function subscribeReducedMotion(listener: () => void) {
  if (!canMatchMedia) return () => {}
  const media = window.matchMedia(reducedMotionQuery)
  media.addEventListener('change', listener)
  return () => media.removeEventListener('change', listener)
}
const prefersReducedMotion = () => canMatchMedia && window.matchMedia(reducedMotionQuery).matches

export function SeluCharacter({ look, state = 'resting', level = 0, name, size, announce = true, animated = true, decorative = false, className }: SeluCharacterProps) {
  const language = useLanguage()
  const id = `selu-${useId().replace(/[^a-zA-Z0-9_-]/g, '')}`
  const resolved = useMemo(() => resolveLook(look), [look])
  const requested: SeluState = isSeluState(state) ? state : 'resting'
  const reducedMotion = useSyncExternalStore(subscribeReducedMotion, prefersReducedMotion, () => true)
  const moves = animated && !reducedMotion

  // A state that ends by itself (pleased: two hops) settles into the state the
  // file names without the caller changing anything.
  const [settled, setSettled] = useState<SeluState | null>(null)
  if (settled && settled !== requested) setSettled(null)
  const settling = settlingOf(requested)
  const shown: SeluState = settled === requested && settling ? settling.into : requested
  useEffect(() => {
    if (!animated || !settling) return
    const timer = setTimeout(() => setSettled(requested), settling.after * 1000)
    return () => clearTimeout(timer)
  }, [animated, requested, settling?.after])

  // Where nothing may move, the outgoing still pose is kept for a moment so the
  // change cross-fades. What matters is announced once, on change.
  const [layers, setLayers] = useState<{ current: SeluState; leaving: SeluState | null; announced: SeluState | null; requested: SeluState }>({ current: shown, leaving: null, announced: null, requested })
  if (layers.current !== shown || layers.requested !== requested) {
    setLayers({
      current: shown,
      leaving: layers.current !== shown ? layers.current : layers.leaving,
      announced: layers.requested !== requested ? (ANNOUNCED_STATES.includes(requested) ? requested : null) : layers.announced,
      requested,
    })
  }
  const crossfade = seluCatalogue.transition.crossfade
  useEffect(() => {
    if (!layers.leaving) return
    const timer = setTimeout(() => setLayers((value) => ({ ...value, leaving: null })), crossfade * 1000)
    return () => clearTimeout(timer)
  }, [layers.leaving, layers.current, crossfade])

  const svgRef = useRef<SVGSVGElement>(null)
  const live = useRef({ look: resolved, level, shown })
  useEffect(() => { live.current = { look: resolved, level, shown } })
  const motion = useRef<{ from: StateWeights; target: SeluState; changedAt: number; entered: Partial<Record<SeluState, number>> } | null>(null)

  useEffect(() => {
    const svg = svgRef.current
    if (!moves || !svg) return
    const now = () => performance.now() / 1000
    const appeared = now()
    motion.current = { from: { [live.current.shown]: 1 }, target: live.current.shown, changedAt: appeared - 10, entered: {} }
    const weightsAt = (time: number): StateWeights => {
      const current = motion.current!
      const progress = springProgress(time - current.changedAt)
      const weights: StateWeights = {}
      for (const each of SELU_STATES) {
        const value = (current.from[each] ?? 0) * (1 - progress) + (each === current.target ? progress : 0)
        if (Math.abs(value) > 0.0005) weights[each] = value
      }
      return weights
    }
    return subscribeFrame(() => {
      const time = now()
      const current = motion.current!
      if (current.target !== live.current.shown) {
        // Every state's loop runs on its own clock, so nothing jumps when states change.
        current.from = weightsAt(time)
        current.target = live.current.shown
        current.changedAt = time
        current.entered[current.target] = time
      }
      const pose = blendedPose(weightsAt(time), live.current.level, (each) => time - (current.entered[each] ?? appeared))
      applyGeometry(svg, figureGeometry(pose, live.current.look))
    })
  }, [moves])

  const pose = moves ? seluCatalogue.states[shown].pose : seluCatalogue.states[shown].still
  const label = describeSeluState(shown, name, language)
  const classes = ['selu-character', moves ? 'is-moving' : 'is-still', className ?? ''].filter(Boolean).join(' ')
  const style = { ...(size ? { width: size, height: size } : {}), '--selu-crossfade': `${crossfade}s` } as CSSProperties

  const svg = <svg
    ref={svgRef}
    className={classes}
    viewBox={`0 0 ${seluCatalogue.viewbox} ${seluCatalogue.viewbox}`}
    data-state={shown}
    style={style}
    {...(decorative ? { 'aria-hidden': true } : { role: 'img', 'aria-label': label })}
  >
    {!moves && layers.leaving && <g className="selu-layer is-leaving" key={`leaving-${layers.leaving}`}>
      <Figure look={resolved} pose={seluCatalogue.states[layers.leaving].still} id={`${id}-out`} />
    </g>}
    <g className={`selu-layer${!moves && layers.leaving ? ' is-entering' : ''}`} key={moves ? 'moving' : `still-${shown}`}>
      <Figure look={resolved} pose={pose} id={id} />
    </g>
  </svg>

  if (decorative) return svg
  return <span className="selu-character-root">
    {svg}
    {announce && <span className="sr-only" role="status" aria-live="polite">{layers.announced ? describeSeluState(layers.announced, name, language) : ''}</span>}
  </span>
}

// ── One clock for every moving character on the page ─────────────────────────

const frameListeners = new Set<() => void>()
let frameHandle = 0
function tick() {
  frameListeners.forEach((listener) => listener())
  frameHandle = frameListeners.size > 0 ? requestAnimationFrame(tick) : 0
}
function subscribeFrame(listener: () => void) {
  frameListeners.add(listener)
  if (!frameHandle) frameHandle = requestAnimationFrame(tick)
  return () => {
    frameListeners.delete(listener)
    if (frameListeners.size === 0 && frameHandle) {
      cancelAnimationFrame(frameHandle)
      frameHandle = 0
    }
  }
}

// ── Geometry: everything a pose changes, as attribute values ─────────────────

const clamp = (value: number, low: number, high: number) => Math.min(Math.max(value, low), high)
const n = (value: number) => String(Math.round(value * 1000) / 1000)

export type FigureGeometry = {
  /** Squash, lean, then move: everything that belongs to the head. */
  head: string
  /** What rises with the ears. */
  lift: string
  earLeft: string
  earRight: string
  eye: string
  eyeOpacity: string
  lidOpacity: string
  pupil: string
  mouth: string
  mouthFill: string
  cheekOpacity: string
  filter: string
}

export function figureGeometry(pose: SeluPose, look: Pick<ResolvedLook, 'body' | 'ears'>, catalogue = seluCatalogue): FigureGeometry {
  const { face, tiltPivot, squashPivot } = catalogue
  const scale = Math.max(0.01, pose.scale)
  const head = `translate(${n(pose.body_dx)} ${n(pose.body_dy)}) rotate(${n(pose.tilt)} ${tiltPivot.x} ${tiltPivot.y}) translate(${squashPivot.x} ${squashPivot.y}) scale(${n(scale * (1 + pose.squash))} ${n(scale * (1 - pose.squash))}) translate(${-squashPivot.x} ${-squashPivot.y})`
  const ear = (right: boolean) => {
    const at = look.body.anchors[right ? 'ear_right' : 'ear_left']
    const { pivot } = look.ears
    return `translate(${n(at.x)} ${n(at.y - pose.ear_lift)}) scale(${right ? -1 : 1} 1) rotate(${n(pose.ear_tilt)} ${pivot.x} ${pivot.y})`
  }
  const open = clamp(pose.eye_open, 0, 1.25)
  const shown = face.eye.lidBelow > 0 ? Math.min(1, open / face.eye.lidBelow) : 1
  const smile = look.body.anchors.smile
  const mouthOpen = clamp(pose.smile_open, 0, 1)
  const curve = smile.y + face.smile.depth * pose.smile_curve
  const left = `${n(smile.x - face.smile.halfWidth)} ${n(smile.y)}`
  const right = `${n(smile.x + face.smile.halfWidth)} ${n(smile.y)}`
  const isOpen = mouthOpen > 0.01
  const mouth = `M${left} Q${n(smile.x)} ${n(curve + face.smile.openDown * mouthOpen)} ${right}${isOpen ? ` Q${n(smile.x)} ${n(curve - face.smile.openUp * mouthOpen)} ${left} Z` : ''}`
  return {
    head,
    lift: `translate(0 ${n(-pose.ear_lift)})`,
    earLeft: ear(false),
    earRight: ear(true),
    eye: `scale(1 ${n(Math.max(open, 0.02))})`,
    eyeOpacity: n(shown),
    lidOpacity: n(1 - shown),
    pupil: `translate(${n(clamp(pose.eye_dx, -face.eye.maxDx, face.eye.maxDx))} ${n(clamp(pose.eye_dy, -face.eye.maxDy, face.eye.maxDy))})`,
    mouth,
    mouthFill: isOpen ? face.ink : 'none',
    cheekOpacity: n(clamp(face.blushOpacity * pose.cheek, 0, 1)),
    filter: Math.abs(pose.saturation - 1) < 0.001 ? 'none' : `saturate(${n(Math.max(0, pose.saturation))})`,
  }
}

/** Writes a frame straight to the elements, without a render. */
function applyGeometry(svg: SVGSVGElement, geometry: FigureGeometry) {
  // The outgoing layer of a cross-fade is never in a moving character, so every marked element belongs to the one figure.
  for (const element of svg.querySelectorAll<SVGElement>('[data-k]')) {
    switch (element.dataset.k) {
      case 'page': element.style.filter = geometry.filter; break
      case 'head': element.setAttribute('transform', geometry.head); break
      case 'lift': element.setAttribute('transform', geometry.lift); break
      case 'ear-left': element.setAttribute('transform', geometry.earLeft); break
      case 'ear-right': element.setAttribute('transform', geometry.earRight); break
      case 'eye': element.setAttribute('transform', geometry.eye); element.setAttribute('opacity', geometry.eyeOpacity); break
      case 'lid': element.setAttribute('opacity', geometry.lidOpacity); break
      case 'pupil': element.setAttribute('transform', geometry.pupil); break
      case 'mouth': element.setAttribute('d', geometry.mouth); element.setAttribute('fill', geometry.mouthFill); break
      case 'cheek': element.setAttribute('opacity', geometry.cheekOpacity); break
    }
  }
}

// ── One drawn frame: a look in a pose ────────────────────────────────────────

/** Drawing order, as in the file: the rim, accessories at the back, both
 *  ears, the body, cheeks, eyes, mouth, accessories in front. Knows the face;
 *  everything else comes from the catalogue. */
function Figure({ look, pose, id }: { look: ResolvedLook; pose: SeluPose; id: string }) {
  const { face, fill, viewbox, rim } = seluCatalogue
  const geometry = figureGeometry(pose, look)
  const gradient = `url(#${id}-fill)`
  // The body's gradient is laid out in the figure's own coordinates. A shape
  // that is moved or scaled into place takes the gradient through the inverse
  // of that, so it is painted with the colours the body has where it lies.
  const moved: { key: string; inverse: string }[] = []
  const bodyPaint = (inverse: string | null) => {
    if (!inverse) return gradient
    let index = moved.findIndex((each) => each.inverse === inverse)
    if (index < 0) index = moved.push({ key: `${id}-fill-${moved.length}`, inverse }) - 1
    return `url(#${moved[index].key})`
  }
  const paint = (value: Paint | null, inverse: string | null = null): string | undefined => {
    if (!value) return undefined
    if (value === 'ink') return face.ink
    if (value === 'white') return face.white
    if (value === 'blush') return look.blush ?? face.blush
    if (value === 'body') return bodyPaint(inverse)
    return value
  }
  const sideLeft = anchorPoint(look, 'side_left')
  const sideRight = anchorPoint(look, 'side_right')
  const middle = sideLeft && sideRight && sideRight.x > sideLeft.x ? { x: (sideLeft.x + sideRight.x) / 2, y: (sideLeft.y + sideRight.y) / 2, half: (sideRight.x - sideLeft.x) / 2 } : null

  // `asRim`: not the shape itself but the pale edge behind it.
  const shapeElement = (shape: AccessoryShape, key: number, asRim = false) => {
    const edge = asRim && rim ? Math.round(((shape.stroke ? shape.strokeWidth : 0) + 2 * rim.width) * 1000) / 1000 : shape.strokeWidth
    const painted = (inverse: string) => asRim && rim
      ? { fill: 'none', stroke: rim.color }
      : {
        fill: paint(shape.fill, inverse) ?? 'none',
        fillOpacity: shape.fill && shape.fillOpacity !== 1 ? shape.fillOpacity : undefined,
        stroke: paint(shape.stroke, inverse),
      }
    const round = { strokeLinecap: 'round' as const, strokeLinejoin: 'round' as const }
    // A shape that fits the outline is the body's own outline, grown a
    // little, whatever body wears it: above its sides, or the whole of it.
    if (shape.fit) {
      if (!middle) return null
      const grown = 1 + shape.grow / middle.half
      const around = (factor: number) => `translate(${middle.x} ${middle.y}) scale(${n(factor)}) translate(${-middle.x} ${-middle.y})`
      const outline = <path key={key} d={look.body.d} transform={around(grown)} {...painted(around(1 / grown))} {...round} strokeWidth={n(edge / grown)} />
      return shape.fit === 'outline' ? <g key={key} clipPath={`url(#${id}-above)`}>{outline}</g> : outline
    }
    // A shape whose anchor this body does not have is left out.
    const at = anchorPoint(look, shape.anchor)
    if (!at) return null
    const path = <path key={key} d={shape.d} transform={`translate(${at.x} ${at.y})`} {...painted(`translate(${-at.x} ${-at.y})`)} {...round} strokeWidth={edge} />
    return shape.clip ? <g key={key} clipPath={`url(#${id}-body)`}>{path}</g> : path
  }
  // What every accessory has on one layer, in the order the look resolved
  // them to. On the skin they are inside the head already.
  const layer = (name: AccessoryLayer | 'rim') => look.accessories.map((part: AccessoryPart) => {
    const drawn = part.shapes.filter((shape) => name === 'rim' ? isRimmed(shape) : shape.layer === name)
    if (drawn.length === 0) return null
    const shapes = name === 'rim'
      ? <g className="selu-rim" data-rim-of={part.id}>{drawn.map((shape, key) => shapeElement(shape, key, true))}</g>
      : <g className="selu-accessory" data-slot={part.slot} data-part={part.id} data-layer={name}>{drawn.map((shape, key) => shapeElement(shape, key))}</g>
    const lifted = part.follows === 'ears' ? <g data-k="lift" transform={geometry.lift}>{shapes}</g> : shapes
    if (name === 'skin') return <g key={part.id}>{lifted}</g>
    if (part.follows === 'none') return <g key={part.id}>{shapes}</g>
    return <g key={part.id} data-k="head" transform={geometry.head}>{lifted}</g>
  })
  // Made before the definitions are written, so every moved gradient is known by then.
  const rims = rim ? layer('rim') : []
  const back = layer('back')
  const skin = layer('skin')
  const front = layer('front')
  const usesBodyClip = look.accessories.some((part) => part.shapes.some((shape) => shape.clip))
  const usesOutline = middle && look.accessories.some((part) => part.shapes.some((shape) => shape.fit === 'outline'))
  const inner = look.ears.inner

  return <g data-k="page" style={{ filter: geometry.filter }}>
    <defs>
      <linearGradient id={`${id}-fill`} x1={fill.gradientFrom.x} y1={fill.gradientFrom.y} x2={fill.gradientTo.x} y2={fill.gradientTo.y} gradientUnits="userSpaceOnUse">
        <stop stopColor={look.from} />
        <stop offset="1" stopColor={look.to} />
      </linearGradient>
      {moved.map(({ key, inverse }) => <linearGradient key={key} id={key} x1={fill.gradientFrom.x} y1={fill.gradientFrom.y} x2={fill.gradientTo.x} y2={fill.gradientTo.y} gradientUnits="userSpaceOnUse" gradientTransform={inverse}>
        <stop stopColor={look.from} />
        <stop offset="1" stopColor={look.to} />
      </linearGradient>)}
      {/* Ears and body are one layer, so they cast a single shadow. */}
      <filter id={`${id}-shadow`} x={-viewbox} y={-viewbox} width={viewbox * 3} height={viewbox * 3} filterUnits="userSpaceOnUse">
        <feDropShadow dx="0" dy={fill.shadowDy} stdDeviation={fill.shadowRadius / 2} floodColor={look.shadow} floodOpacity={fill.shadowOpacity} />
      </filter>
      <clipPath id={`${id}-eye`}><ellipse rx={face.eye.rx} ry={face.eye.ry} /></clipPath>
      {usesBodyClip && <clipPath id={`${id}-body`}><path d={look.body.d} /></clipPath>}
      {usesOutline && <clipPath id={`${id}-above`}><rect x={-viewbox} y={-viewbox} width={viewbox * 3} height={viewbox + middle.y} /></clipPath>}
    </defs>
    {/* One layer, so rims that overlap are not brighter where they do. */}
    {rim && rims.some(Boolean) && <g className="selu-rims" opacity={rim.opacity}>{rims}</g>}
    {back}
    <g data-k="head" transform={geometry.head}>
      <g filter={`url(#${id}-shadow)`}>
        {look.ears.d && <>
          <path data-k="ear-left" className="selu-ear" d={look.ears.d} transform={geometry.earLeft} fill={gradient} />
          <path data-k="ear-right" className="selu-ear" d={look.ears.d} transform={geometry.earRight} fill={gradient} />
        </>}
        {inner && <>
          <path data-k="ear-left" className="selu-ear-inner" d={inner.d} transform={geometry.earLeft} fill={paint(inner.fill)} fillOpacity={inner.fillOpacity} />
          <path data-k="ear-right" className="selu-ear-inner" d={inner.d} transform={geometry.earRight} fill={paint(inner.fill)} fillOpacity={inner.fillOpacity} />
        </>}
        <path className="selu-body" d={look.body.d} fill={gradient} />
      </g>
      {skin}
      {look.blush && (['cheek_left', 'cheek_right'] as const).map((name) => {
        const at = look.body.anchors[name]
        return <ellipse key={name} data-k="cheek" className="selu-cheek" cx={at.x} cy={at.y} rx={face.cheek.rx} ry={face.cheek.ry} fill={look.blush!} opacity={geometry.cheekOpacity} />
      })}
      {(['eye_left', 'eye_right'] as const).map((name) => {
        const at = look.body.anchors[name]
        const lid = face.eye
        return <g key={name} transform={`translate(${at.x} ${at.y})`}>
          <g data-k="eye" className="selu-eye" transform={geometry.eye} opacity={geometry.eyeOpacity}>
            <ellipse rx={lid.rx} ry={lid.ry} fill={face.white} />
            <g clipPath={`url(#${id}-eye)`}>
              <g data-k="pupil" transform={geometry.pupil}>
                <circle r={lid.pupilR} fill={face.ink} />
                <circle cx={lid.highlightDx} cy={lid.highlightDy} r={lid.highlightR} fill={face.white} />
              </g>
            </g>
          </g>
          <path data-k="lid" className="selu-lid" d={`M${-lid.lidHalfWidth} 0 Q0 ${lid.lidDepth} ${lid.lidHalfWidth} 0`} fill="none" stroke={face.ink} strokeWidth={lid.lidStroke} strokeLinecap="round" opacity={geometry.lidOpacity} />
        </g>
      })}
      <path data-k="mouth" className="selu-smile" d={geometry.mouth} fill={geometry.mouthFill} stroke={face.ink} strokeWidth={face.smile.stroke} strokeLinecap="round" strokeLinejoin="round" />
    </g>
    {front}
  </g>
}
