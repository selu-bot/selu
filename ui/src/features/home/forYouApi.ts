import type { QueryClient } from '@tanstack/react-query'
import { apiRequest, appPath, type Run } from '../../api'
import type { SeluLook } from '../../components/seluCharacterModel'

export type CardStatus = 'pending' | 'delivered' | 'seen' | 'opened' | 'acted' | 'dismissed' | 'snoozed' | 'expired'

export type Card = {
  id: string
  kind: string
  title: string
  body_md: string
  why: string
  importance: number
  urgency: string
  decision: string
  status: CardStatus
  /** Up to three buttons. `tool`: the Selu does what the label says. `reply`: the person answers in the Selu chat. A card of kind `approval` has exactly a yes (`approve`) and a no (`deny`). */
  actions: CardAction[]
  created_at: string
  delivered_at: string | null
  seen_at: string | null
  /** What the person said about it, if anything. */
  feedback?: CardFeedback | null
  /** When a card that was put away comes back. */
  snoozed_until?: string | null
  /** Set when the Selu put the card away itself because what it needed was dealt with; absent or null for every other card. */
  put_away_because?: 'carried_out' | 'not_needed' | 'dealt_with_elsewhere' | null
}

/** `approve` / `deny`: the two answers of a card that asks for the person's okay. */
/** `connect`: the button opens the steps that link a skill again; `skill_id` says which. */
export type CardAction = { id: string; kind: 'tool' | 'reply' | 'approve' | 'deny' | 'connect'; label: string; skill_id?: string }
export type CardFeedback = 'useful' | 'not_useful' | 'less_like_this' | 'more_like_this'
export type CardList = { cards: Card[]; event_cursor: number }
/** What using one of a card's buttons led to. `run` is set when the Selu carries it out in its chat. */
export type ActionDone = { card: Card; conversation_id: string; run: Run | null }

export type ActivityKind = 'looked' | 'stayed_quiet' | 'told' | 'held' | 'did' | 'asked' | 'undone' | 'failed'
/** One line of what the Selu did. `kind` may be one this version does not know yet. */
export type ActivityEntry = {
  id: string
  kind: ActivityKind | (string & {})
  summary: string
  why: string | null
  run_id: string | null
  card_id: string | null
  command_id?: string | null
  approval_id?: string | null
  /** What the entry says was done can be taken back. False once that was asked for. */
  /** What it said in detail is no longer kept: `summary` only says what kind of thing happened. */
  text_removed?: boolean
  can_undo?: boolean
  /** `underway`: taking it back was asked for and waits for the phone that has to do it. */
  undo?: 'underway' | (string & {}) | null
  /** When it was taken back. */
  undone_at?: string | null
  created_at: string
}

/** `GET /api/v1/home`: what the Selu has for its person right now. */
export type Home = {
  selu: { name: string; look: SeluLook; state: 'quiet' | 'has_news' | 'needs_you'; status_line: string }
  cards: Card[]
  today: {
    date: string
    timezone: string
    events: { id: string; title: string; starts_at: string | null; ends_at: string | null; all_day: boolean; source: string }[]
    reminders: { id: string; title: string; due_at: string; repeats: boolean }[]
  }
  activity: ActivityEntry[]
  event_cursor: number
}

export type InboundDoor = {
  id: string
  name: string
  paused: boolean
  last_used_at: string | null
  created_at: string
}

export type CreatedDoor = { source: InboundDoor; token: string; url: string }

const json = (method: string, body?: unknown): RequestInit => ({
  method,
  headers: body === undefined ? undefined : { 'Content-Type': 'application/json' },
  body: body === undefined ? undefined : JSON.stringify(body),
})

