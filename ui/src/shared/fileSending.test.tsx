import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { ApiError, UploadAborted, api, uploadRequest } from '../api'
import { FileChipStrip } from '../components/Composer'
import { ConversationMessage } from '../components/ConversationMessage'
import { modelDefaultsInput } from '../features/connections/usage'
import { fileIsGone } from '../features/chat/useConversationThread'
import { startHomeConversation } from '../features/home/TodayPage'
import { setLanguage } from '../i18n'
import { describeError } from '../notices'
import type { Conversation, Message } from '../api'
import type { SelectedFile } from './fileUploads'
import { carriesFiles } from './useFileDrop'

afterEach(() => { vi.unstubAllGlobals(); setLanguage('en') })

/** A stand-in for the browser's request: it records what is sent and answers when told to. */
class FakeRequest {
  static last: FakeRequest
  method = ''; url = ''; headers: Record<string, string> = {}; body: unknown; withCredentials = false
  status = 0; responseText = ''; responseType = ''
  upload: { onprogress?: (event: { lengthComputable: boolean; loaded: number; total: number }) => void; onload?: () => void } = {}
  onload?: () => void; onerror?: () => void; onabort?: () => void
  constructor() { FakeRequest.last = this }
  open(method: string, url: string) { this.method = method; this.url = url }
  setRequestHeader(name: string, value: string) { this.headers[name] = value }
  send(body: unknown) { this.body = body }
  abort() { this.onabort?.() }
  answer(status: number, body: unknown) { this.status = status; this.responseText = typeof body === 'string' ? body : JSON.stringify(body); this.onload?.() }
}

function stubBrowser() {
  vi.stubGlobal('document', { querySelector: () => ({ getAttribute: () => '/selu' }) })
  vi.stubGlobal('XMLHttpRequest', FakeRequest)
}

const pdf = () => new File(['%PDF-1.7 …'], 'Rent letter (2026).pdf', { type: 'application/pdf' })
const kept = { artifact_id: 'file-1', filename: 'Rent letter (2026).pdf', mime_type: 'application/pdf', size_bytes: 12, page_count: 3 }

describe('putting a file into a conversation', () => {
  it('sends the file itself as the body, under its name, and tells how far it is', async () => {
    stubBrowser()
    const heard: number[] = []
    const file = pdf()
    const upload = api.uploadFile('conversation-1', file, (fraction) => heard.push(fraction))
    const request = FakeRequest.last
    expect(request.method).toBe('POST')
    expect(request.url).toBe('/selu/api/v1/conversations/conversation-1/files?filename=Rent%20letter%20(2026).pdf')
    expect(request.headers['Content-Type']).toBe('application/pdf')
    expect(request.withCredentials).toBe(true)
    expect(request.body).toBe(file)
    request.upload.onprogress?.({ lengthComputable: true, loaded: 5, total: 10 })
    request.upload.onload?.()
    request.answer(201, { file: kept })
    await expect(upload.done).resolves.toEqual({ file: kept })
    expect(heard).toEqual([0.5, 1])
  })

  it('gives the server’s reason as the same error every request gives', async () => {
    stubBrowser()
    const upload = uploadRequest('/api/v1/conversations/c/files', pdf())
    FakeRequest.last.answer(422, { error: { code: 'conversation.file_locked', message: 'This PDF opens only with a password.' } })
    const error = await upload.done.catch((caught: unknown) => caught)
    expect(error).toBeInstanceOf(ApiError)
    expect(error).toMatchObject({ status: 422, code: 'conversation.file_locked' })
    expect(describeError(error).body).toContain('password')
  })

  it('reads an answer that is not JSON as a failure, and a lost connection as being offline', async () => {
    stubBrowser()
    const proxy = uploadRequest('/api/v1/conversations/c/files', pdf())
    FakeRequest.last.answer(413, '<html>Request Entity Too Large</html>')
    await expect(proxy.done).rejects.toMatchObject({ status: 413 })
    const offline = uploadRequest('/api/v1/conversations/c/files', pdf())
    FakeRequest.last.onerror?.()
    await expect(offline.done).rejects.toBeInstanceOf(TypeError)
  })

  it('is quiet when the person gives it up', async () => {
    stubBrowser()
    const upload = uploadRequest('/api/v1/conversations/c/files', pdf())
    upload.abort()
    await expect(upload.done).rejects.toBeInstanceOf(UploadAborted)
  })
})

