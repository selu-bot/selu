import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { Message } from '../api'
import { ConversationMessage } from './ConversationMessage'

beforeEach(() => {
  vi.stubGlobal('document', { querySelector: () => ({ getAttribute: () => '/selu' }) })
})

afterEach(() => vi.unstubAllGlobals())

function render(message: Partial<Message>, onShowAbout?: () => void) {
  return renderToStaticMarkup(createElement(ConversationMessage, {
    onShowAbout,
    message: {
      id: 'message-1',
      role: 'user',
      content: '',
      created_at: '2026-09-08T12:00:00Z',
      compacted: false,
      ...message,
    },
  }))
}

describe('ConversationMessage photos', () => {
  it('renders a persisted photo-only message through the authenticated artifact route', () => {
    const html = render({
      attachments: [{ artifact_id: 'photo/id', filename: 'garden.jpg', mime_type: 'image/jpeg', size_bytes: 42 }],
    })

    expect(html).toContain('aria-label="Photos"')
    expect(html).toContain('href="/selu/api/v1/artifacts/photo%2Fid"')
    expect(html).toContain('src="/selu/api/v1/artifacts/photo%2Fid"')
    expect(html).toContain('aria-label="Open photo: garden.jpg"')
    expect(html).not.toContain('message-surface')
  })

  it('renders an optimistic photo preview without turning its data URL into a link', () => {
    const html = render({
      attachments: [{ filename: 'preview.png', mime_type: 'image/png', size_bytes: 3, preview_url: 'data:image/png;base64,AP8Q' }],
    })

    expect(html).toContain('src="data:image/png;base64,AP8Q"')
    expect(html).not.toContain('href="data:image/png')
    expect(html).not.toContain('message-surface')
  })

  it('hides engine-only attachment context after snapshot reconciliation', () => {
    const html = render({
      content: 'User sent image attachment(s) without accompanying text. Interpret what is visible and respond helpfully.\n\nAttached image artifacts:\n- artifact_id: photo/id | filename: garden.jpg | mime_type: image/jpeg | size_bytes: 42',
      attachments: [{ artifact_id: 'photo/id', filename: 'garden.jpg', mime_type: 'image/jpeg', size_bytes: 42 }],
    })

    expect(html).toContain('aria-label="Photos"')
    expect(html).not.toContain('User sent image attachment')
    expect(html).not.toContain('artifact_id')
    expect(html).not.toContain('message-surface')

    const captioned = render({
      content: 'Please read this\n\nAttached image artifacts:\n- artifact_id: photo/id',
      attachments: [{ artifact_id: 'photo/id', filename: 'garden.jpg', mime_type: 'image/jpeg', size_bytes: 42 }],
    })
    expect(captioned).toContain('Please read this')
    expect(captioned).not.toContain('artifact_id')
  })

  it('keeps text rendering and ignores non-photo or arbitrary preview sources', () => {
    const html = render({
      content: 'A safe caption',
      attachments: [
        { artifact_id: 'document', filename: 'notes.pdf', mime_type: 'application/pdf', size_bytes: 10 },
        { filename: 'remote.jpg', mime_type: 'image/jpeg', size_bytes: 10, preview_url: 'https://example.invalid/photo.jpg' },
      ],
    })

    expect(html).toContain('message-surface')
    expect(html).toContain('A safe caption')
    expect(html).not.toContain('example.invalid')
    expect(html).not.toContain('/api/v1/artifacts/document')
  })
})


describe('ConversationMessage tool activity', () => {
  it('shows metadata-free tool placeholders as friendly activity rows', () => {
    const html = render({
      role: 'assistant',
      content: '[calling web-browser__search]\n[calling fixture_unknown_step]',
      tool_calls: undefined,
    })

    expect(html).toContain('role="list"')
    expect(html).toContain('Searched the web')
    expect(html).toContain('Completed another step')
    expect(html).not.toContain('[calling')
    expect(html).not.toContain('web-browser__search')
    expect(html).not.toContain('fixture_unknown_step')
  })

  it('prefers structured tool names and safely labels unknown tools', () => {
    const html = render({
      role: 'assistant',
      content: '[calling persisted_placeholder]',
      tool_calls: [{ name: 'memory_search' }, { name: 'private_internal_tool' }],
    })

    expect(html).toContain('Checked saved information')
    expect(html).toContain('Completed another step')
    expect(html).not.toContain('persisted_placeholder')
    expect(html).not.toContain('private_internal_tool')
  })

  it('keeps ordinary assistant replies that merely mention a tool call', () => {
    const html = render({ role: 'assistant', content: 'I saw [calling support] in the notes.' })

    expect(html).toContain('message-surface')
    expect(html).toContain('I saw [calling support] in the notes.')
    expect(html).not.toContain('tool-activity-list')
  })
})


describe('ConversationMessage localized tool activity', () => {
  it('renders German activity labels', async () => {
    Object.assign(document, { documentElement: { lang: 'en' } })
    const { setLanguage } = await import('../i18n')
    setLanguage('de')
    try {
      const html = render({
        role: 'assistant',
        content: '[calling persisted_placeholder]',
        tool_calls: [{ name: 'web-browser__search' }, { name: 'fixture_unknown_step' }],
      })

      expect(html).toContain('Im Web gesucht')
      expect(html).toContain('Einen weiteren Schritt erledigt')
      expect(html).not.toContain('web-browser__search')
      expect(html).not.toContain('fixture_unknown_step')
    } finally {
      setLanguage('en')
    }
  })
})

