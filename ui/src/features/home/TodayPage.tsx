import { useEffect, useMemo, useState, type FormEvent, type ReactNode } from 'react'
import { useInfiniteQuery, useMutation, useQueryClient } from '@tanstack/react-query'
import { Link, useNavigate } from '@tanstack/react-router'
import { ArrowUp, Bookmark, ChevronRight, Clock3, Menu, MessageCircle, Search, Sparkles } from 'lucide-react'
import { api, type Conversation, type Message, type PhotoUpload, type Snapshot } from '../../api'
import { BrandMark } from '../../components/BrandMark'
import { SaveTopicDialog } from '../../components/ConversationActions'
import { FileChipStrip, PhotoPickerButton, PhotoPreviewStrip } from '../../components/Composer'
import { defineTranslations, getLanguage, t, useLanguage, useTranslations } from '../../i18n'
import { useNotices, useQueryErrorNotice } from '../../notices'
import { createClientId } from '../../shared/clientId'
import { dateKeyInTimeZone, formatInTimeZone } from '../../shared/dateTime'
import { dedupeConversations, removeConversation, replaceConversation, type ConversationPages } from '../../shared/conversations'
import { photoUploadPayload, preparePhotoFiles, type SelectedPhoto } from '../../shared/photoUploads'
import { failedSendQueryKey, type RetryableSend } from '../../shared/sendRetry'
import { FileSelectionError, fileIds, fileLimits, optimisticFiles, sortChosen, type SelectedFile } from '../../shared/fileUploads'
import { useFileDrafts } from '../../shared/useFileDrafts'
import { useFileDrop } from '../../shared/useFileDrop'
import { navigateWithTransition } from '../../shared/transitions'
import { SeluIdentityProvider } from '../../components/SeluIdentity'
import { useAppChrome } from '../shell/useAppChrome'
import { ForYou } from './ForYou'

const messages = defineTranslations(
  {
    conversations: 'Conversations',
    search: 'Find a conversation',
    saved: 'Saved',
    savedOn: 'Showing saved conversations only',
    savedOff: 'Showing every conversation',
    todayHeading: 'Today',
    yesterdayHeading: 'Yesterday',
    nothingYet: 'No conversations yet. Ask Selu something below to start one.',
    nothingSaved: 'Nothing saved yet. Save a conversation and it stays here.',
    nothingMatches: 'No conversation matches that. Try another word, or show older conversations.',
    showOlder: 'Show older conversations',
  },
  {
    conversations: 'Unterhaltungen',
    search: 'Unterhaltung finden',
    saved: 'Gespeichert',
    savedOn: 'Nur gespeicherte Unterhaltungen werden angezeigt',
    savedOff: 'Alle Unterhaltungen werden angezeigt',
    todayHeading: 'Heute',
    yesterdayHeading: 'Gestern',
    nothingYet: 'Noch keine Unterhaltungen. Frag Selu unten etwas, um eine zu beginnen.',
    nothingSaved: 'Noch nichts gespeichert. Speichere eine Unterhaltung, dann bleibt sie hier.',
    nothingMatches: 'Dazu passt keine Unterhaltung. Versuche ein anderes Wort oder zeige ältere Unterhaltungen.',
    showOlder: 'Ältere Unterhaltungen anzeigen',
  },
)

type StartConversationDependencies = {
  text: string
  attachments?: PhotoUpload[]
  optimisticAttachments?: Message['attachments']
  create: () => Promise<Conversation>
  send: (id: string, text: string, messageId: string, attachments?: PhotoUpload[]) => Promise<unknown>
  /**
   * PDFs that go with the message. They need the conversation first, so
   * they are sent to it before anything is shown; what comes back is how
   * the message names and shows them. A file that cannot be taken ends it
   * here: the person stays where they are, and `discard` lets go of the
   * conversation nobody saw.
   */
  uploadFiles?: (conversationId: string) => Promise<SelectedFile[]>
  sendWithFiles?: (id: string, text: string, messageId: string, attachments: PhotoUpload[], fileIds: string[]) => Promise<unknown>
  discard?: (conversationId: string) => Promise<unknown>
  onSendErrorWithFiles?: (conversation: Conversation, messageId: string, files: SelectedFile[]) => void
  showOptimistically: (conversation: Conversation, message: Message) => void
  navigate: (conversationId: string) => void | Promise<void>
  onSendError?: (conversation: Conversation, messageId: string) => void
  messageId?: () => string
}

