export type Conversation = {
  id: string
  channel_id: string
  channel_name: string
  /** `web` (here and in the app), or `closed` when it was held over a connection that no longer exists. Only a `web` one can be written into. */
  channel_kind?: string
  title: string | null
  status: string
  kind: string
  created_at: string
  last_activity_at: string
  active_run_id: string | null
  saved_at?: string | null
  can_save?: boolean
  preview?: string | null
  message_count?: number
}

export type MessageAttachment = {
  artifact_id?: string
  filename: string
  mime_type: string
  size_bytes: number
  preview_url?: string
  /** How many pages a PDF has, when the server has read it. */
  page_count?: number | null
}

export type Message = {
  id: string
  role: 'user' | 'assistant' | 'tool' | 'system'
  content: string
  created_at: string
  compacted: boolean
  /** Set when the message is a card Selu put into the Selu chat. */
  card_id?: string | null
  /**
   * The card this message is about — an answer typed to it, or the words of
   * a button the Selu carried out. Not the card's own place in the chat
   * (`card_id`). Stays as stored when the card is gone.
   */
  about_card_id?: string | null
  /** That card's title when the message was stored. */
  about_card_title?: string | null
  /** Said in a voice conversation: recognised from the person's voice, or said aloud by the Selu. */
  spoken?: boolean
  /** The reply of a turn that had to stop before it was done: it says how far the Selu got, and the next message ("go on") continues the work. */
  paused?: boolean
  /** On the "[calling …]" stand-in: what was called, as `{ id, name, arguments }`. */
  tool_calls?: unknown
  /** On what a tool gave back: the `id` of the call it answers. */
  tool_call_id?: string | null
  /** On what a tool gave back: the step did not work. Never set for a step the person said no to. */
  failed?: boolean
  attachments?: MessageAttachment[] | null
}

export type ConversationPage = { conversations: Conversation[]; next_cursor?: string }
export const CONVERSATION_PAGE_SIZE = 40

export type Run = { id: string; client_message_id: string; status: string; created_at: string; started_at: string | null; completed_at: string | null }
export type Session = { display_name: string; is_admin: boolean; language: string; timezone: string; supports_photo_uploads?: boolean; /** PDFs can be put into a conversation and sent with a message. */ supports_file_uploads?: boolean; max_file_bytes?: number; max_files_per_message?: number }
export type PhotoUpload = { filename: string; mime_type: string; data_base64: string }
/** A file the server took into a conversation: a message names it by `artifact_id`. */
export type UploadedFile = { artifact_id: string; filename: string; mime_type: string; size_bytes: number; page_count?: number | null }
export type AuthUser = { user_id?: string; display_name?: string; username?: string; is_admin?: boolean; language?: string }
export type AuthState = { status: 'setup_required' | 'anonymous' | 'authenticated'; user?: AuthUser }
export type LoginInput = { username: string; password: string }
export type SetupInput = { display_name: string; username: string; password: string; language: 'en' | 'de' }
/** A text in what is asked that the person may change before saying yes. `answers` is what it replies to. */
export type ApprovalDraft = { text: string; answers: string | null; max_chars: number; edited: boolean }
/** Whom what is asked reaches, by the name the person knows them by. */
export type ApprovalRecipient = { name: string }
export type Approval = { approval_id: string; tool_name: string; message?: string; arguments?: unknown; draft?: ApprovalDraft | null; recipient?: ApprovalRecipient | null }
/** Something that waits for a yes or no, as `GET /api/v1/approvals` lists it. */
export type WaitingApproval = {
  id: string
  status: 'pending' | 'approved' | 'denied' | 'expired'
  /** `chat`: asked in a conversation. `proactive`: the Selu asks on its own, on a card. */
  mode: 'chat' | 'proactive' | (string & {})
  tool_name: string
  summary: string
  risk: string
  arguments?: unknown
  draft?: ApprovalDraft | null
  recipient?: ApprovalRecipient | null
  /** The conversation it was asked in. Null only when no conversation asked. */
  conversation_id: string | null
  /** That conversation's title, when it has one. */
  conversation_title?: string | null
  run_id: string | null
  card_id: string | null
  created_at: string
  expires_at: string
  decided_at: string | null
  decided_via: string | null
  outcome: 'done' | 'failed' | null
}
export type TurnRating = 1 | -1
export type SlashCommand = { command: string; label: string; description: string; argument_hint: string | null }
export type Snapshot = {
  conversation: Conversation; messages: Message[]; runs: Run[]; pending_approval: Approval | null; latest_turn_rating: number | null; event_cursor: number
  /** The conversation has stored messages before the first one in `messages`. Left out by a Selu from before. */
  has_older?: boolean
}
/** One part of a conversation's stored messages, oldest first, and whether there are more on either side. */
export type MessagePage = { messages: Message[]; has_older: boolean; has_newer: boolean }
export type ConversationEvent = {
  id: number
  conversation_id: string
  run_id?: string
  type: string
  payload: Record<string, unknown>
}

