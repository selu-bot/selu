import { ArrowUp, AudioLines, CornerDownLeft, FileText, ImagePlus, LockKeyhole, Paperclip, Reply, Slash, X } from 'lucide-react'
import { FormEvent, KeyboardEvent, useEffect, useLayoutEffect, useRef, useState } from 'react'
import type { SlashCommand } from '../api'
import { t } from '../i18n'
import { useSeluIdentity } from './SeluIdentity'
import type { CardReply } from '../shared/cardQuote'
import { PHOTO_ACCEPT, type SelectedPhoto } from '../shared/photoUploads'
import { FILE_ACCEPT, fileStatus, filesUnderWay, type SelectedFile } from '../shared/fileUploads'
import { useFileDrop } from '../shared/useFileDrop'

type ComposerProps = {
  value: string
  disabled: boolean
  /** The Selu is working and nothing can be sent until it has answered. */
  busy: boolean
  /** The Selu is working and what is sent now reaches it while it works. */
  steering?: boolean
  commands: SlashCommand[]
  photos: SelectedPhoto[]
  supportsPhotoUploads: boolean
  /** PDFs on the message: on their way to the server, or there. */
  files?: SelectedFile[]
  /** This Selu takes PDFs: they can be chosen, dropped onto the page and pasted. */
  supportsFileUploads?: boolean
  photoSelectionBusy?: boolean
  onChange: (value: string) => void
  /** What was chosen, dropped or pasted: photos, and PDFs where this Selu takes them. */
  onAddPhotos: (files: File[]) => void
  onRemovePhoto: (id: string) => void
  onRemoveFile?: (id: string) => void
  onSend: () => void
  /** Start a voice conversation here. Only given when this Selu holds voice conversations itself: without it there is no voice control at all. */
  onTalk?: () => void
  /** The card being answered: named above the field until it is sent or given up. */
  reply?: CardReply | null
  onCancelReply?: () => void
}

