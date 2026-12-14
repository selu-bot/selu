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
  /** Up to three buttons. `tool`: the Selu does what the label says. `reply`: the person answers in the Selu chat. */
  actions: CardAction[]
  created_at: string
  delivered_at: string | null
  seen_at: string | null
  /** What the person said about it, if anything. */
  feedback?: CardFeedback | null
  /** When a card that was put away comes back. */
  snoozed_until?: string | null
}

export type CardAction = { id: string; kind: 'tool' | 'reply'; label: string }
export type CardFeedback = 'useful' | 'not_useful' | 'less_like_this' | 'more_like_this'
export type CardList = { cards: Card[]; event_cursor: number }
/** What using one of a card's buttons led to. `run` is set when the Selu carries it out in its chat. */
export type ActionDone = { card: Card; conversation_id: string; run: Run | null }

export type ActivityKind = 'looked' | 'stayed_quiet' | 'told' | 'held'
/** One line of what the Selu did. `kind` may be one this version does not know yet. */
export type ActivityEntry = {
  id: string
  kind: ActivityKind | (string & {})
  summary: string
  why: string | null
  run_id: string | null
  card_id: string | null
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
  performAction: (id: string, actionId: string) =>
    apiRequest<ActionDone>(`/api/v1/cards/${encodeURIComponent(id)}/actions/${encodeURIComponent(actionId)}`, { method: 'POST' }),
  doors: () => apiRequest<{ sources: InboundDoor[] }>('/api/v1/sources'),
  createDoor: (name: string) => apiRequest<CreatedDoor>('/api/v1/sources', json('POST', { name, mode: 'inbound' })),
  removeDoor: (id: string) => apiRequest<void>(`/api/v1/sources/${encodeURIComponent(id)}`, { method: 'DELETE' }),
}

const CARD_EVENTS = ['card.created', 'card.updated']

/**
 * Listen for cards on the events stream, starting after the cursor the cards
 * list was read at, so nothing is missed between the list and the stream.
 */
export function openCardEvents(after: number, onCard: (card: Card) => void, onGap: () => void): EventSource {
  const source = new EventSource(appPath(`/api/v1/events?after=${after}`), { withCredentials: true })
  source.onerror = () => onGap()
  for (const type of CARD_EVENTS) {
    source.addEventListener(type, (raw) => {
      const card = cardFromEvent((raw as MessageEvent).data)
      if (card) onCard(card)
    })
  }
  return source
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

/** A card that waits for an answer; those come first. */
const needsAnswer = (card: Card) => card.kind === 'approval' || card.kind === 'question'
const newestFirst = (left: Card, right: Card) => right.created_at.localeCompare(left.created_at)

/**
 * Put a card that arrived on the stream into the open list: add, update or
 * drop it. The order is the server's: what needs an answer, then the newest.
 */
export function applyCard(cards: Card[], card: Card): Card[] {
  const others = cards.filter((item) => item.id !== card.id)
  if (!isOpenCard(card)) return others
  return [...others, card].sort((left, right) => Number(needsAnswer(right)) - Number(needsAnswer(left)) || newestFirst(left, right))
}

/** The buttons a card really offers: well-formed ones, three at most. */
export function cardActions(card: Card): CardAction[] {
  if (!Array.isArray(card.actions)) return []
  return card.actions.filter((action): action is CardAction => Boolean(action)
    && typeof action.id === 'string' && typeof action.label === 'string' && action.label.trim() !== ''
    && (action.kind === 'tool' || action.kind === 'reply')).slice(0, 3)
}

export const HOME_KEY = ['home'] as const
export const ALL_CARDS_KEY = ['cards', 'all'] as const

/**
 * Put a card into every list that is on screen: "For you" (open cards only)
 * and the Selu chat (all of them). The status line and the activity are the
 * server's words, so those are read again.
 */
export function showCardEverywhere(cache: QueryClient, card: Card, refreshHome = true) {
  cache.setQueryData<Home>(HOME_KEY, (old) => old ? { ...old, cards: applyCard(old.cards, card) } : old)
  cache.setQueryData<CardList>(ALL_CARDS_KEY, (old) => old ? {
    ...old,
    cards: [...old.cards.filter((item) => item.id !== card.id), card].sort(newestFirst),
  } : old)
  if (refreshHome) void cache.invalidateQueries({ queryKey: HOME_KEY })
}