import { appPath } from './shared/paths'

export { appPath } from './shared/paths'

export class ApiError extends Error {
  /** `explanation` is the server's own plain-language sentence in the person's language, when it sent one. */
  constructor(public readonly status: number, public readonly code?: string, public readonly explanation?: string) {
    super(code ?? `Request failed (${status})`)
  }
}

/**
 * What the server said went wrong. It answers either with the envelope
 * `{"error": {"code", "message"}}` or, on older endpoints, with a bare
 * `{"code", "message"}`; both are read, the envelope first.
 */
export function readFailure(body: unknown): { code?: string; explanation?: string } {
  const text = (value: unknown) => typeof value === 'string' && value ? value : undefined
  const fields = (value: unknown) => value && typeof value === 'object' ? value as Record<string, unknown> : {}
  const bare = fields(body)
  const envelope = fields(bare.error)
  return { code: text(envelope.code) ?? text(bare.code), explanation: text(envelope.message) ?? text(bare.message) }
}

export async function apiRequest<T>(path: string, init?: RequestInit): Promise<T> {
  const response = await fetch(appPath(path), {
    credentials: 'same-origin',
    redirect: 'follow',
    ...init,
    headers: { Accept: 'application/json', ...init?.headers },
  })
  if (response.redirected && new URL(response.url).pathname.endsWith('/login')) {
    window.location.assign(response.url)
    throw new ApiError(401, 'session.expired')
  }
  if (!response.ok) {
    const { code, explanation } = readFailure(await response.json().catch(() => undefined))
    throw new ApiError(response.status, code, explanation)
  }
  return response.status === 204 ? undefined as T : response.json() as Promise<T>
}

/** The upload was given up by the person: nothing to tell them. */
export class UploadAborted extends Error {}

/**
 * Sends a file as the body of a request and tells how far it is. `fetch`
 * cannot say how much has left, so this one request uses XMLHttpRequest;
 * failures are the same `ApiError` every other request gives.
 */
export function uploadRequest<T>(path: string, file: Blob, onProgress?: (fraction: number) => void): { done: Promise<T>; abort: () => void } {
  const request = new XMLHttpRequest()
  const done = new Promise<T>((resolve, reject) => {
    request.open('POST', appPath(path))
    request.withCredentials = true
    request.responseType = 'text'
    request.setRequestHeader('Accept', 'application/json')
    request.setRequestHeader('Content-Type', file.type || 'application/octet-stream')
    request.upload.onprogress = (event) => { if (event.lengthComputable && event.total > 0) onProgress?.(event.loaded / event.total) }
    request.upload.onload = () => onProgress?.(1)
    request.onload = () => {
      let body: unknown
      try { body = JSON.parse(request.responseText) } catch { body = undefined }
      if (request.status >= 200 && request.status < 300 && body !== undefined) return resolve(body as T)
      if (request.status === 401) { reject(new ApiError(401, 'session.expired')); return }
      const { code, explanation } = readFailure(body)
      reject(new ApiError(request.status, code, explanation))
    }
    // The same kind of failure `fetch` gives when nothing can be reached.
    request.onerror = () => reject(new TypeError('The file could not be sent'))
    request.onabort = () => reject(new UploadAborted())
    request.send(file)
  })
  return { done, abort: () => request.abort() }
}