describe('a message that names files', () => {
  const stubFetch = (status = 200, body: unknown = { run: { id: 'run-1' } }) => {
    const fetch = vi.fn(async (_input: RequestInfo | URL, _init?: RequestInit) => new Response(status === 204 ? null : JSON.stringify(body), { status }))
    vi.stubGlobal('document', { querySelector: () => null })
    vi.stubGlobal('fetch', fetch)
    return fetch
  }

  it('carries their ids, and nothing new when there are none', async () => {
    const fetch = stubFetch()
    await api.send('conversation-1', 'Read this', 'message-1', [], null, ['file-1', 'file-2'])
    expect(JSON.parse(String(fetch.mock.calls[0]?.[1]?.body))).toEqual({ text: 'Read this', client_message_id: 'message-1', file_ids: ['file-1', 'file-2'] })
    await api.send('conversation-1', 'Hello', 'message-2', [], null, [])
    expect(JSON.parse(String(fetch.mock.calls[1]?.[1]?.body))).toEqual({ text: 'Hello', client_message_id: 'message-2' })
  })

  it('takes a file back that was not sent', async () => {
    const fetch = stubFetch(204)
    await api.removeFile('conversation-1', 'file 1')
    expect(String(fetch.mock.calls[0]?.[0])).toBe('/api/v1/conversations/conversation-1/files/file%201')
    expect(fetch.mock.calls[0]?.[1]?.method).toBe('DELETE')
  })

  it('knows when a file is what is gone', () => {
    expect(fileIsGone(new ApiError(400, 'conversation.file_not_found'))).toBe(true)
    expect(fileIsGone(new ApiError(400, 'conversation.invalid_message'))).toBe(false)
  })
})

describe('starting a conversation with a PDF', () => {
  const conversation: Conversation = {
    id: 'conversation-42', channel_id: 'personal', channel_name: 'Personal', title: null,
    status: 'active', kind: 'chat', created_at: '2026-12-31T10:00:00Z', last_activity_at: '2026-12-31T10:00:00Z', active_run_id: null,
  }
  const ready: SelectedFile = { id: 'a', filename: 'Contract.pdf', size_bytes: 2048, progress: null, artifact_id: 'file-1', page_count: 12, conversation_id: 'conversation-42' }

  it('sends the files to the new conversation first, then shows and sends the message that names them', async () => {
    const events: string[] = []
    let shown: Message | undefined
    await startHomeConversation({
      text: 'What does it say?',
      create: async () => conversation,
      send: async () => { events.push('send-without-files') },
      uploadFiles: async (id) => { events.push(`upload:${id}`); return [ready] },
      sendWithFiles: async (id, text, messageId, _photos, ids) => { events.push(`send:${id}:${text}:${messageId}:${ids.join(',')}`) },
      showOptimistically: (_conversation, message) => { shown = message; events.push('optimistic') },
      navigate: async (id) => { events.push(`navigate:${id}`) },
      messageId: () => 'message-9',
    })
    expect(events).toEqual(['upload:conversation-42', 'optimistic', 'send:conversation-42:What does it say?:message-9:file-1', 'navigate:conversation-42'])
    expect(shown?.attachments).toEqual([{ artifact_id: 'file-1', filename: 'Contract.pdf', mime_type: 'application/pdf', size_bytes: 2048, page_count: 12 }])
  })

  it('stays where it is when a file cannot be taken, and lets go of the conversation nobody saw', async () => {
    const events: string[] = []
    const failure = new ApiError(422, 'conversation.file_locked')
    await expect(startHomeConversation({
      text: '',
      create: async () => conversation,
      send: async () => { events.push('send') },
      uploadFiles: async () => { throw failure },
      sendWithFiles: async () => { events.push('send') },
      discard: async (id) => { events.push(`discard:${id}`) },
      showOptimistically: () => { events.push('optimistic') },
      navigate: async () => { events.push('navigate') },
    })).rejects.toBe(failure)
    expect(events).toEqual(['discard:conversation-42'])
  })

  it('keeps the files with a message that did not get there, for another try', async () => {
    let kept: SelectedFile[] | undefined
    await expect(startHomeConversation({
      text: 'Read',
      create: async () => conversation,
      send: async () => undefined,
      uploadFiles: async () => [ready],
      sendWithFiles: async () => { throw new TypeError('offline') },
      onSendError: () => { throw new Error('the files would be lost') },
      onSendErrorWithFiles: (_conversation, _messageId, files) => { kept = files },
      showOptimistically: () => undefined,
      navigate: async () => undefined,
    })).rejects.toBeInstanceOf(TypeError)
    expect(kept).toEqual([ready])
  })
})

