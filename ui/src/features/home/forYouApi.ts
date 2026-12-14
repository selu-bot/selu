import type { QueryClient } from '@tanstack/react-query'
import { apiRequest, appPath } from '../../api'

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
  actions: unknown[]
  created_at: string
  delivered_at: string | null
  seen_at: string | null
}

export type CardList = { cards: Card[]; event_cursor: number }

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
  cards: () => apiRequest<CardList>('/api/v1/cards?status=open'),
  /** Every recent card, open or not: the Selu chat draws them where they arrived. */
  allCards: () => apiRequest<CardList>('/api/v1/cards?status=all'),
  setCardState: (id: string, state: 'seen' | 'opened' | 'dismissed') =>
    apiRequest<Card>(`/api/v1/cards/${encodeURIComponent(id)}/state`, json('POST', { state })),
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

/** Put a card that arrived on the stream into the open list: add, update or drop it. */
export function applyCard(cards: Card[], card: Card): Card[] {
  const others = cards.filter((item) => item.id !== card.id)
  if (!isOpenCard(card)) return others
  return [...others, card].sort((left, right) => right.created_at.localeCompare(left.created_at))
}

export const OPEN_CARDS_KEY = ['cards', 'open'] as const
export const ALL_CARDS_KEY = ['cards', 'all'] as const

/** Put a card into every list that is on screen: "For you" (open cards only) and the Selu chat (all of them). */
export function showCardEverywhere(cache: QueryClient, card: Card) {
  cache.setQueryData<CardList>(OPEN_CARDS_KEY, (old) => old ? { ...old, cards: applyCard(old.cards, card) } : old)
  cache.setQueryData<CardList>(ALL_CARDS_KEY, (old) => old ? {
    ...old,
    cards: [...old.cards.filter((item) => item.id !== card.id), card].sort((left, right) => right.created_at.localeCompare(left.created_at)),
  } : old)
}