export const api = {
  authState: () => apiRequest<AuthState>('/api/v1/auth/state'),
  login: (input: LoginInput) => apiRequest<AuthState>('/api/v1/auth/login', {
    method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(input),
  }),
  setup: (input: SetupInput) => apiRequest<AuthState>('/api/v1/auth/setup', {
    method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(input),
  }),
  logout: () => apiRequest<void>('/api/v1/auth/logout', { method: 'POST' }),
  session: () => apiRequest<Session>('/api/v1/session'),
  listConversations: (before?: string, saved?: boolean) => {
    const params = new URLSearchParams({ limit: String(CONVERSATION_PAGE_SIZE) })
    if (before) params.set('before', before)
    if (saved !== undefined) params.set('saved', String(saved))
    return apiRequest<ConversationPage>(`/api/v1/conversations?${params}`)
  },
  updateConversation: (id: string, input: { title?: string; saved?: boolean }) => apiRequest<Conversation>(`/api/v1/conversations/${id}`, {
    method: 'PATCH', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(input),
  }),
  renameConversation: (id: string, title: string) => apiRequest<Conversation>(`/api/v1/conversations/${id}`, {
    method: 'PATCH', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ title }),
  }),
  setConversationSaved: (id: string, saved: boolean, title?: string) => apiRequest<Conversation>(`/api/v1/conversations/${id}`, {
    method: 'PATCH', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ saved, ...(title ? { title } : {}) }),
  }),
  deleteConversation: (id: string) => apiRequest<void>(`/api/v1/conversations/${id}`, { method: 'DELETE' }),
  snapshot: (id: string) => apiRequest<Snapshot>(`/api/v1/conversations/${id}`),
  /** The messages just before one the chat already shows: how it reads further back than the snapshot carries. */
  olderMessages: (id: string, before: string, limit: number) => apiRequest<MessagePage>(
    `/api/v1/conversations/${id}/messages?before=${encodeURIComponent(before)}&limit=${limit}`,
  ),
  createConversation: () => apiRequest<Conversation>('/api/v1/conversations', {
    method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({}),
  }),
  /** `aboutCardId`: the card the words are about; they are then sent as they were typed, with nothing naming the card. */
  send: (id: string, text: string, clientMessageId: string, attachments: PhotoUpload[] = [], aboutCardId: string | null = null, fileIds: string[] = []) => apiRequest<{ run: Run; /** The Selu was working: the message went to the turn that is running (`run`). */ meanwhile?: boolean }>(
    `/api/v1/conversations/${id}/messages`,
    { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ text, client_message_id: clientMessageId, ...(attachments.length ? { attachments } : {}), ...(fileIds.length ? { file_ids: fileIds } : {}), ...(aboutCardId ? { about_card_id: aboutCardId } : {}) }) },
  ),
  /**
   * Puts a file into a conversation, ahead of the message that sends it.
   * `onProgress` hears how much of it has left, 0 to 1; `abort` gives up.
   */
  uploadFile: (id: string, file: File, onProgress?: (fraction: number) => void) => uploadRequest<{ file: UploadedFile }>(
    `/api/v1/conversations/${id}/files?filename=${encodeURIComponent(file.name || 'document.pdf')}`, file, onProgress,
  ),
  /** Takes back a file that was put into a conversation and not sent. */
  removeFile: (id: string, artifactId: string) => apiRequest<void>(`/api/v1/conversations/${id}/files/${encodeURIComponent(artifactId)}`, { method: 'DELETE' }),
  /** `draft`: with a yes, the text as the person wants it sent instead of the one that was drafted. */
  decideApproval: (id: string, approved: boolean, draft?: string) => apiRequest<void>(`/api/v1/approvals/${id}/decision`, {
    method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ approved, via: 'web', ...(approved && draft !== undefined ? { draft } : {}) }),
  }),
  /** What still waits for a yes or no, oldest first. */
  waitingApprovals: () => apiRequest<{ approvals: WaitingApproval[] }>('/api/v1/approvals?status=pending'),
  commands: (lang: string) => apiRequest<{ commands: SlashCommand[] }>(`/api/v1/commands?lang=${encodeURIComponent(lang)}`),
  rateLatestTurn: (id: string, rating: TurnRating) => apiRequest<void>(`/api/v1/conversations/${id}/feedback`, {
    method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ rating }),
  }),
  /**
   * This conversation is on screen, in front of its person, right now. Said
   * when an answer, a question or a failure arrives there, so the phone is
   * not also notified of what was just seen.
   */
  seen: (id: string) => apiRequest<void>(`/api/v1/conversations/${id}/seen`, { method: 'POST' }),
  events: openEvents,
}

/** Every kind of event the stream sends that the web acts on. */
export const EVENT_TYPES = ['run.created', 'run.updated', 'run.progress', 'message.created', 'message.text_delta', 'message.part_finished', 'message.artifacts', 'approval.requested', 'approval.decided', 'run.output_finished', 'run.error', 'conversation.changed', 'conversation.deleted', 'card.created', 'card.updated', 'card.removed', 'activity.created', 'activity.updated', 'activity.removed'] as const

export function openEvents(after: number, onEvent: (event: ConversationEvent) => void, onGap: () => void): EventSource {
  const source = new EventSource(appPath(`/api/v1/events?after=${after}`), { withCredentials: true })
  source.onmessage = () => undefined
  source.onerror = () => onGap()
  for (const type of EVENT_TYPES) {
    source.addEventListener(type, (raw) => onEvent(JSON.parse((raw as MessageEvent).data) as ConversationEvent))
  }
  return source
}