export async function startHomeConversation(input: StartConversationDependencies) {
  const messageId = input.messageId?.() ?? createClientId()
  const conversation = await input.create()
  let files: SelectedFile[] = []
  if (input.uploadFiles) {
    try {
      files = await input.uploadFiles(conversation.id)
    } catch (error) {
      await input.discard?.(conversation.id).catch(() => undefined)
      throw error
    }
  }
  const ids = fileIds(files)
  const message: Message = {
    id: messageId,
    role: 'user',
    content: input.text,
    created_at: new Date().toISOString(),
    compacted: false,
    attachments: files.length ? [...(input.optimisticAttachments ?? []), ...optimisticFiles(files)] : input.optimisticAttachments,
  }
  input.showOptimistically(conversation, message)
  const sending = ids.length && input.sendWithFiles
    ? input.sendWithFiles(conversation.id, input.text, message.id, input.attachments ?? [], ids)
    : input.send(conversation.id, input.text, message.id, input.attachments ?? [])
  const sendResult = sending.then(
    () => ({ ok: true as const }),
    (error: unknown) => ({ ok: false as const, error }),
  )
  await input.navigate(conversation.id)
  const result = await sendResult
  if (!result.ok) {
    if (files.length && input.onSendErrorWithFiles) input.onSendErrorWithFiles(conversation, messageId, files)
    else input.onSendError?.(conversation, messageId)
    throw result.error
  }
  return conversation
}

