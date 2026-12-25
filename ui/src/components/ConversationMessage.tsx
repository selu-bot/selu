import { AudioLines, Check, ChevronDown, Copy, Download, FileText, Reply, ShieldCheck, ThumbsDown, ThumbsUp } from 'lucide-react'
import { useState, type ReactNode } from 'react'
import ReactMarkdown from 'react-markdown'
import remarkGfm from 'remark-gfm'
import type { Approval, Message, MessageAttachment, TurnRating } from '../api'
import { ApprovalDraftView, changedDraft, draftProblem } from './ApprovalDraft'
import { t } from '../i18n'
import { splitCardQuote } from '../shared/cardQuote'
import { formatInTimeZone } from '../shared/dateTime'
import { appPath } from '../shared/paths'
import { isStepMessage } from '../features/chat/stepFolding'
import { BrandMark } from './BrandMark'

const PHOTO_MIME_TYPES = new Set(['image/jpeg', 'image/png', 'image/gif', 'image/webp'])
const ATTACHMENT_CONTEXT_MARKER = '\n\nAttached image artifacts:\n'
const PHOTO_ONLY_CONTEXT = 'User sent image attachment(s) without accompanying text.'
/// Thumbs feedback is offered on the latest reply only, because the rating is
/// stored on the most recent turn and feeds the agent's behavioral lessons.
export type TurnFeedback = {
  rating: number | null
  busy: boolean
  onRate: (rating: TurnRating) => void
}

type ConversationMessageProps = {
  message: Message
  entering?: boolean
  feedback?: TurnFeedback
  language?: string
  timezone?: string
  /** Goes to the card the message is about. Left out when that card has no place to go to (any more). */
  onShowAbout?: () => void
}

/**
 * What a message says and the card it is about. The card is named by the
 * message's own fields; a message without them that ends in one quoted line
 * (stored before the fields existed, or sent by an app that has not been
 * updated) names it there.
 */
export function saidAndAbout(message: Message): { text: string; about: string | null } {
  const content = displayContent(message)
  if (message.about_card_id) return { text: content, about: message.about_card_title?.trim() || null }
  return message.role === 'user' ? splitCardQuote(content) : { text: content, about: null }
}

export function ConversationMessage({ message, entering = false, feedback, language = 'en', timezone = 'UTC', onShowAbout }: ConversationMessageProps) {
  // What the Selu did on the way is told by the steps line (`StepLines`), never as a message.
  if (message.role === 'system' || isStepMessage(message)) return null
  const photos = displayablePhotos(message.attachments)
  const files = displayableFiles(message.attachments)
  // What the person said about a card names the card in a line of its own.
  const said = saidAndAbout(message)
  const content = said.text
  const hasText = Boolean(content.trim())
  if (!hasText && !said.about && photos.length === 0 && files.length === 0) return null
  return <article className={`message-row is-${message.role}${photos.length || files.length ? ' has-attachments' : ''}${entering ? ' is-entering' : ''}`}>
    {message.role === 'assistant' && <div className="message-avatar"><BrandMark compact /></div>}
    <div className="message-content">
      <div className="message-meta">
        <span>{message.role === 'user' ? t('you') : 'Selu'}</span>
        <time dateTime={message.created_at}>{formatTime(message.created_at, language, timezone)}</time>
        {message.spoken && <AudioLines className="spoken-mark" role="img" aria-label={t('spoken')} />}
      </div>
      <PhotoAttachments photos={photos} />
      <FileAttachments files={files} />
      {(hasText || said.about) && <div className="message-surface">
        {said.about && (onShowAbout
          ? <button type="button" className="message-about is-link" aria-label={t('saidAbout').replace('{title}', said.about)} title={t('showAboutCard')} onClick={onShowAbout}><Reply aria-hidden="true" /><span>{said.about}</span></button>
          : <p className="message-about" aria-label={t('saidAbout').replace('{title}', said.about)}><Reply aria-hidden="true" /><span>{said.about}</span></p>)}
        {hasText && <Markdown>{content}</Markdown>}
      </div>}
      {message.role === 'assistant' && <div className="message-actions">
        {hasText && <CopyButton text={content} />}
        {feedback && <FeedbackButtons feedback={feedback} />}
      </div>}
    </div>
  </article>
}

