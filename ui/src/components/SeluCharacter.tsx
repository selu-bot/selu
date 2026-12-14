import { useEffect, useId, useMemo, useState, type CSSProperties, type ReactNode } from 'react'
import { defineTranslations, useLanguage, type Language } from '../i18n'
import {
  anchorPoint, isSeluState, mixColors, resolveLook, seluCatalogue, smilePath, stateEntry,
  type AccessoryPart, type AccessoryShape, type ResolvedLook, type SeluPose, type SeluState,
} from './seluCharacterModel'

const stateMessages = defineTranslations(
  {
    resting: '{name} is here',
    thinking: '{name} is thinking',
    'has-something': '{name} has something for you',
    pleased: '{name} is pleased',
    sorry: '{name} is sorry, something went wrong',
    asleep: '{name} is asleep',
  },
  {
    resting: '{name} ist da',
    thinking: '{name} denkt nach',
    'has-something': '{name} hat etwas für dich',
    pleased: '{name} freut sich',
    sorry: '{name} tut es leid, etwas ist schiefgelaufen',
    asleep: '{name} schläft',
  },
)

/** The state in words, e.g. "Mira is thinking" / "Mira denkt nach". */
export function describeSeluState(state: SeluState, name: string | undefined, language: Language): string {
  const shownName = name?.trim() || seluCatalogue.defaults.name
  return stateMessages[language][state].replace('{name}', shownName)
}

export type SeluCharacterProps = {
  /** The stored look (`look_json`), as an object or as JSON text. Empty means the brand look. */
  look?: unknown
  state?: SeluState
  /** What this Selu is called. Read out together with the state. */
  name?: string
  /** Width and height in pixels. Left out, the size comes from CSS. */
  size?: number
  /** Read out the changes that matter (something is waiting, something went wrong). */
  announce?: boolean
  /** Idle movement (float, blink, breathing). State changes always move. */
  animated?: boolean
  /** Hide from screen readers, for places where a label nearby already says it. */
  decorative?: boolean
  className?: string
}

const CROSS_FADE_MS = 260

export function SeluCharacter({ look, state = 'resting', name, size, announce = true, animated = true, decorative = false, className }: SeluCharacterProps) {
  const language = useLanguage()
  const gradientId = `selu-face-${useId().replace(/[^a-zA-Z0-9_-]/g, '')}`
  const resolved = useMemo(() => resolveLook(look), [look])
  const requested: SeluState = isSeluState(state) ? state : 'resting'

  // A one-off state (pleased) plays once and then returns on its own.
  const requestedEntry = stateEntry(requested)
  const [finishedOneOff, setFinishedOneOff] = useState<SeluState | null>(null)
  if (finishedOneOff && finishedOneOff !== requested) setFinishedOneOff(null)
  const returnsTo = requestedEntry.returnsTo
  const shown: SeluState = finishedOneOff === requested && isSeluState(returnsTo) ? returnsTo : requested
  useEffect(() => {
    if (!requestedEntry.durationMs || !requestedEntry.returnsTo) return
    const timer = setTimeout(() => setFinishedOneOff(requested), requestedEntry.durationMs)
    return () => clearTimeout(timer)
  }, [requested, requestedEntry])

  // The outgoing pose is kept for a moment so a state change can cross-fade
  // where movement is switched off. What matters is announced once, on change.
  const [layers, setLayers] = useState<{ current: SeluState; leaving: SeluState | null; announced: SeluState | null }>({ current: shown, leaving: null, announced: null })
  if (layers.current !== shown) {
    setLayers({ current: shown, leaving: layers.current, announced: stateEntry(shown).announce ? shown : null })
  }
  useEffect(() => {
    if (!layers.leaving) return
    const timer = setTimeout(() => setLayers((value) => ({ ...value, leaving: null })), CROSS_FADE_MS)
    return () => clearTimeout(timer)
  }, [layers.leaving, layers.current])

  const isBrandColors = resolved.palette === seluCatalogue.defaults.palette
  const style = {
    ...poseVariables(stateEntry(shown).pose),
    '--selu-blush': seluCatalogue.face.blushOpacity,
    ...(isBrandColors ? {} : { '--selu-shadow': `${resolved.colors.to}33` }),
    ...(size ? { width: size, height: size } : {}),
  } as CSSProperties
  const label = describeSeluState(shown, name, language)
  const classes = ['selu-character', animated ? 'is-animated' : '', className ?? ''].filter(Boolean).join(' ')

  const svg = <svg
    className={classes}
    viewBox={`0 0 ${seluCatalogue.space} ${seluCatalogue.space}`}
    data-state={shown}
    style={style}
    {...(decorative ? { 'aria-hidden': true } : { role: 'img', 'aria-label': label })}
  >
    {layers.leaving && <CharacterLayer key={`leaving-${layers.leaving}`} look={resolved} state={layers.leaving} gradientId={`${gradientId}-out`} phase="leaving" />}
    <CharacterLayer key={`current-${shown}`} look={resolved} state={shown} gradientId={gradientId} phase={layers.leaving ? 'entering' : 'settled'} />
  </svg>

  if (decorative) return svg
  return <span className="selu-character-root">
    {svg}
    {announce && <span className="sr-only" role="status" aria-live="polite">{layers.announced ? describeSeluState(layers.announced, name, language) : ''}</span>}
  </span>
}