export const forYouApi = {
  home: () => apiRequest<Home>('/api/v1/home'),
  /** Every recent card, open or not: the Selu chat draws them where they arrived. */
  allCards: () => apiRequest<CardList>('/api/v1/cards?status=all'),
  setCardState: (id: string, state: 'seen' | 'opened' | 'dismissed') =>
    apiRequest<Card>(`/api/v1/cards/${encodeURIComponent(id)}/state`, json('POST', { state })),
  /** Put a card away; it comes back by itself at `until`. */
  snoozeCard: (id: string, until: Date) =>
    apiRequest<Card>(`/api/v1/cards/${encodeURIComponent(id)}/state`, json('POST', { state: 'snoozed', until: until.toISOString() })),
  giveFeedback: (id: string, feedback: CardFeedback) =>
    apiRequest<Card>(`/api/v1/cards/${encodeURIComponent(id)}/feedback`, json('POST', { feedback })),
  /** `drafts`: with a yes, the person's own wording for questions on the card that have a draft, by the question's id. */
  performAction: (id: string, actionId: string, drafts?: Record<string, string>) =>
    apiRequest<ActionDone>(`/api/v1/cards/${encodeURIComponent(id)}/actions/${encodeURIComponent(actionId)}`, json('POST', { via: 'web', ...(drafts && Object.keys(drafts).length ? { drafts } : {}) })),
  /** Remove a card for good: from every list, from the Selu chat, and what was stored to notify about it. */
  removeCard: (id: string) => apiRequest<void>(`/api/v1/cards/${encodeURIComponent(id)}`, { method: 'DELETE' }),
  doors: () => apiRequest<{ sources: InboundDoor[] }>('/api/v1/sources'),
  createDoor: (name: string) => apiRequest<CreatedDoor>('/api/v1/sources', json('POST', { name, mode: 'inbound' })),
  removeDoor: (id: string) => apiRequest<void>(`/api/v1/sources/${encodeURIComponent(id)}`, { method: 'DELETE' }),
}

const CARD_EVENTS = ['card.created', 'card.updated']
/** A card is gone for good — deleted, older than what is kept, or its skill went. */
export const CARD_REMOVED_EVENT = 'card.removed'
/** The Selu did something, or something it did reads differently now. */
export const ACTIVITY_EVENTS = ['activity.created', 'activity.updated']
/** An entry of what the Selu did was deleted. */
export const ACTIVITY_REMOVED_EVENT = 'activity.removed'
/** Something started or stopped waiting for a yes or no — here or on the phone. */
const APPROVAL_EVENTS = ['approval.requested', 'approval.decided']

/**
 * Listen for cards on the events stream, starting after the cursor the cards
 * list was read at, so nothing is missed between the list and the stream.
 */
export function openCardEvents(after: number, onCard: (card: Card) => void, onGap: () => void, onApprovalChanged?: () => void, onActivity?: () => void, onRemoved?: (cardId: string) => void): EventSource {
  const source = new EventSource(appPath(`/api/v1/events?after=${after}`), { withCredentials: true })
  source.onerror = () => onGap()
  for (const type of CARD_EVENTS) {
    source.addEventListener(type, (raw) => {
      const card = cardFromEvent((raw as MessageEvent).data)
      if (card) onCard(card)
    })
  }
  if (onApprovalChanged) for (const type of APPROVAL_EVENTS) source.addEventListener(type, () => onApprovalChanged())
  if (onActivity) for (const type of [...ACTIVITY_EVENTS, ACTIVITY_REMOVED_EVENT]) source.addEventListener(type, () => onActivity())
  if (onRemoved) source.addEventListener(CARD_REMOVED_EVENT, (raw) => {
    const cardId = removedIdFromEvent((raw as MessageEvent).data, 'card_id')
    if (cardId) onRemoved(cardId)
  })
  return source
}

/** Which card or entry an event says is gone. */
export function removedIdFromEvent(data: unknown, key: 'card_id' | 'entry_id'): string | null {
  try {
    const event = (typeof data === 'string' ? JSON.parse(data) : data) as { payload?: Record<string, unknown> } | null
    const id = event?.payload?.[key]
    return typeof id === 'string' && id !== '' ? id : null
  } catch {
    return null
  }
}

export function cardFromEvent(data: unknown): Card | null {
  try {
    const event = (typeof data === 'string' ? JSON.parse(data) : data) as { payload?: { card?: Card } } | null
    const card = event?.payload?.card
    return card && typeof card.id === 'string' && typeof card.title === 'string' ? card : null
  } catch {
    return null
  }
}

const OPEN: CardStatus[] = ['pending', 'delivered', 'seen', 'opened']

export function isOpenCard(card: Card) {
  return OPEN.includes(card.status)
}

