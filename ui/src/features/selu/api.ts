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
export type TaskLength = 'short' | 'normal' | 'long'
export type ChatCards = 'full' | 'line' | 'today'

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
  quiet_start_local: string
  quiet_end_local: string
  day_start_local: string | null
  briefing_mode: BriefingMode
  private_mode: boolean
  /** How long it keeps at one thing it was asked for. */
  task_length: TaskLength
  /** Near the end of that, it is given a little more when it is still finding new things. */
  task_extend: boolean
  /** It stops early and says so when the same thing keeps going wrong. */
  task_stop_when_stuck: boolean
  /** What becomes of cards that came by themselves in the Selu chat: shown whole, folded into one line, or only on Today. A Selu from before does not say; that reads as `line`. */
  chat_cards?: ChatCards
}

/** A partial change: what is absent stays, `null` clears what may be empty. */
export type PersonaChange = Partial<Persona>

export const PERSONA_KEY = ['selu'] as const
export const MAIN_CONVERSATION_KEY = ['conversation', 'main'] as const

export const seluApi = {
  persona: () => apiRequest<Persona>('/api/v1/selu'),
  changePersona: (changes: PersonaChange) => apiRequest<Persona>('/api/v1/selu', {
    method: 'PATCH', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(changes),
  }),
  /** The Selu chat's thread. The server makes it on first use and answers in
   *  the shape of `GET /conversations/{id}`; only the conversation is used
   *  here, the messages are read and followed like any other conversation's. */
  mainConversation: async () => (await apiRequest<{ conversation: Conversation }>('/api/v1/conversations/main')).conversation,
}
