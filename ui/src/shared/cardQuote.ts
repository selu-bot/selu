/**
 * How a message says which card it is about: the words, a blank line, and
 * the card's title as one quoted line. The server writes this form when it
 * carries out a card's button ("Move it to 11:00", then the title), and the
 * iPhone app writes it for an answer typed to a card — so both clients and
 * the Selu read the same thing. Nothing but the title is added.
 */
const MARK = '\n\n> '

/** The card a person is answering: what is typed next is about it. */
export type CardReply = { cardId: string; title: string }

/** `text` as a message about the card called `title`. */
export function composeCardQuote(text: string, title: string): string {
  const line = title.split(/[\r\n]+/).join(' ').trim()
  if (!line) return text
  return text ? `${text}${MARK}${line}` : `> ${line}`
}

/** What was said, and the card it was said about, if the message names one. */
export function splitCardQuote(content: string): { text: string; about: string | null } {
  if (content.startsWith('> ') && !/[\r\n]/.test(content)) return { text: '', about: content.slice(2) }
  const found = content.lastIndexOf(MARK)
  if (found < 0) return { text: content, about: null }
  const title = content.slice(found + MARK.length)
  if (!title || /[\r\n]/.test(title)) return { text: content, about: null }
  return { text: content.slice(0, found), about: title }
}
