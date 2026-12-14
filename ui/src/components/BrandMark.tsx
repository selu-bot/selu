import { SeluCharacter } from './SeluCharacter'
import type { SeluState } from './seluCharacterModel'
import { useSeluIdentity } from './SeluIdentity'

type BrandMarkProps = {
  compact?: boolean
  animated?: boolean
  /** The stored look of this person's Selu. Left out, the look of the Selu around it is shown — the brand look when there is none. */
  look?: unknown
  state?: SeluState
}

// The lockup around the character. The lockup carries the name for screen
// readers, so the character inside it stays silent.
export function BrandMark({ compact = false, animated = false, look, state = 'resting' }: BrandMarkProps) {
  const identity = useSeluIdentity()
  return <span className={`brand-lockup${compact ? ' is-compact' : ''}`} aria-label="selu">
    <SeluCharacter className="brand-face" look={look ?? identity.look} state={state} animated={animated} decorative />
    {!compact && <span className="brand-word">selu<span>.</span></span>}
  </span>
}