function poseVariables(pose: SeluPose): Record<string, number> {
  return {
    '--selu-eye-x': pose.eyeX,
    '--selu-eye-y': pose.eyeY,
    '--selu-eye-open': pose.eyeOpen,
    '--selu-smile-curve': pose.smileCurve,
    '--selu-smile-width': pose.smileWidth,
    '--selu-smile-open': pose.smileOpen,
    '--selu-ear-tilt': pose.earTilt,
    '--selu-body-x': pose.bodyX,
    '--selu-body-y': pose.bodyY,
    '--selu-tilt': pose.tilt,
    '--selu-squash': pose.squash,
    '--selu-cheek': pose.cheek,
    '--selu-muted': pose.muted,
  }
}

type LayerProps = { look: ResolvedLook; state: SeluState; gradientId: string; phase: 'settled' | 'entering' | 'leaving' }

function CharacterLayer({ look, state, gradientId, phase }: LayerProps) {
  const { pose } = stateEntry(state)
  const { gradient, pivot, mutedTowards } = seluCatalogue
  const fill = `url(#${gradientId})`
  const from = mixColors(look.colors.from, mutedTowards, pose.muted)
  const to = mixColors(look.colors.to, mutedTowards, pose.muted)
  const { earLeft, earRight } = look.body.anchors
  const earAccessories = look.accessories.filter((part) => part.follows === 'ears')
  const shapesAt = (at: 'earLeft' | 'earRight') => earAccessories.flatMap((part) => part.shapes.filter((shape) => shape.at === at).map((shape, index) => <AccessoryPath key={`${part.id}-${index}`} shape={shape} />))

  return <g className={`selu-layer is-${phase}`} style={phase === 'leaving' ? poseVariables(pose) as CSSProperties : undefined}>
    <defs>
      <linearGradient id={gradientId} x1={gradient.x1} y1={gradient.y1} x2={gradient.x2} y2={gradient.y2} gradientUnits="userSpaceOnUse">
        <stop style={{ stopColor: from }} />
        <stop offset="1" style={{ stopColor: to }} />
      </linearGradient>
    </defs>
    <Pivot at={pivot}>
      <g className="selu-move">
        <g className="selu-squash">
          <g transform={`translate(${-pivot.x} ${-pivot.y})`}>
            {look.ears.path && <>
              <Ear at={earLeft} pivot={look.ears.pivot} side="left"><path d={look.ears.path} fill={fill} /></Ear>
              <Ear at={earRight} pivot={look.ears.pivot} side="right" mirrored><path d={look.ears.path} fill={fill} /></Ear>
            </>}
            <path className="selu-body" d={look.body.path} fill={fill} />
            <Face at={look.body.anchors.face} pose={pose} />
            {look.accessories.map((part) => <Accessory key={part.id} part={part} look={look} />)}
            {earAccessories.length > 0 && <>
              <Ear at={earLeft} pivot={look.ears.pivot} side="left">{shapesAt('earLeft')}</Ear>
              <Ear at={earRight} pivot={look.ears.pivot} side="right">{shapesAt('earRight')}</Ear>
            </>}
          </g>
        </g>
      </g>
    </Pivot>
  </g>
}