describe('what a file looks like', () => {
  const ready: SelectedFile = { id: 'a', filename: 'Contract <final>.pdf', size_bytes: 1_500_000, progress: null, artifact_id: 'file-1', page_count: 12 }
  const underWay: SelectedFile = { id: 'b', filename: 'Scan.pdf', size_bytes: 9_000_000, progress: 0.42 }

  it('stands on the composer with its name, pages and size, or how far it is, and can be removed', () => {
    const html = renderToStaticMarkup(createElement(FileChipStrip, { files: [ready, underWay], disabled: false, onRemove: () => undefined }))
    expect(html).toContain('aria-label="Files for this message"')
    expect(html).toContain('Contract &lt;final&gt;.pdf')
    expect(html).toContain('12 pages · 1.4 MB')
    expect(html).toContain('Uploading… 42%')
    expect(html).toContain('<progress')
    expect(html).toContain('aria-label="Remove file: Scan.pdf"')
    expect(renderToStaticMarkup(createElement(FileChipStrip, { files: [], disabled: false, onRemove: () => undefined }))).toBe('')
  })

  it('stands on the sent message with its pages, in German too', () => {
    vi.stubGlobal('document', { querySelector: () => ({ getAttribute: () => '/selu' }), documentElement: {} })
    const message: Message = {
      id: 'm', role: 'user', created_at: '2026-12-31T12:00:00Z', compacted: false,
      content: 'User sent image attachment(s) without accompanying text.\n\nAttached image artifacts:\n- artifact_id: file-1 | Contract.pdf | application/pdf | 2048 | pages: 12',
      attachments: [{ artifact_id: 'file-1', filename: 'Contract.pdf', mime_type: 'application/pdf', size_bytes: 2048, page_count: 12 }],
    }
    const draw = () => renderToStaticMarkup(createElement(ConversationMessage, { message, language: 'en', timezone: 'UTC' }))
    const html = draw()
    expect(html).toContain('Contract.pdf')
    expect(html).toContain('12 pages · 2 KB')
    expect(html).toContain('/selu/api/v1/artifacts/file-1')
    expect(html).not.toContain('artifact_id')
    expect(html).not.toContain('without accompanying text')
    setLanguage('de')
    expect(draw()).toContain('12 Seiten · 2 KB')
  })
})

describe('what is said when a file cannot be sent', () => {
  const CODES = [
    ['conversation.file_too_large', '40 MB', '40 MB'],
    ['conversation.file_unsupported', 'photos and PDFs', 'Fotos und PDFs'],
    ['conversation.file_locked', 'password', 'Passwort'],
    ['conversation.file_unreadable', 'couldn’t be read', 'nicht gelesen'],
    ['conversation.file_too_many_pages', '2,000 pages', '2.000 Seiten'],
    ['conversation.file_not_found', 'no longer there', 'nicht mehr da'],
    ['conversation.too_many_files', 'up to 5 files', 'bis zu 5 Dateien'],
    ['conversation.file_command', 'with a command', 'mit einem Befehl'],
  ] as const

  it.each(CODES)('%s is told in plain words in both languages', (code, english, german) => {
    expect(describeError(new ApiError(400, code)).body).toContain(english)
    setLanguage('de')
    expect(describeError({ code }).body).toContain(german)
  })
})

describe('around files', () => {
  it('takes only files that are dragged, not text or links', () => {
    expect(carriesFiles({ types: ['Files'] })).toBe(true)
    expect(carriesFiles({ types: ['text/plain', 'text/uri-list'] })).toBe(false)
    expect(carriesFiles(null)).toBe(false)
  })

  it('sends the choice about PDFs with the main model only', () => {
    expect(modelDefaultsInput('main', 'anthropic', 'big', 0.4, 'auto', 'tools')).toEqual({ provider_id: 'anthropic', model_id: 'big', temperature: 0.4, tool_pictures: 'auto', documents: 'tools' })
    expect(modelDefaultsInput('main', 'anthropic', 'big', 0.4)).toEqual({ provider_id: 'anthropic', model_id: 'big', temperature: 0.4 })
    expect(modelDefaultsInput('utility', 'openai', 'small', 0.4, 'auto', 'tools')).toEqual({ utility_provider_id: 'openai', utility_model_id: 'small' })
  })
})