export function TodayPage() {
  useLanguage()
  const copy = useTranslations(messages)
  const cache = useQueryClient()
  const navigate = useNavigate()
  const notices = useNotices()
  const [draft, setDraft] = useState('')
  const [photos, setPhotos] = useState<SelectedPhoto[]>([])
  const [photoSelectionBusy, setPhotoSelectionBusy] = useState(false)
  const [saveTarget, setSaveTarget] = useState<Conversation | null>(null)
  const [now, setNow] = useState(Date.now)
  const { navigation, navCollapsed, openMobileNavigation, session, persona } = useAppChrome('today')
  const [savedOnly, setSavedOnly] = useState(false)
  const [search, setSearch] = useState('')
  // The Saved filter asks the server, so it pages correctly however many
  // conversations there are.
  const conversations = useInfiniteQuery({
    queryKey: savedOnly ? SAVED_KEY : ALL_KEY,
    queryFn: ({ pageParam }) => api.listConversations(pageParam || undefined, savedOnly ? true : undefined),
    initialPageParam: '',
    getNextPageParam: (lastPage) => lastPage.next_cursor ?? undefined,
  })
  useQueryErrorNotice(conversations.error)
  const timezone = session.data?.timezone ?? 'UTC'
  // There is no conversation yet: PDFs wait here and go to it when the message starts one.
  const takesFiles = session.data?.supports_file_uploads === true
  const fileDrafts = useFileDrafts(null, fileLimits(session.data))
  const files = fileDrafts.files
  const items = useMemo(
    () => filterConversations(dedupeConversations(conversations.data?.pages.flatMap((page) => page.conversations) ?? []), search),
    [conversations.data, search],
  )
  const days = useMemo(() => groupConversationsByDay(items, timezone), [items, timezone])

  useEffect(() => {
    const timer = window.setInterval(() => setNow(Date.now()), 60_000)
    return () => window.clearInterval(timer)
  }, [])

  const start = useMutation({
    mutationFn: ({ text, selectedPhotos }: { text: string; selectedPhotos: SelectedPhoto[] }) => startHomeConversation({
      text,
      attachments: photoUploadPayload(selectedPhotos),
      optimisticAttachments: selectedPhotos.map(({ filename, mime_type, preview_url, size_bytes }) => ({ filename, mime_type, preview_url, size_bytes })),
      create: api.createConversation,
      send: api.send,
      ...(files.length ? {
        uploadFiles: fileDrafts.sendWaiting,
        sendWithFiles: (id: string, words: string, messageId: string, attachments: PhotoUpload[], ids: string[]) => api.send(id, words, messageId, attachments, null, ids),
        discard: api.deleteConversation,
        onSendErrorWithFiles: (conversation: Conversation, messageId: string, sent: SelectedFile[]) => {
          const retry: RetryableSend = { text, messageId, photos: selectedPhotos, files: sent }
          cache.setQueryData(failedSendQueryKey(conversation.id), retry)
        },
      } : {}),
      // Keep the provisional conversation out of list caches. Chat still gets
      // the immediate optimistic message while send acceptance is pending.
      showOptimistically: (conversation, message) => {
        cache.setQueryData<Snapshot>(['conversation', conversation.id], {
          conversation, messages: [message], runs: [], pending_approval: null, latest_turn_rating: null, event_cursor: 0,
        })
      },
      navigate: (conversationId) => navigateWithTransition(() => navigate({ to: '/app/conversations/$conversationId', params: { conversationId } })),
      onSendError: (conversation, messageId) => {
        const retry: RetryableSend = { text, messageId, photos: selectedPhotos }
        cache.setQueryData(failedSendQueryKey(conversation.id), retry)
      },
    }),
    onSuccess: () => {
      setDraft('')
      setPhotos([])
      fileDrafts.clear()
      void cache.invalidateQueries({ queryKey: ALL_KEY })
    },
    onError: (error) => notices.error(error, t('messageNotSent')),
    onSettled: (_data) => {
      const id = _data?.id
      if (id) void cache.invalidateQueries({ queryKey: ['conversation', id] })
    },
  })
  const showSaved = (conversation: Conversation) => {
    cache.setQueryData<ConversationPages>(ALL_KEY, (old) => replaceConversation(old, conversation))
    cache.setQueryData<Snapshot>(['conversation', conversation.id], (old) => old ? { ...old, conversation } : old)
    void cache.invalidateQueries({ queryKey: SAVED_KEY })
  }
  const saveTopic = useMutation({
    mutationFn: ({ conversation, title }: { conversation: Conversation; title: string }) => api.setConversationSaved(conversation.id, true, title),
    onSuccess: (conversation) => {
      showSaved(conversation)
      setSaveTarget(null)
      notices.success(t('topicSaved'), conversation.title ?? undefined)
    },
    onError: (error) => notices.error(error),
  })
  const unsaveTopic = useMutation({
    mutationFn: (conversation: Conversation) => api.setConversationSaved(conversation.id, false),
    onSuccess: (conversation) => {
      // It leaves the Saved list at once and stays in the full list.
      cache.setQueryData<ConversationPages>(SAVED_KEY, (old) => removeConversation(old, conversation.id))
      showSaved(conversation)
      notices.success(t('topicRemoved'), conversation.title ?? undefined)
    },
    onError: (error) => notices.error(error),
  })
  const addPhotos = async (chosen: File[]) => {
    const { photos: pictures, pdfs, others } = sortChosen(chosen)
    if (others.length || (pdfs.length && !takesFiles)) notices.error(new FileSelectionError('conversation.file_unsupported'), t('filesNotAdded'))
    if (takesFiles) fileDrafts.add(pdfs)
    if (!pictures.length) return
    setPhotoSelectionBusy(true)
    try {
      const prepared = await preparePhotoFiles(pictures, photos)
      setPhotos((current) => [...current, ...prepared])
    } catch (error) {
      notices.error(error, t('photosNotAdded'))
    } finally {
      setPhotoSelectionBusy(false)
    }
  }
  const submit = (event: FormEvent) => {
    event.preventDefault()
    const text = draft.trim()
    if ((text || photos.length > 0 || files.length > 0) && !start.isPending) start.mutate({ text, selectedPhotos: photos })
  }
  const takesPhotos = session.data?.supports_photo_uploads === true
  const dragging = useFileDrop((dropped) => void addPhotos(dropped), (takesPhotos || takesFiles) && !start.isPending)
  const name = session.data?.display_name?.trim().split(/\s+/)[0]

  const askPlaceholder = t('homePlaceholder').replace('{name}', persona.data?.name?.trim() || 'Selu')
  return <SeluIdentityProvider name={persona.data?.name} look={persona.data?.look}><main className={`home-shell${navCollapsed ? ' nav-collapsed' : ''}`}>
    {navigation}
    <section className="home-page">
      <header className="home-topbar">
        <button className="icon-button mobile-menu" onClick={openMobileNavigation} aria-label={t('openNavigation')}><Menu /></button>
        <BrandMark compact />
        <time className="today-date" dateTime={dateKeyInTimeZone(now, timezone)}>{formatDayHeading(now, timezone)}</time>
      </header>
      <div className="home-scroll">
        <div className="home-content today-content">
          <ForYou timezone={timezone}
            onReply={(cardId) => void navigate({ to: '/app/selu', search: { card: cardId, reply: true } })}
            onShow={(cardId) => void navigate({ to: '/app/selu', search: { card: cardId } })} />
          <section className="today-timeline dayline" aria-labelledby="today-timeline-title">
            <header className="today-section-heading">
              <div className="today-heading-copy">
                <span className="eyebrow">{t('today')}</span>
                <h1 id="today-timeline-title">{copy.conversations}</h1>
                <p>{name ? t('homeGreeting').replace('{name}', name) : t('homeGreetingFallback')}</p>
              </div>
            </header>
            <div className="today-tools">
              <label className="archive-search">
                <Search aria-hidden="true" />
                <span className="sr-only">{copy.search}</span>
                <input type="search" value={search} onChange={(event) => setSearch(event.target.value)} placeholder={copy.search} />
              </label>
              <button type="button" className={`saved-filter${savedOnly ? ' is-on' : ''}`} aria-pressed={savedOnly} title={savedOnly ? copy.savedOn : copy.savedOff} onClick={() => setSavedOnly(!savedOnly)}>
                <Bookmark aria-hidden="true" />{copy.saved}
              </button>
            </div>
            <div className="archive-groups" aria-busy={conversations.isLoading || undefined}>
              {days.map((day) => <section key={day.key} className="archive-day">
                <h2>{dayLabel(day.key, day.anchor, now, timezone, copy)}</h2>
                <div className="timeline-list dayline-list">
                  {day.items.map((item) => <TimelineEntry
                    key={item.id}
                    conversation={item}
                    timezone={timezone}
                    onSave={() => setSaveTarget(item)}
                    onUnsave={() => unsaveTopic.mutate(item)}
                  />)}
                </div>
              </section>)}
              {conversations.isSuccess && days.length === 0 && <div className="timeline-list dayline-list">
                <DaylineEmpty icon={savedOnly ? <Bookmark /> : <Clock3 />} label={search.trim() ? copy.nothingMatches : savedOnly ? copy.nothingSaved : copy.nothingYet} />
              </div>}
            </div>
            {conversations.hasNextPage && <button className="load-more archive-load-more" onClick={() => void conversations.fetchNextPage()} disabled={conversations.isFetchingNextPage}>
              {conversations.isFetchingNextPage ? t('loadingMore') : copy.showOlder}
            </button>}
          </section>
        </div>
      </div>
      <footer className="home-quick-compose" aria-label={askPlaceholder}>
        <form className="home-composer" onSubmit={submit}>
          {dragging && <div className="file-drop-hint" role="status">{takesFiles ? t('dropFilesHere') : t('dropPhotosHere')}</div>}
          <PhotoPreviewStrip photos={photos} disabled={start.isPending} onRemove={(id) => setPhotos((current) => current.filter((photo) => photo.id !== id))} />
          <FileChipStrip files={files} disabled={start.isPending} onRemove={fileDrafts.remove} />
          <div className="home-composer-tools">
            <Sparkles aria-hidden="true" />
            {(takesPhotos || takesFiles) && <PhotoPickerButton
              className="home-photo-picker"
              disabled={start.isPending || photoSelectionBusy}
              withFiles={takesFiles}
              onSelect={(files) => void addPhotos(files)}
            />}
          </div>
          <textarea rows={1} value={draft} onChange={(event) => setDraft(event.target.value)} onKeyDown={(event) => {
            if (event.key === 'Enter' && !event.shiftKey) { event.preventDefault(); event.currentTarget.form?.requestSubmit() }
          }} placeholder={askPlaceholder} aria-label={askPlaceholder} disabled={start.isPending} />
          <button className="home-send-button" disabled={(!draft.trim() && photos.length === 0 && files.length === 0) || start.isPending} aria-label={t('send')}><ArrowUp /></button>
        </form>
        <span className="home-composer-hint">{t('homeComposerHint')}</span>
      </footer>
    </section>
    {saveTarget && <SaveTopicDialog
      initialTitle={saveTarget.title ?? topicNameFallback(saveTarget)}
      busy={saveTopic.isPending}
      onCancel={() => setSaveTarget(null)}
      onSave={(title) => saveTopic.mutate({ conversation: saveTarget, title })}
    />}
  </main></SeluIdentityProvider>
}