/** A card that asks for the person's okay: it has a yes and a no, and nothing else. */
export const isApprovalCard = (card: Card) => card.kind === 'approval'
/** A card that waits for an answer comes first: what needs an okay, then a question. */
const answerRank = (card: Card) => card.kind === 'approval' ? 2 : card.kind === 'question' ? 1 : 0
const newestFirst = (left: Card, right: Card) => right.created_at.localeCompare(left.created_at)

/**
 * Put a card that arrived on the stream into the open list: add, update or
 * drop it. The order is the server's: what needs an answer, then the newest.
 */
export function applyCard(cards: Card[], card: Card): Card[] {
  const others = cards.filter((item) => item.id !== card.id)
  if (!isOpenCard(card)) return others
  return inOrder([...others, card])
}

/** Open cards in the order they are shown: what needs an okay, then questions, then the newest. */
export function inOrder(cards: Card[]): Card[] {
  return [...cards].sort((left, right) => answerRank(right) - answerRank(left) || newestFirst(left, right))
}

/** The card that has waited longest for the person's okay: the one kept above the composer in the Selu chat. */
export function oldestWaitingApproval(cards: Card[]): Card | null {
  return cards.filter((card) => isApprovalCard(card) && isOpenCard(card)).sort((left, right) => left.created_at.localeCompare(right.created_at))[0] ?? null
}

/** The buttons a card really offers: well-formed ones, three at most. */
export function cardActions(card: Card): CardAction[] {
  if (!Array.isArray(card.actions)) return []
  const wellFormed = card.actions.filter((action): action is CardAction => Boolean(action)
    && typeof action.id === 'string' && typeof action.label === 'string' && action.label.trim() !== '')
  // A card that asks has its yes and its no; the yes leads.
  if (isApprovalCard(card)) {
    return wellFormed.filter((action) => action.kind === 'approve' || action.kind === 'deny')
      .sort((left, right) => Number(right.kind === 'approve') - Number(left.kind === 'approve')).slice(0, 2)
  }
  return wellFormed.filter((action) => action.kind === 'tool' || action.kind === 'reply' || (action.kind === 'connect' && typeof action.skill_id === 'string')).slice(0, 3)
}

export const HOME_KEY = ['home'] as const
export const ALL_CARDS_KEY = ['cards', 'all'] as const
export const WAITING_APPROVALS_KEY = ['approvals', 'pending'] as const

/** Read again what waits for a yes or no, wherever it is shown: on a card, in a conversation, under "For you". */
export function readApprovalsAgain(cache: QueryClient) {
  void cache.invalidateQueries({ queryKey: ['approvals'] })
  void cache.invalidateQueries({ queryKey: ['cards'] })
  void cache.invalidateQueries({ queryKey: HOME_KEY })
}

/**
 * Put a card into every list that is on screen: "For you" (open cards only)
 * and the Selu chat (all of them). The status line and the activity are the
 * server's words, so those are read again.
 */
/**
 * Take a card that is gone for good out of every list that is on screen, and
 * read again what rests on it: what waits for an answer, the Selu chat it
 * stood in, and the line about what the Selu did.
 */
export function dropCardEverywhere(cache: QueryClient, cardId: string) {
  cache.setQueryData<Home>(HOME_KEY, (old) => old ? { ...old, cards: old.cards.filter((card) => card.id !== cardId) } : old)
  cache.setQueryData<CardList>(ALL_CARDS_KEY, (old) => old ? { ...old, cards: old.cards.filter((card) => card.id !== cardId) } : old)
  void cache.invalidateQueries({ queryKey: HOME_KEY })
  void cache.invalidateQueries({ queryKey: ['approvals'] })
  void cache.invalidateQueries({ queryKey: ['conversation'] })
  void cache.invalidateQueries({ queryKey: ['activity'] })
}

export function showCardEverywhere(cache: QueryClient, card: Card, refreshHome = true) {
  cache.setQueryData<Home>(HOME_KEY, (old) => old ? { ...old, cards: applyCard(old.cards, card) } : old)
  cache.setQueryData<CardList>(ALL_CARDS_KEY, (old) => old ? {
    ...old,
    cards: [...old.cards.filter((item) => item.id !== card.id), card].sort(newestFirst),
  } : old)
  if (refreshHome) void cache.invalidateQueries({ queryKey: HOME_KEY })
}