export function Composer({ value, disabled, busy, steering = false, commands, photos, supportsPhotoUploads, files = NO_FILES, supportsFileUploads = false, photoSelectionBusy = false, onChange, onAddPhotos, onRemovePhoto, onRemoveFile, onSend, onTalk, reply = null, onCancelReply }: ComposerProps) {
  const field = useRef<HTMLTextAreaElement>(null)
  const name = useSeluIdentity().name
  const placeholder = t('placeholder').replace('{name}', name)
  const [highlight, setHighlight] = useState(0)
  const [dismissed, setDismissed] = useState(false)
  // Grow with the draft in browsers without `field-sizing: content` (Safari).
  // The CSS max-height caps it, after which the textarea scrolls.
  useLayoutEffect(() => {
    const node = field.current
    if (!node) return
    node.style.height = '38px'
    node.style.height = `${Math.max(38, node.scrollHeight)}px`
  }, [value])

  const suggestions = dismissed ? [] : matchCommands(commands, value)
  const hinted = argumentHint(commands, value)
  useEffect(() => { setHighlight(0); setDismissed(false) }, [value])

  // A message waits for a file that is still on its way.
  const canSend = Boolean(value.trim() || photos.length || files.length) && !filesUnderWay(files)
  const takesFiles = supportsPhotoUploads || supportsFileUploads
  const dragging = useFileDrop(onAddPhotos, takesFiles && !disabled)

  const choose = (command: SlashCommand) => {
    onChange(command.command)
    field.current?.focus()
  }
  const submit = (event?: FormEvent) => {
    event?.preventDefault()
    if (!disabled && canSend) onSend()
  }
  const keyDown = (event: KeyboardEvent<HTMLTextAreaElement>) => {
    if (suggestions.length) {
      if (event.key === 'ArrowDown') { event.preventDefault(); setHighlight((highlight + 1) % suggestions.length); return }
      if (event.key === 'ArrowUp') { event.preventDefault(); setHighlight((highlight + suggestions.length - 1) % suggestions.length); return }
      if (event.key === 'Enter' || event.key === 'Tab') { event.preventDefault(); choose(suggestions[highlight]); return }
      if (event.key === 'Escape') { event.preventDefault(); setDismissed(true); return }
    }
    if (event.key === 'Enter' && !event.shiftKey) {
      event.preventDefault()
      submit()
    }
  }
  // The way out of answering a card. The field keeps the keyboard.
  const cancelReply = () => { onCancelReply?.(); field.current?.focus() }
  const menuOpen = suggestions.length > 0

  return <div className="composer-wrap" onKeyDown={(event) => { if (backsOutOfReply(event, reply !== null)) { event.preventDefault(); cancelReply() } }}>
    {reply && <ReplyBar reply={reply} name={name} onClose={cancelReply} />}
    <form className="composer" onSubmit={submit}>
      {dragging && <div className="file-drop-hint" role="status">{supportsFileUploads ? t('dropFilesHere') : t('dropPhotosHere')}</div>}
      <PhotoPreviewStrip photos={photos} disabled={disabled} onRemove={onRemovePhoto} />
      <FileChipStrip files={files} disabled={disabled} onRemove={(id) => onRemoveFile?.(id)} />
      {takesFiles && <PhotoPickerButton
        className="composer-tool photo-picker-button"
        disabled={disabled || photoSelectionBusy}
        withFiles={supportsFileUploads}
        onSelect={onAddPhotos}
      />}
      {commands.length > 0 && <button
        type="button"
        className="composer-tool"
        aria-label={t('commands')}
        title={t('commands')}
        disabled={disabled}
        onClick={() => { onChange('/'); field.current?.focus() }}
      ><Slash /></button>}
      <textarea
        ref={field}
        rows={1}
        value={value}
        onChange={(event) => onChange(event.target.value)}
        onKeyDown={keyDown}
        onPaste={(event) => {
          // A picture or a PDF that was copied: it joins the message. Text is pasted as ever.
          const pasted = Array.from(event.clipboardData?.files ?? [])
          if (pasted.length && takesFiles) { event.preventDefault(); onAddPhotos(pasted) }
        }}
        placeholder={busy ? t('waitForReply') : steering ? t('steerPlaceholder').replace('{name}', name) : placeholder}
        aria-label={placeholder}
        aria-autocomplete="list"
        aria-controls="command-menu"
        aria-expanded={menuOpen}
        aria-activedescendant={menuOpen ? `command-option-${highlight}` : undefined}
        aria-describedby={reply ? REPLY_BAR_WORDS_ID : undefined}
        disabled={disabled}
      />
      {onTalk && <button type="button" className="composer-tool is-voice" aria-label={t('startTalking')} title={t('startTalking')} disabled={disabled} onClick={onTalk}><AudioLines aria-hidden="true" /></button>}
      <button className="send-button" disabled={disabled || !canSend} aria-label={steering ? t('sendMeanwhile').replace('{name}', name) : t('send')} title={steering ? t('sendMeanwhile').replace('{name}', name) : undefined}>
        <ArrowUp />
      </button>
      <div className="composer-glow" aria-hidden="true" />
      {menuOpen && <div className="command-menu" role="listbox" id="command-menu" aria-label={t('commands')}>
        {suggestions.map((command, index) => <button
          type="button"
          role="option"
          key={command.label}
          id={`command-option-${index}`}
          aria-selected={index === highlight}
          onMouseDown={(event) => event.preventDefault()}
          onMouseEnter={() => setHighlight(index)}
          onClick={() => choose(command)}
        >
          <code>{command.label}{command.argument_hint && <em> &lt;{command.argument_hint}&gt;</em>}</code>
          <span>{command.description}</span>
        </button>)}
      </div>}
      {!menuOpen && hinted && <div className="command-hint" aria-live="polite">
        <code>{hinted.label}</code><span>&lt;{hinted.argument_hint}&gt;</span><span>· {hinted.description}</span>
      </div>}
    </form>
    <div className="composer-note">
      <span><CornerDownLeft />{t('sendHint')}</span>
      {commands.length > 0 && <span><Slash />{t('commandsHint')}</span>}
      <span><LockKeyhole />{t('privateByDesign')}</span>
    </div>
  </div>
}

const REPLY_BAR_WORDS_ID = 'reply-bar-words'

/**
 * Escape gives up answering a card — unless the key was already used for
 * something nearer, like closing the list of commands.
 */
export function backsOutOfReply(event: { key: string; defaultPrevented: boolean }, replying: boolean): boolean {
  return replying && event.key === 'Escape' && !event.defaultPrevented
}

/**
 * What stands on the composer while a card is being answered: which card,
 * what happens with what is typed — it goes to the Selu, about this card,
 * and to nobody else — and the way out.
 */
