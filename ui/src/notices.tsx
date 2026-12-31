import { AlertTriangle, CheckCircle2, Info, X } from 'lucide-react'
import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState } from 'react'
import { ApiError } from './api'
import { t, type TranslationKey } from './i18n'

/**
 * Notices are the SPA's single feedback channel for things that happen outside
 * the user's direct line of sight: a request that failed, an action that
 * completed, or something worth knowing. They are transient, stack in one
 * fixed region, can always be dismissed, and never block the interface.
 *
 * Use them for outcomes, not for state. Ongoing work belongs to the element
 * that started it (spinner on a button, disabled composer, presence pill).
 * Validation belongs inline next to the field. A confirmation belongs in a
 * dialog. When a dialog is open and its own action fails, show the error in
 * the dialog and skip the notice so the message appears where the user acted.
 */
export type NoticeKind = 'success' | 'info' | 'error'

export type Notice = {
  id: number
  kind: NoticeKind
  title: string
  body?: string
}

export type NoticeInput = Omit<Notice, 'id'> & { duration?: number }

const DURATION_MS: Record<NoticeKind, number> = { success: 4_000, info: 6_000, error: 8_000 }
const MAX_VISIBLE = 3

type NoticeApi = {
  notify: (notice: NoticeInput) => number
  success: (title: string, body?: string) => number
  info: (title: string, body?: string) => number
  error: (error: unknown, fallbackTitle?: string) => number
  dismiss: (id: number) => void
}

const NoticeContext = createContext<NoticeApi | null>(null)

export function NoticeProvider({ children }: { children: React.ReactNode }) {
  const [notices, setNotices] = useState<Notice[]>([])
  const timers = useRef(new Map<number, number>())
  const sequence = useRef(0)

  const dismiss = useCallback((id: number) => {
    const timer = timers.current.get(id)
    if (timer !== undefined) window.clearTimeout(timer)
    timers.current.delete(id)
    setNotices((current) => current.filter((notice) => notice.id !== id))
  }, [])

  const notify = useCallback((input: NoticeInput) => {
    const id = ++sequence.current
    const { duration = DURATION_MS[input.kind], ...rest } = input
    setNotices((current) => [...current, { id, ...rest }].slice(-MAX_VISIBLE))
    timers.current.set(id, window.setTimeout(() => dismiss(id), duration))
    return id
  }, [dismiss])

  useEffect(() => () => timers.current.forEach((timer) => window.clearTimeout(timer)), [])

  const api = useMemo<NoticeApi>(() => ({
    notify,
    dismiss,
    success: (title, body) => notify({ kind: 'success', title, body }),
    info: (title, body) => notify({ kind: 'info', title, body }),
    error: (error, fallbackTitle) => notify({ kind: 'error', ...describeError(error, fallbackTitle) }),
  }), [notify, dismiss])

  return <NoticeContext.Provider value={api}>
    {children}
    <NoticeStack notices={notices} onDismiss={dismiss} />
  </NoticeContext.Provider>
}

export function useNotices(): NoticeApi {
  const api = useContext(NoticeContext)
  if (!api) throw new Error('useNotices must be used inside <NoticeProvider>')
  return api
}

/**
 * Report a query error exactly once per failure. Queries keep their error
 * until they succeed again, so a plain effect would re-announce on every
 * render; this only fires when the error object changes.
 */
export function useQueryErrorNotice(error: unknown, fallbackTitle?: string) {
  const notices = useNotices()
  const last = useRef<unknown>(null)
  useEffect(() => {
    if (!error || error === last.current) return
    last.current = error
    notices.error(error, fallbackTitle)
  }, [error, fallbackTitle, notices])
}

const ICONS: Record<NoticeKind, typeof Info> = { success: CheckCircle2, info: Info, error: AlertTriangle }

