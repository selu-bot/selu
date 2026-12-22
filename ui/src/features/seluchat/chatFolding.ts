// Which cards stand whole in the Selu chat, which fold into one line and
// which are only on Today. Pure rules, shared word for word with the phone.
import type { Message } from '../../api'
import type { Place } from '../chat/stepFolding'
import { isOpenCard, type Card } from '../home/forYouApi'
import type { ChatCards } from '../selu/api'

/** The person's choice under "Cards in the chat". A Selu from before does not say: then cards fold into a line. */
export const chatCardsOf = (value: unknown): ChatCards => value === 'full' || value === 'today' ? value : 'line'

/** The card a message of the Selu chat stands for, if any. The server puts a
 *  card into the chat as an assistant message whose text is the card's title
 *  in bold and its body; when the message names its card, that wins. */
export function cardForMessage(message: Message, cards: Card[]): Card | null {
  if (message.card_id) return cards.find((card) => card.id === message.card_id) ?? null
  if (message.role !== 'assistant') return null
  return cards.find((card) => message.content === `**${card.title}**\n\n${card.body_md}`) ?? null
}

/** It waits and asks something: a yes or no, or a question. */
export function asksSomething(card: Card): boolean {
  if (!isOpenCard(card)) return false
  if (card.kind === 'approval' || card.kind === 'question') return true
  return Array.isArray(card.actions) && card.actions.some((action) => action?.kind === 'approve' || action?.kind === 'deny')
}

/** What the page knows beside the messages and the cards. */
export type Visit = {
  /** The card being answered right now. */
  answering: string | null
  /** The cards the person was led to in this visit. */
  ledTo: ReadonlySet<string>
}

/**
 * How every card's message stands in the chat. A card belongs to the
 * conversation, and stands whole whatever was chosen, when it waits and
 * asks something, when something was said about it, while it is being
 * answered and once the person was led to it. Every other card arrived by
 * itself, and the choice says what becomes of it.
 */
export function cardPlaces(messages: Message[], cards: Card[], choice: ChatCards, visit: Visit): Map<string, Place> {
  const spokenOf = new Set(messages.flatMap((message) => message.about_card_id ? [message.about_card_id] : []))
  const places = new Map<string, Place>()
  for (const message of messages) {
    const card = cardForMessage(message, cards)
    const id = card?.id ?? message.card_id
    if (!id) continue
    const belongs = (card !== null && asksSomething(card)) || spokenOf.has(id) || visit.answering === id || visit.ledTo.has(id)
    places.set(message.id, belongs || choice === 'full' ? 'whole' : choice === 'line' ? 'folded' : 'hidden')
  }
  return places
}

/** What the line of folded cards says: how many still wait, else how many there are. */
export function cardLine(group: Message[], cards: Card[]): { kind: 'new' | 'earlier'; count: number } {
  const waiting = group.filter((message) => { const card = cardForMessage(message, cards); return card !== null && isOpenCard(card) }).length
  return waiting > 0 ? { kind: 'new', count: waiting } : { kind: 'earlier', count: group.length }
}