export function ReplyBar({ reply, name, onClose }: { reply: CardReply; name: string; onClose: () => void }) {
  return <div className="reply-bar">
    <Reply className="reply-bar-icon" aria-hidden="true" />
    <p className="reply-bar-words" id={REPLY_BAR_WORDS_ID} role="status">
      <span className="reply-bar-label">{t('replyAnswering')}</span>
      <strong>{reply.title}</strong>
      <small>{t('replyExplanation').replace('{name}', name)}</small>
    </p>
    <button type="button" className="reply-bar-close" aria-label={t('replyCancel')} title={t('replyCancel')} onClick={onClose}><X aria-hidden="true" /></button>
  </div>
}

const NO_FILES: SelectedFile[] = []

/** The button that opens the file chooser: for photos, and for PDFs too where `withFiles`. */
export function PhotoPickerButton({ className, disabled, withFiles = false, onSelect }: { className: string; disabled: boolean; withFiles?: boolean; onSelect: (files: File[]) => void }) {
  const input = useRef<HTMLInputElement>(null)
  const label = withFiles ? t('addPhotosOrFiles') : t('addPhotos')
  return <>
    <input
      ref={input}
      className="photo-input"
      type="file"
      accept={withFiles ? FILE_ACCEPT : PHOTO_ACCEPT}
      multiple
      disabled={disabled}
      onChange={(event) => {
        const files = Array.from(event.currentTarget.files ?? [])
        event.currentTarget.value = ''
        if (files.length) onSelect(files)
      }}
    />
    <button
      type="button"
      className={className}
      aria-label={label}
      title={label}
      disabled={disabled}
      onClick={() => input.current?.click()}
    >{withFiles ? <Paperclip /> : <ImagePlus />}</button>
  </>
}

/** The PDFs on a message that is being written: name, pages and size, or how far the file is. */
export function FileChipStrip({ files, disabled, onRemove }: { files: SelectedFile[]; disabled: boolean; onRemove: (id: string) => void }) {
  if (!files.length) return null
  return <ul className="file-chip-strip" aria-label={t('selectedFiles')}>
    {files.map((file) => {
      const underWay = file.progress !== null
      return <li className={`file-chip${underWay ? ' is-uploading' : ''}`} key={file.id}>
        <FileText aria-hidden="true" />
        <span className="file-chip-words">
          <span className="file-chip-name" title={file.filename}>{file.filename}</span>
          <small role={underWay ? 'status' : undefined}>{fileStatus(file)}</small>
        </span>
        {underWay && <progress className="file-chip-progress" max={1} value={file.progress ?? 0} aria-label={`${t('fileUploadProgress')}: ${file.filename}`} />}
        <button
          type="button"
          className="file-chip-remove"
          aria-label={`${t('removeFile')}: ${file.filename}`}
          title={t('removeFile')}
          disabled={disabled}
          onClick={() => onRemove(file.id)}
        ><X aria-hidden="true" /></button>
      </li>
    })}
  </ul>
}

export function PhotoPreviewStrip({ photos, disabled, onRemove }: { photos: SelectedPhoto[]; disabled: boolean; onRemove: (id: string) => void }) {
  if (!photos.length) return null
  return <div className="photo-preview-strip" role="list" aria-label={t('selectedPhotos')}>
    {photos.map((photo) => <div className="photo-preview" role="listitem" key={photo.id}>
      <img src={photo.preview_url} alt={photo.filename} />
      <button
        type="button"
        className="photo-preview-remove"
        aria-label={`${t('removePhoto')}: ${photo.filename}`}
        title={t('removePhoto')}
        disabled={disabled}
        onClick={() => onRemove(photo.id)}
      ><X /></button>
    </div>)}
  </div>
}

/** Commands whose label extends what the user has typed so far. */
function matchCommands(commands: SlashCommand[], value: string) {
  if (!value.startsWith('/') || value.includes('\n')) return []
  const typed = value.trimEnd().toLowerCase()
  return commands.filter((command) => {
    const label = command.label.toLowerCase()
    return label.startsWith(typed) && label !== typed && command.command.toLowerCase() !== value.toLowerCase()
  })
}

/** The command the draft has completed, when it still expects an argument. */
function argumentHint(commands: SlashCommand[], value: string) {
  const lower = value.toLowerCase()
  return commands.find((command) => command.argument_hint
    && (lower.startsWith(command.command.toLowerCase()) || lower.trimEnd() === command.label.toLowerCase())) ?? null
}
