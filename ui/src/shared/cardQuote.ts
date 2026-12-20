/**
 * How a message used to say which card it is about: the words, a blank
 * line, and the card's title as one quoted line. Nothing writes this form
 * any more — a message names its card in a field of its own
 * (`about_card_id`) — but messages stored before that, and those of an app
 * that has not been updated, still come in it and are read here.
 */
const MARK = '\n\n> '

/** The card a person is answering: what is typed next is about it. */
export type CardReply = { cardId: string; title: string }

/** What was said, and the card it was said about, if the message names one in its text. */
export function splitCardQuote(content: string): { text: string; about: string | null } {
  if (content.startsWith('> ') && !/[\r\n]/.test(content)) return { text: '', about: content.slice(2) }
  const found = content.lastIndexOf(MARK)
  if (found < 0) return { text: content, about: null }
  const title = content.slice(found + MARK.length)
  if (!title || /[\r\n]/.test(title)) return { text: content, about: null }
  return { text: content.slice(0, found), about: title }
}