export function canSaveTopic(conversation: Conversation) {
  return conversation.can_save ?? true
}

export function TimelineEntry({ conversation, timezone, onSave, onUnsave }: { conversation: Conversation; timezone: string; onSave?: () => void; onUnsave?: () => void }) {
  const canSave = canSaveTopic(conversation)
  return <article className="timeline-entry">
    <time className="timeline-time" dateTime={conversation.last_activity_at}>{formatTime(conversation.last_activity_at, timezone)}</time>
    <span className="timeline-rail" aria-hidden="true"><i><MessageCircle /></i></span>
    <Link to="/app/conversations/$conversationId" params={{ conversationId: conversation.id }} className="timeline-copy" aria-label={`${t('openConversation')}: ${conversation.title ?? t('newConversation')}`}>
      <span className="timeline-meta">
        {conversation.saved_at && <small className="is-saved-state"><Bookmark aria-hidden="true" />{t('savedTopic')}</small>}
        {conversation.active_run_id && <small className="is-live">{t('working')}</small>}
      </span>
      <strong>{conversation.title ?? t('newConversation')}</strong>
      {conversation.preview && <p>{conversation.preview}</p>}
      <ChevronRight className="timeline-open-cue" aria-hidden="true" />
    </Link>
    {canSave && !conversation.saved_at && onSave && <button className="topic-action" type="button" onClick={onSave}><Bookmark aria-hidden="true" />{t('saveTopic')}</button>}
    {canSave && conversation.saved_at && onUnsave && <button className="topic-action is-saved" type="button" onClick={onUnsave}><Bookmark aria-hidden="true" />{t('unsaveTopic')}</button>}
  </article>
}

