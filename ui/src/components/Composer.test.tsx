import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it, vi } from 'vitest'
import { backsOutOfReply, Composer } from './Composer'
import { setLanguage } from '../i18n'
import type { SelectedPhoto } from '../shared/photoUploads'

const photo: SelectedPhoto = {
  id: 'photo-1',
  filename: 'garden.jpg',
  mime_type: 'image/jpeg',
  data_base64: '/9j/',
  preview_url: 'data:image/jpeg;base64,/9j/',
  size_bytes: 3,
}

function render(supportsPhotoUploads: boolean, photos: SelectedPhoto[] = [], onTalk?: () => void, reply: { cardId: string; title: string } | null = null) {
  return renderToStaticMarkup(createElement(Composer, {
    value: '',
    disabled: false,
    busy: false,
    commands: [],
    photos,
    supportsPhotoUploads,
    onChange: vi.fn(),
    onAddPhotos: vi.fn(),
    onRemovePhoto: vi.fn(),
    onSend: vi.fn(),
    onTalk,
    reply,
    onCancelReply: vi.fn(),
  }))
}

describe('Composer photo controls', () => {
  it('hides uploads when the server does not advertise support', () => {
    const html = render(false)
    expect(html).not.toContain('type="file"')
    expect(html).not.toContain('Add photos')
  })

  it('shows a multiple image picker when uploads are supported', () => {
    const html = render(true)
    expect(html).toContain('type="file"')
    expect(html).toContain('accept="image/jpeg,image/png,image/gif,image/webp"')
    expect(html).toContain('multiple=""')
    expect(html).toContain('aria-label="Add photos"')
  })

  it('renders removable previews and enables a photo-only send', () => {
    const html = render(true, [photo])
    expect(html).toContain('aria-label="Selected photos"')
    expect(html).toContain('src="data:image/jpeg;base64,/9j/"')
    expect(html).toContain('aria-label="Remove photo: garden.jpg"')
    expect(html).toMatch(/<button class="send-button" aria-label="Send">/)
  })
})

describe('Composer voice control', () => {
  it('has no voice control at all when the Selu holds no voice conversations', () => {
    const html = render(true)
    expect(html).not.toContain('Start talking')
    expect(html).not.toContain('is-voice')
  })

  it('offers to start talking when it does', () => {
    const html = render(false, [], vi.fn())
    expect(html).toContain('aria-label="Start talking"')
    expect(html).toMatch(/<button type="button" class="composer-tool is-voice"/)
  })
})

describe('answering a card', () => {
  const reply = { cardId: 'card-1', title: 'Karin asks whether Friday works' }

  it('has no bar while no card is being answered', () => {
    const html = render(false)
    expect(html).not.toContain('reply-bar')
    expect(html).not.toContain('aria-describedby')
  })

  it('names the card and says where the words go, and to whom they do not', () => {
    const html = render(false, [], undefined, reply)
    expect(html).toContain('You’re answering')
    expect(html).toContain('<strong>Karin asks whether Friday works</strong>')
    expect(html).toContain('You’re telling Selu what to do about this. Nothing goes to anyone else yet.')
    // Read out when it appears, and again with the field it belongs to.
    expect(html).toContain('id="reply-bar-words" role="status"')
    expect(html).toContain('aria-describedby="reply-bar-words"')
    // Above the field, not in it.
    expect(html.indexOf('reply-bar')).toBeLessThan(html.indexOf('<form'))
  })

  it('offers a way out that says what it does', () => {
    const html = render(false, [], undefined, reply)
    expect(html).toMatch(/<button type="button" class="reply-bar-close" aria-label="Don’t answer this after all"/)
  })

  it('says the same in German', () => {
    setLanguage('de')
    try {
      const html = render(false, [], undefined, reply)
      expect(html).toContain('Du antwortest auf')
      expect(html).toContain('Du sagst Selu, was damit geschehen soll. An andere geht noch nichts.')
      expect(html).toContain('aria-label="Doch nicht darauf antworten"')
    } finally {
      setLanguage('en')
    }
  })

  it('is given up with Escape, unless Escape just closed something nearer', () => {
    expect(backsOutOfReply({ key: 'Escape', defaultPrevented: false }, true)).toBe(true)
    expect(backsOutOfReply({ key: 'Escape', defaultPrevented: true }, true)).toBe(false)
    expect(backsOutOfReply({ key: 'Escape', defaultPrevented: false }, false)).toBe(false)
    expect(backsOutOfReply({ key: 'Enter', defaultPrevented: false }, true)).toBe(false)
  })
})

describe('Composer while the Selu works', () => {
  const draw = (props: { busy: boolean; steering?: boolean; disabled: boolean; value?: string }) => renderToStaticMarkup(createElement(Composer, {
    value: props.value ?? '', disabled: props.disabled, busy: props.busy, steering: props.steering, commands: [], photos: [], supportsPhotoUploads: false,
    onChange: vi.fn(), onAddPhotos: vi.fn(), onRemovePhoto: vi.fn(), onSend: vi.fn(),
  }))

  it('can be written in and sent from, and says where the message goes', () => {
    for (const [language, placeholder, send] of [
      ['en', 'Add something or change course while Selu works…', 'Send — Selu takes it in while working'],
      ['de', 'Etwas ergänzen oder umlenken, während Selu arbeitet…', 'Senden – Selu nimmt es bei der Arbeit auf'],
    ] as const) {
      setLanguage(language)
      const html = draw({ busy: false, steering: true, disabled: false, value: 'Not on Friday' })
      expect(html).toContain(`placeholder="${placeholder}"`)
      expect(html).toContain(`aria-label="${send}"`)
      expect(html).not.toMatch(/<textarea[^>]*disabled/)
      expect(html).not.toMatch(/class="send-button"[^>]*disabled/)
    }
    setLanguage('en')
  })

  it('waits for the reply with a server that takes nothing meanwhile', () => {
    setLanguage('en')
    const html = draw({ busy: true, disabled: true, value: 'Not on Friday' })
    expect(html).toContain('placeholder="Selu is still working…"')
    expect(html).toMatch(/<textarea[^>]*disabled/)
    expect(html).toMatch(/class="send-button"[^>]*disabled/)
  })
})