describe('a message that names the card it is about', () => {
  const answer = { content: 'Tell her Friday works', about_card_id: 'card-1', about_card_title: 'Karin asks about Friday' }

  it('shows the card from its fields, above the words as they were typed', () => {
    const html = render(answer)
    expect(html).toContain('<p class="message-about" aria-label="About: Karin asks about Friday">')
    expect(html).toContain('<span>Karin asks about Friday</span>')
    expect(html).toContain('<p>Tell her Friday works</p>')
    expect(html.indexOf('message-about')).toBeLessThan(html.indexOf('Tell her Friday works'))
  })

  it('goes to the card when there is one to go to', () => {
    const html = render(answer, () => undefined)
    expect(html).toContain('<button type="button" class="message-about is-link" aria-label="About: Karin asks about Friday" title="Show this card">')
    expect(html).not.toContain('<p class="message-about"')
  })

  it('still says what it was about when the card is gone, without leading anywhere', () => {
    // The page hands in no way to the card: it is not there any more.
    const html = render(answer, undefined)
    expect(html).toContain('<p class="message-about" aria-label="About: Karin asks about Friday">')
    expect(html).not.toContain('<button')
  })

  it('shows the words of a card button the Selu carried out the same way', () => {
    const html = render({ content: 'Move it to 11:00', about_card_id: 'card-2', about_card_title: 'Dentist clashes' })
    expect(html).toContain('aria-label="About: Dentist clashes"')
    expect(html).toContain('<p>Move it to 11:00</p>')
  })

  it('shows photos sent about a card with the card alone', () => {
    const html = render({
      ...answer,
      // What the server stores for photos that came with no words.
      content: 'User sent image attachment(s) without accompanying text. Interpret what is visible and respond helpfully.\n\nAttached image artifacts:\n- garden.jpg',
      attachments: [{ artifact_id: 'photo-1', filename: 'garden.jpg', mime_type: 'image/jpeg', size_bytes: 42 }],
    })
    expect(html).toContain('aria-label="About: Karin asks about Friday"')
    expect(html).not.toContain('Attached image artifacts')
    expect(html).not.toContain('without accompanying text')
  })

  it('leaves a quoted line the person typed themselves a quotation', () => {
    const html = render({ ...answer, content: 'She wrote\n\n> See you Friday' })
    expect(html).toContain('<span>Karin asks about Friday</span>')
    expect(html).toContain('<blockquote>')
    expect(html.match(/message-about/g)).toHaveLength(1)
  })

  it('names nothing when the title was not kept', () => {
    const html = render({ content: 'Fine', about_card_id: 'card-1', about_card_title: null })
    expect(html).not.toContain('message-about')
    expect(html).toContain('<p>Fine</p>')
  })
})

describe('a message that names its card in its text, as older ones do', () => {
  it('names the card in a small line above the words, not as a quotation', () => {
    const html = render({ content: 'Tell her Friday works\n\n> Karin asks about Friday' })
    expect(html).toContain('<p class="message-about" aria-label="About: Karin asks about Friday">')
    expect(html).toContain('<span>Karin asks about Friday</span>')
    expect(html).toContain('<p>Tell her Friday works</p>')
    expect(html).not.toContain('<blockquote>')
    expect(html.indexOf('message-about')).toBeLessThan(html.indexOf('Tell her Friday works'))
  })

  it('has nowhere to go to: the text does not say which card it was', () => {
    const html = render({ content: 'Tell her Friday works\n\n> Karin asks about Friday' }, undefined)
    expect(html).not.toContain('<button')
  })

  it('shows the words of a card button from before the same way', () => {
    const html = render({ content: 'Move it to 11:00\n\n> Dentist clashes' })
    expect(html).toContain('aria-label="About: Dentist clashes"')
    expect(html).toContain('<p>Move it to 11:00</p>')
  })

  it('shows photos sent about a card with the card alone', () => {
    const html = render({
      content: '> Karin asks about Friday\n\nAttached image artifacts:\n- garden.jpg',
      attachments: [{ artifact_id: 'photo-1', filename: 'garden.jpg', mime_type: 'image/jpeg', size_bytes: 42 }],
    })
    expect(html).toContain('aria-label="About: Karin asks about Friday"')
    expect(html).not.toContain('<blockquote>')
    expect(html).not.toContain('Attached image artifacts')
  })

  it('leaves a quotation in the Selu’s own words a quotation', () => {
    const html = render({ role: 'assistant', content: 'She wrote\n\n> See you Friday' })
    expect(html).toContain('<blockquote>')
    expect(html).not.toContain('message-about')
  })

  it('leaves a longer quotation of the person’s own alone', () => {
    const html = render({ content: 'He said\n\n> one\n> two' })
    expect(html).toContain('<blockquote>')
    expect(html).not.toContain('message-about')
  })
})