function NoticeStack({ notices, onDismiss }: { notices: Notice[]; onDismiss: (id: number) => void }) {
  return <div className="notice-region" aria-label={t('notifications')}>
    {notices.map((notice) => {
      const Icon = ICONS[notice.kind]
      return <div
        key={notice.id}
        className={`notice is-${notice.kind}${notice.body ? ' has-body' : ''}`}
        role={notice.kind === 'error' ? 'alert' : 'status'}
        aria-live={notice.kind === 'error' ? 'assertive' : 'polite'}
      >
        <Icon aria-hidden="true" />
        <span><strong>{notice.title}</strong>{notice.body && <small>{notice.body}</small>}</span>
        <button className="notice-close" onClick={() => onDismiss(notice.id)} aria-label={t('dismiss')}><X /></button>
      </div>
    })}
  </div>
}

const KNOWN_CODES: Record<string, TranslationKey> = {
  'conversation.run_in_progress': 'errorRunInProgress',
  'conversation.approval_expired': 'errorApprovalExpired',
  'conversation.invalid_title': 'errorInvalidTitle',
  'conversation.feedback_unavailable': 'errorFeedbackUnavailable',
  'conversation.invalid_photo': 'errorInvalidPhoto',
  'conversation.photo_too_large': 'errorPhotoTooLarge',
  'conversation.too_many_photos': 'errorTooManyPhotos',
  'conversation.photo_command': 'errorPhotoCommand',
  'conversation.file_too_large': 'errorFileTooLarge',
  'conversation.file_unsupported': 'errorFileUnsupported',
  'conversation.file_locked': 'errorFileLocked',
  'conversation.file_unreadable': 'errorFileUnreadable',
  'conversation.file_too_many_pages': 'errorFileTooManyPages',
  'conversation.file_not_found': 'errorFileNotFound',
  'conversation.too_many_files': 'errorTooManyFiles',
  'conversation.file_command': 'errorFileCommand',
  'card.not_open': 'errorCardNotOpen',
  'card.not_found': 'errorCardGone',
  'card.action_unknown': 'errorCardActionGone',
  'card.snooze_invalid': 'errorCardSnooze',
  'source.not_found': 'errorCardGone',
  'source.address_invalid': 'errorAddressInvalid',
  'source.address_not_public': 'errorAddressNotPublic',
  'source.address_unreachable': 'errorAddressUnreachable',
  'source.address_too_large': 'errorAddressTooLarge',
  'source.not_a_feed': 'errorNotAFeed',
  'source.kind_unknown': 'errorWatchKindUnknown',
  'source.too_many': 'errorTooManyWatched',
  'source.cannot_remove': 'errorCannotRemoveWatched',
  'activity.not_found': 'errorCardGone',
  'activity.nothing_to_undo': 'errorNothingToUndo',
  'activity.already_undone': 'errorAlreadyUndone',
  'activity.undo_underway': 'errorUndoUnderway',
  'activity.undo_failed': 'errorUndoFailed',
  'destination.not_found': 'errorChoiceGone',
  'destination.option_invalid': 'errorChoiceGone',
  'memory.not_found': 'errorCardGone',
  'session.expired': 'errorSessionExpired',
}

/** Translate any thrown value into a title and plain-language explanation. */
export function describeError(error: unknown, fallbackTitle: string = t('somethingWentWrong')): { title: string; body: string } {
  const title = fallbackTitle
  const code = errorCode(error)
  if (code && KNOWN_CODES[code]) return { title, body: t(KNOWN_CODES[code]) }
  if (error instanceof ApiError) {
    if (error.status === 404 || error.status === 405) return { title, body: t('errorNotAvailable') }
    if (error.status >= 500) return { title, body: t('errorServer') }
  }
  if (error instanceof TypeError) return { title, body: t('errorOffline') }
  return { title, body: t('tryAgain') }
}

function errorCode(error: unknown) {
  if (!error || typeof error !== 'object' || !('code' in error)) return undefined
  return typeof error.code === 'string' ? error.code : undefined
}
