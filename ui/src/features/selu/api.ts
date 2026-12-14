// Everything the web asks the server about the Selu itself: the persona
// (`/api/v1/selu`) and the one continuous conversation
// (`/api/v1/conversations/main`). Kept in one place so the contract is easy to
// check against the server.
import { apiRequest, type Conversation } from '../../api'
import type { SeluLook } from '../../components/seluCharacterModel'

export type Level = 0 | 1 | 2 | 3
export type Formality = 'du' | 'sie'
export type Proactivity = 'quiet' | 'balanced' | 'eager'
export type Independence = 'careful' | 'balanced' | 'trusted'
export type BriefingMode = 'always' | 'when_useful' | 'never'
export type ReachOption = { pipe_id: string; name: string; transport: string }

export type Persona = {
  /** What the person calls their Selu. */
  name: string
  /** What the Selu calls the person. */
  user_nickname: string | null
  /** `look_json`: stored by the server without being interpreted. */
  look: SeluLook
  /** Resolved on the phone; the web leaves it alone. */
  voice: Record<string, unknown>
  warmth: Level
  humour: Level
  brevity: Level
  formality: Formality
  custom_instructions: string | null
  proactivity: Proactivity
  independence: Independence
  reach_pipe_id: string | null
  quiet_start_local: string
  quiet_end_local: string
  day_start_local: string | null
  briefing_mode: BriefingMode
  private_mode: boolean
  /** The person's own messaging channels that could be chosen for "also reach me on". Read-only. */
  reach_options: ReachOption[]
}

/** A partial change: what is absent stays, `null` clears what may be empty. */
export type PersonaChange = Partial<Omit<Persona, 'reach_options'>>

export const PERSONA_KEY = ['selu'] as const
export const MAIN_CONVERSATION_KEY = ['conversation', 'main'] as const

export const seluApi = {
  persona: () => apiRequest<Persona>('/api/v1/selu'),
  changePersona: (changes: PersonaChange) => apiRequest<Persona>('/api/v1/selu', {
    method: 'PATCH', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(changes),
  }),
  /** The Selu chat's thread, as an ordinary conversation. Created on first use. */
  mainConversation: async () => {
    // Either the conversation itself or `{ conversation }`, as the phone app accepts too.
    const answer = await apiRequest<Conversation | { conversation: Conversation }>('/api/v1/conversations/main')
    return 'conversation' in answer ? answer.conversation : answer
  },
}