function displayContent(message: Message) {
  if (message.role !== 'user' || !message.attachments?.length) return message.content
  const marker = message.content.indexOf(ATTACHMENT_CONTEXT_MARKER)
  if (marker < 0) return message.content
  const content = message.content.slice(0, marker)
  return content.startsWith(PHOTO_ONLY_CONTEXT) ? '' : content
}

type DisplayablePhoto = MessageAttachment & { src: string; persisted: boolean }

function displayablePhotos(attachments: Message['attachments']): DisplayablePhoto[] {
  if (!Array.isArray(attachments)) return []
  const photos: DisplayablePhoto[] = []
  for (const attachment of attachments) {
    if (!PHOTO_MIME_TYPES.has(attachment.mime_type) || !attachment.filename) continue
    if (attachment.artifact_id) {
      photos.push({ ...attachment, src: appPath(`/api/v1/artifacts/${encodeURIComponent(attachment.artifact_id)}`), persisted: true })
    } else if (attachment.preview_url?.startsWith(`data:${attachment.mime_type};base64,`)) {
      photos.push({ ...attachment, src: attachment.preview_url, persisted: false })
    }
  }
  return photos
}

function PhotoAttachments({ photos }: { photos: DisplayablePhoto[] }) {
  if (!photos.length) return null
  return <div className={`message-attachments${photos.length === 1 ? ' is-single' : ''}`} role="group" aria-label={t('photoAttachments')}>
    {photos.map((photo, index) => {
      const image = <img src={photo.src} alt={photo.filename} loading={photo.persisted ? 'lazy' : 'eager'} decoding="async" draggable={false} />
      return photo.persisted
        ? <a className="message-photo" href={photo.src} target="_blank" rel="noopener noreferrer" aria-label={`${t('openPhoto')}: ${photo.filename}`} key={`${photo.artifact_id}-${index}`}>{image}</a>
        : <span className="message-photo" key={`preview-${photo.filename}-${index}`}>{image}</span>
    })}
  </div>
}

type DisplayableFile = MessageAttachment & { src: string }

/**
 * Files on a message that are not pictures the chat shows in place (a PDF a
 * skill made, an attachment of a mail): each is a line to open or save it.
 * Only files the server keeps have an address; it serves them as downloads.
 */
function displayableFiles(attachments: Message['attachments']): DisplayableFile[] {
  if (!Array.isArray(attachments)) return []
  return attachments
    .filter((attachment) => attachment.artifact_id && attachment.filename && !PHOTO_MIME_TYPES.has(attachment.mime_type))
    .map((attachment) => ({ ...attachment, src: appPath(`/api/v1/artifacts/${encodeURIComponent(attachment.artifact_id!)}`) }))
}

