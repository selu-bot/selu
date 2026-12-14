import { afterEach, describe, expect, it, vi } from 'vitest'
import { ApiError, api, apiRequest, type PhotoUpload } from './api'

const runResponse = { run: { id: 'run-1', client_message_id: 'message-1', status: 'queued' } }

afterEach(() => vi.unstubAllGlobals())

function mockFetch() {
  const fetch = vi.fn(async (_input: RequestInfo | URL, _init?: RequestInit) => new Response(JSON.stringify(runResponse), {
    status: 200,
    headers: { 'Content-Type': 'application/json' },
  }))
  vi.stubGlobal('document', { querySelector: () => null })
  vi.stubGlobal('fetch', fetch)
  return fetch
}

describe('conversation message API', () => {
  it('keeps the text-only request body unchanged', async () => {
    const fetch = mockFetch()
    await api.send('conversation-1', 'Hello', 'message-1')

    const init = fetch.mock.calls[0]?.[1]
    expect(JSON.parse(String(init?.body))).toEqual({ text: 'Hello', client_message_id: 'message-1' })
  })

  it('serializes selected photos in the v1 attachment contract', async () => {
    const fetch = mockFetch()
    const attachments: PhotoUpload[] = [{ filename: 'garden.jpg', mime_type: 'image/jpeg', data_base64: '/9j/' }]
    await api.send('conversation-1', '', 'message-1', attachments)

    const init = fetch.mock.calls[0]?.[1]
    expect(JSON.parse(String(init?.body))).toEqual({ text: '', client_message_id: 'message-1', attachments })
  })
})

describe('what the server says went wrong', () => {
  const failWith = (status: number, body: unknown) => {
    vi.stubGlobal('document', { querySelector: () => null })
    vi.stubGlobal('fetch', vi.fn(async () => new Response(typeof body === 'string' ? body : JSON.stringify(body), { status })))
  }
  const failure = async () => apiRequest('/api/v1/anything').then(() => null, (error: unknown) => error as ApiError)

  it('is read from the bare form', async () => {
    failWith(409, { code: 'conversation.run_in_progress' })
    const error = await failure()
    expect(error).toBeInstanceOf(ApiError)
    expect(error).toMatchObject({ status: 409, code: 'conversation.run_in_progress', explanation: undefined })
  })

  it('is read from the envelope, with its sentence', async () => {
    failWith(409, { error: { code: 'conversation.run_in_progress', message: 'Your Selu is still busy with something.' } })
    expect(await failure()).toMatchObject({ status: 409, code: 'conversation.run_in_progress', explanation: 'Your Selu is still busy with something.' })
  })

  it('takes the envelope when a reply carries both forms', async () => {
    failWith(422, { code: 'old', message: 'Old words', error: { code: 'card.snooze_invalid', message: 'New words' } })
    expect(await failure()).toMatchObject({ code: 'card.snooze_invalid', explanation: 'New words' })
  })

  it('survives a reply with no readable body or an odd shape', async () => {
    failWith(502, '<html>Bad gateway</html>')
    expect(await failure()).toMatchObject({ status: 502, code: undefined })
    failWith(500, { error: 'boom' })
    expect(await failure()).toMatchObject({ status: 500, code: undefined, explanation: undefined })
    failWith(500, { code: 42, error: { code: null } })
    expect(await failure()).toMatchObject({ status: 500, code: undefined })
  })
})