function Pivot({ at, children }: { at: { x: number; y: number }; children: ReactNode }) {
  return <g transform={`translate(${at.x} ${at.y})`}>{children}</g>
}

/** An ear, or what is worn on it. It turns around the point where the ear
 *  meets the head; the right side mirrors the left. */
function Ear({ at, pivot, side, mirrored = false, children }: { at: { x: number; y: number }; pivot: { x: number; y: number }; side: 'left' | 'right'; mirrored?: boolean; children: ReactNode }) {
  const pivotX = side === 'right' && !mirrored ? -pivot.x : pivot.x
  const turnsLikeLeft = side === 'left' || mirrored
  return <g transform={`translate(${at.x} ${at.y})${mirrored ? ' scale(-1 1)' : ''}`}>
    <g transform={`translate(${pivotX} ${pivot.y})`}>
      <g className={`selu-ear${turnsLikeLeft ? '' : ' is-right'}`}>
        <g transform={`translate(${-pivotX} ${-pivot.y})`}>{children}</g>
      </g>
    </g>
  </g>
}

/** Eyes, blush and smile. Always the brand's; a look cannot change them. */
function Face({ at, pose }: { at: { x: number; y: number }; pose: SeluPose }) {
  const { ink, white, blush, eye, cheek, smile } = seluCatalogue.face
  const line = smilePath(pose)
  const mouth = smilePath(pose, true)
  return <g className="selu-face" transform={`translate(${at.x} ${at.y})`}>
    {[-1, 1].map((side) => <g key={side} transform={`translate(${side * eye.gap / 2} 0)`}>
      <g className="selu-eye">
        <g className="selu-blink">
          <ellipse rx={eye.rx} ry={eye.ry} fill={white} />
          <g className="selu-pupil">
            <g className="selu-glance">
              <circle r={eye.pupil} fill={ink} />
              <circle cx={eye.highlightOffset.x} cy={eye.highlightOffset.y} r={eye.highlight} fill={white} />
            </g>
          </g>
        </g>
      </g>
      <path className="selu-lid" d="M-3.8 0.4Q0 3 3.8 0.4" fill="none" stroke={ink} strokeWidth="1.6" strokeLinecap="round" />
    </g>)}
    {[-1, 1].map((side) => <ellipse key={side} className="selu-cheek" cx={side * cheek.gap / 2} cy={cheek.dy} rx={cheek.rx} ry={cheek.ry} fill={blush} />)}
    <path className="selu-mouth" d={mouth} fill={ink} style={{ d: `path("${mouth}")` } as CSSProperties} />
    <path className="selu-smile" d={line} fill="none" stroke={ink} strokeWidth={smile.stroke} strokeLinecap="round" style={{ d: `path("${line}")` } as CSSProperties} />
  </g>
}

function Accessory({ part, look }: { part: AccessoryPart; look: ResolvedLook }) {
  const shapes = part.shapes.filter((shape) => !(part.follows === 'ears' && (shape.at === 'earLeft' || shape.at === 'earRight')))
  if (shapes.length === 0) return null
  const { sideLeft, sideRight } = look.body.anchors
  return <g className="selu-accessory" data-slot={part.slot} data-part={part.id}>
    {shapes.map((shape, index) => {
      const point = anchorPoint(look, shape.at)
      const stretch = shape.fit === 'sides' ? ` scale(${Math.round((sideRight.x - sideLeft.x) / 47 * 1000) / 1000} 1)` : ''
      return <g key={index} transform={`translate(${point.x} ${point.y})${stretch}`}><AccessoryPath shape={shape} /></g>
    })}
  </g>
}

function AccessoryPath({ shape }: { shape: AccessoryShape }) {
  return <path d={shape.d} fill={shape.fill} stroke={shape.stroke} strokeWidth={shape.strokeWidth} strokeLinecap="round" strokeLinejoin="round" />
}
