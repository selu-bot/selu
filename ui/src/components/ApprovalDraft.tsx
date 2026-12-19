import { useEffect, useRef } from 'react'
import type { ApprovalDraft, ApprovalRecipient } from '../api'
import { t } from '../i18n'

/** What is wrong with a changed text, if anything: nothing to send, or longer than the skill takes. */
export function draftProblem(text: string, maxChars: number): 'empty' | 'too_long' | null {
  const length = [...text.trim()].length
  if (length === 0) return 'empty'
  return length > maxChars ? 'too_long' : null
}

/** The text to send along with a yes: only when the person really changed it. */
export function changedDraft(draft: ApprovalDraft | null | undefined, text: string | null): string | undefined {
  if (!draft || text === null) return undefined
  const mine = text.trim()
  return mine === draft.text.trim() ? undefined : mine
}

/** The line under the text field: how much room is left, or what has to change before it can be sent. */
export function draftHint(text: string, maxChars: number): string {
  const length = [...text.trim()].length
  if (length === 0) return t('draftEmpty')
  return length > maxChars ? t('draftTooLong').replace('{count}', String(length - maxChars)) : t('draftLeft').replace('{count}', String(maxChars - length))
}

/**
 * The text of something the Selu wants to send, with what it answers above
 * it. `editing` holds the person's own wording while they change it; `null`
 * shows the draft as it stands.
 */
export function ApprovalDraftView({ id, draft, recipient, editing, onChange, disabled, bare = false }: {
  id: string; draft: ApprovalDraft; recipient?: ApprovalRecipient | null; editing: string | null; onChange: (text: string) => void; disabled?: boolean
  /** Only the field: what it answers and the draft are already on screen. */
  bare?: boolean
}) {
  const field = useRef<HTMLTextAreaElement>(null)
  const isEditing = editing !== null
  // Whoever chose to edit is put straight into the text.
  useEffect(() => {
    if (!isEditing) return
    const area = field.current
    area?.focus()
    area?.setSelectionRange(area.value.length, area.value.length)
  }, [isEditing])
  const problem = editing === null ? null : draftProblem(editing, draft.max_chars)
  return <div className="approval-draft">
    {!bare && recipient?.name && <p className="approval-draft-to">{t('draftTo').replace('{name}', recipient.name)}</p>}
    {!bare && draft.answers && <figure className="approval-draft-answers"><figcaption>{t('draftAnswers')}</figcaption><blockquote>{draft.answers}</blockquote></figure>}
    {editing === null
      ? !bare && <figure className="approval-draft-text"><figcaption>{t('draftText')}</figcaption><p>{draft.text}</p></figure>
      : <div className="approval-draft-field">
        <label htmlFor={`draft-${id}`}>{bare && recipient?.name ? `${t('draftYours')} · ${t('draftTo').replace('{name}', recipient.name)}` : t('draftYours')}</label>
        <textarea id={`draft-${id}`} ref={field} value={editing} disabled={disabled} rows={3} aria-invalid={problem ? true : undefined} aria-describedby={`draft-hint-${id}`} onChange={(event) => onChange(event.target.value)} />
        <small id={`draft-hint-${id}`} className={problem ? 'is-problem' : undefined} role={problem ? 'alert' : undefined}>{draftHint(editing, draft.max_chars)}</small>
      </div>}
  </div>
}