function DaylineEmpty({ icon, label }: { icon: ReactNode; label: string }) {
  return <div className="dayline-empty">
    <span className="timeline-time" aria-hidden="true" />
    <span className="timeline-rail" aria-hidden="true"><i>{icon}</i></span>
    <p>{label}</p>
  </div>
}

const ALL_KEY = ['conversations'] as const
const SAVED_KEY = ['conversations', 'saved'] as const

/** Narrows the loaded conversations to those whose title, preview or channel contains the words typed. */
export function filterConversations(items: Conversation[], search: string) {
  const term = search.trim().toLocaleLowerCase()
  if (!term) return items
  return items.filter((item) => [item.title, item.preview, item.channel_name].some((value) => value?.toLocaleLowerCase().includes(term)))
}

export type ConversationDay = { key: string; anchor: string; items: Conversation[] }

/** The dayline: conversations by the day of their last activity in the person's timezone, newest first. */
export function groupConversationsByDay(items: Conversation[], timezone: string): ConversationDay[] {
  const groups = new Map<string, ConversationDay>()
  for (const item of items) {
    const key = dateKeyInTimeZone(item.last_activity_at, timezone)
    if (!key) continue
    const group = groups.get(key) ?? { key, anchor: item.last_activity_at, items: [] }
    group.items.push(item)
    groups.set(key, group)
  }
  const newestFirst = (left: Conversation, right: Conversation) => new Date(right.last_activity_at).valueOf() - new Date(left.last_activity_at).valueOf()
  return [...groups.values()]
    .sort((left, right) => right.key.localeCompare(left.key))
    .map((group) => ({ ...group, items: group.items.sort(newestFirst) }))
}

function dayLabel(key: string, anchor: string, now: number, timezone: string, copy: { todayHeading: string; yesterdayHeading: string }) {
  if (key === dateKeyInTimeZone(now, timezone)) return copy.todayHeading
  if (key === dateKeyInTimeZone(now - 86_400_000, timezone)) return copy.yesterdayHeading
  return formatDayHeading(anchor, timezone)
}

function selectedLocale() {
  return getLanguage() === 'de' ? 'de-DE' : 'en-US'
}

export function formatDayHeading(value: string | number | Date, timezone: string) {
  return formatInTimeZone(value, selectedLocale(), timezone, { weekday: 'long', month: 'long', day: 'numeric' })
}

function formatTime(value: string, timezone: string) {
  return formatInTimeZone(value, selectedLocale(), timezone, { hour: 'numeric', minute: '2-digit' })
}

function topicNameFallback(conversation: Conversation) {
  const preview = conversation.preview?.trim()
  if (!preview) return t('newConversation')
  return preview.length > 60 ? `${preview.slice(0, 57)}…` : preview
}