export function fileSize(bytes: number | undefined) {
  if (!bytes || bytes < 0) return ''
  if (bytes < 1024) return `${bytes} B`
  if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`
}

function FileAttachments({ files }: { files: DisplayableFile[] }) {
  if (!files.length) return null
  return <ul className="message-files" aria-label={t('fileAttachments')}>
    {files.map((file, index) => <li key={`${file.artifact_id}-${index}`}>
      <a className="message-file" href={file.src} download={file.filename} aria-label={`${t('openFile')}: ${file.filename}`}>
        <FileText aria-hidden="true" />
        <span className="message-file-name">{file.filename}</span>
        <small>{fileSize(file.size_bytes)}</small>
        <Download aria-hidden="true" />
      </a>
    </li>)}
  </ul>
}

export function StreamingMessage({ parts, text }: { parts: string[], text: string }) {
  if (!parts.length && !text) return null
  return <article className="message-row is-assistant is-entering" aria-live="polite">
    <div className="message-avatar"><BrandMark compact /></div>
    <div className="message-content">
      <div className="message-meta"><span>Selu</span><span className="live-label"><i />{t('live')}</span></div>
      {parts.map((part, index) => <div className="message-surface" key={`${index}-${part.slice(0, 20)}`}><Markdown>{part}</Markdown></div>)}
      {text && <div className="message-surface is-streaming"><Markdown>{text}</Markdown><span className="stream-caret" aria-hidden="true" /></div>}
    </div>
  </article>
}

export function ApprovalCard({ approval, busy, onDecision, extra }: { approval: Approval; busy: boolean; /** `draft`: the person's own wording, when they changed the text before saying yes. */ onDecision: (approved: boolean, draft?: string) => void; /** A line of its own under the question, e.g. where it was asked. */ extra?: ReactNode }) {
  const draft = approval.draft ?? null
  // The person's own wording while they change the draft.
  const [editing, setEditing] = useState<string | null>(null)
  const blocked = draft !== null && editing !== null && draftProblem(editing, draft.max_chars) !== null
  return <section className="approval-card" aria-labelledby={`approval-${approval.approval_id}`}>
    <div className="approval-icon"><ShieldCheck aria-hidden="true" /></div>
    <div className="approval-copy">
      <span className="eyebrow">{t('approvalNeeded')}</span>
      <h2 id={`approval-${approval.approval_id}`}>{approval.message || approval.tool_name}</h2>
      {approval.message && <p>{approval.tool_name}</p>}
      {draft
        ? <ApprovalDraftView id={approval.approval_id} draft={draft} recipient={approval.recipient} editing={editing} onChange={setEditing} disabled={busy} />
        : approval.arguments !== undefined && <details>
          <summary>{t('approvalDetails')}<ChevronDown aria-hidden="true" /></summary>
          <pre>{JSON.stringify(approval.arguments, null, 2)}</pre>
        </details>}
      {extra}
      <div className="approval-actions">
        <button disabled={busy} onClick={() => onDecision(false)}>{t('deny')}</button>
        {draft && (editing === null
          ? <button disabled={busy} onClick={() => setEditing(draft.text)}>{t('draftEdit')}</button>
          : <button disabled={busy} onClick={() => setEditing(null)}>{t('draftKeep')}</button>)}
        <button className="is-primary" disabled={busy || blocked} onClick={() => onDecision(true, changedDraft(draft, editing))}>{draft ? t('draftSend') : t('allow')}</button>
      </div>
    </div>
  </section>
}

const REMARK_PLUGINS = [remarkGfm]

/**
 * Agent replies use GitHub-flavored Markdown: tables, strikethrough, task
 * lists and bare URLs. Tables get a scroll wrapper so a wide forecast or
 * comparison never stretches the message column on a phone.
 */
function Markdown({ children }: { children: string }) {
  return <ReactMarkdown remarkPlugins={REMARK_PLUGINS} components={{
    a: ({ href, children: label }) => <a href={href} target="_blank" rel="noopener noreferrer">{label}</a>,
    table: ({ children: rows }) => <div className="table-scroll"><table>{rows}</table></div>,
  }}>{children}</ReactMarkdown>
}

function CopyButton({ text }: { text: string }) {
  const [copied, setCopied] = useState(false)
  return <button className="message-action" onClick={async () => {
    await navigator.clipboard.writeText(text)
    setCopied(true)
    window.setTimeout(() => setCopied(false), 1400)
  }} aria-label={copied ? t('copied') : t('copy')}>
    {copied ? <Check /> : <Copy />}{copied ? t('copied') : t('copy')}
  </button>
}

function FeedbackButtons({ feedback }: { feedback: TurnFeedback }) {
  const options: { rating: TurnRating; label: string; Icon: typeof ThumbsUp }[] = [
    { rating: 1, label: t('helpful'), Icon: ThumbsUp },
    { rating: -1, label: t('notHelpful'), Icon: ThumbsDown },
  ]
  return <>
    {options.map(({ rating, label, Icon }) => {
      const selected = feedback.rating === rating
      return <button
        key={rating}
        className={`message-action${selected ? ' is-selected' : ''}`}
        aria-pressed={selected}
        aria-label={label}
        disabled={feedback.busy || selected}
        onClick={() => feedback.onRate(rating)}
      ><Icon />{label}</button>
    })}
  </>
}

function formatTime(value: string, language: string, timezone: string) {
  return formatInTimeZone(value, language, timezone, { hour: '2-digit', minute: '2-digit' })
}
