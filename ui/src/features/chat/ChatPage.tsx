import { useEffect, useMemo, useRef, useState } from 'react'
import { AudioLines, Menu, Sparkles } from 'lucide-react'
import { useInfiniteQuery, useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { useNavigate } from '@tanstack/react-router'
import { api, type Snapshot } from '../../api'
import { defineTranslations, t, useTranslations } from '../../i18n'
import { describeError, useNotices, useQueryErrorNotice } from '../../notices'
import { MobileBackButton } from '../../components/AppNavigation'
import { BrandMark } from '../../components/BrandMark'
import { ConversationList } from '../../components/ConversationList'
import { ConversationMenu, DeleteConversationDialog, RenameConversationDialog } from '../../components/ConversationActions'
import { dedupeConversations, prependConversation, removeConversation, replaceConversation, type ConversationPages } from '../../shared/conversations'
import { SeluIdentityProvider } from '../../components/SeluIdentity'
import { useAppChrome } from '../shell/useAppChrome'
import { ConversationThreadView } from './ConversationThreadView'
import { useConversationThread } from './useConversationThread'
import { VoiceBar } from '../voice/VoiceBar'
import { useVoice } from '../voice/VoiceProvider'

const messages = defineTranslations({
  connectionGone: 'This conversation was held over a connection that is no longer there. You can still read it.',
}, {
  connectionGone: 'Diese Unterhaltung lief über eine Verbindung, die es nicht mehr gibt. Du kannst sie weiterhin lesen.',
})

/**
 * Whether a conversation can only be read: it was held over a connection that
 * no longer exists. Only a `web` one is written into; one that does not say
 * what it is (not loaded yet) keeps the composer.
 */
export function isReadOnly(channelKind: string | null | undefined): boolean {
  return Boolean(channelKind) && channelKind !== 'web'
}

type ConversationDialog = { kind: 'rename' } | { kind: 'delete' } | null

export function ChatPage({ conversationId }: { conversationId: string | null }) {
  const cache = useQueryClient()
  const navigate = useNavigate()
  const notices = useNotices()
  const copy = useTranslations(messages)
  const [mobileConversation, setMobileConversation] = useState(Boolean(conversationId))
  const { navigation, navCollapsed, language, openMobileNavigation, session, persona } = useAppChrome('today')
  const [dialog, setDialogState] = useState<ConversationDialog>(null)
  useEffect(() => setMobileConversation(Boolean(conversationId)), [conversationId])
  const conversations = useInfiniteQuery({
    queryKey: ['conversations'],
    queryFn: ({ pageParam }) => api.listConversations(pageParam || undefined),
    initialPageParam: '',
    getNextPageParam: (lastPage) => lastPage.next_cursor ?? undefined,
  })
  const conversationItems = useMemo(() => dedupeConversations(conversations.data?.pages.flatMap((page) => page.conversations) ?? []), [conversations.data])
  const commands = useQuery({ queryKey: ['commands', language], queryFn: () => api.commands(language), staleTime: Infinity })
  const selected = conversationId
  const thread = useConversationThread(selected)
  const { snapshot, active } = thread
  // A conversation begun by voice: the Selu makes it, and the page moves into it as soon as it is there.
  const voice = useVoice()
  const beganByVoice = voice.state.target === 'new' ? voice.state.conversationId : null
  useEffect(() => {
    if (!conversationId && beganByVoice && voice.state.phase !== 'ended') void navigate({ to: '/app/conversations/$conversationId', params: { conversationId: beganByVoice } })
  }, [beganByVoice, conversationId, navigate, voice.state.phase])
  // Nothing was said in it: it is in no list, so there is nothing to stay for.
  const { abandoned, forgetAbandoned } = voice
  useEffect(() => {
    if (!abandoned) return
    forgetAbandoned()
    if (abandoned === conversationId) void navigate({ to: '/app/conversations', replace: true })
  }, [abandoned, conversationId, forgetAbandoned, navigate])
  const talkingInNew = !conversationId && voice.state.target === 'new' && voice.state.phase !== 'idle'

  const createConversation = useMutation({
    mutationFn: api.createConversation,
    onSuccess: (conversation) => {
      cache.setQueryData<ConversationPages>(['conversations'], (old) => prependConversation(old, conversation))
      void navigate({ to: '/app/conversations/$conversationId', params: { conversationId: conversation.id } })
    },
    onError: (error) => notices.error(error),
  })
  const renameConversation = useMutation({
    mutationFn: ({ id, title }: { id: string; title: string }) => api.renameConversation(id, title),
    onSuccess: (conversation) => {
      cache.setQueryData<ConversationPages>(['conversations'], (old) => replaceConversation(old, conversation))
      cache.setQueryData<Snapshot>(['conversation', conversation.id], (old) => old ? { ...old, conversation } : old)
      setDialog(null)
      notices.success(t('conversationRenamed'), conversation.title ?? undefined)
    },
  })
  const deleteConversation = useMutation({
    mutationFn: (id: string) => api.deleteConversation(id),
    onSuccess: (_result, id) => {
      cache.setQueryData<ConversationPages>(['conversations'], (old) => removeConversation(old, id))
      cache.removeQueries({ queryKey: ['conversation', id] })
      setDialog(null)
      void navigate({ to: '/app/conversations', replace: true })
      notices.success(t('conversationDeleted'), conversationTitleRef.current)
    },
  })
  const setDialog = (next: ConversationDialog) => {
    renameConversation.reset(); deleteConversation.reset(); setDialogState(next)
  }
  const conversation = snapshot.data?.conversation ?? conversationItems.find((item) => item.id === selected)
  const title = conversation?.title ?? t('newConversation')
  useQueryErrorNotice(session.error ?? conversations.error ?? snapshot.error)
  const conversationTitleRef = useRef<string>(title)
  useEffect(() => { conversationTitleRef.current = title }, [title])

  return <SeluIdentityProvider name={persona.data?.name} look={persona.data?.look}><main className={`selu-shell${navCollapsed ? ' nav-collapsed' : ''}${mobileConversation ? ' mobile-chat-open' : ''}`}>
    {navigation}
    <ConversationList
      conversations={conversationItems} selectedId={selected} loading={conversations.isLoading} creating={createConversation.isPending}
      hasMore={conversations.hasNextPage} loadingMore={conversations.isFetchingNextPage}
      onLoadMore={() => void conversations.fetchNextPage()}
      onSelect={(id) => void navigate({ to: '/app/conversations/$conversationId', params: { conversationId: id } })}
      onCreate={() => createConversation.mutate()} onOpenNavigation={openMobileNavigation}
      language={language} timezone={session.data?.timezone ?? 'UTC'}
    />
    <section className="chat-workspace" aria-label={title}>
      <div className="ambient-light" aria-hidden="true" />
      <header className="chat-header">
        <MobileBackButton onClick={() => void navigate({ to: '/app/conversations' })} />
        <button className="icon-button mobile-menu chat-menu" onClick={openMobileNavigation} aria-label={t('openNavigation')}><Menu /></button>
        <div className="chat-heading"><span className="eyebrow">{conversation?.channel_name ?? t('yourSelu')}</span><h1>{title}</h1></div>
        <div className={`presence-pill${active ? ' is-active' : ''}`}><span>{active ? t('working') : t('ready')}</span><i /></div>
        {selected && <ConversationMenu onRename={() => setDialog({ kind: 'rename' })} onDelete={() => setDialog({ kind: 'delete' })} />}
      </header>
      {!selected ? <>
        <WelcomeState onCreate={() => createConversation.mutate()} onTalk={voice.offered && voice.state.phase === 'idle' ? () => void voice.controller?.start('new') : undefined} />
        {talkingInNew && <div className="welcome-voice"><VoiceBar restartIn="new" /></div>}
      </> : <>
        <ConversationThreadView
          thread={thread}
          language={language}
          timezone={session.data?.timezone ?? 'UTC'}
          supportsPhotoUploads={session.data?.supports_photo_uploads === true}
          supportsFileUploads={session.data?.supports_file_uploads === true}
          commands={commands.data?.commands ?? []}
          readOnlyNote={isReadOnly(conversation?.channel_kind) ? copy.connectionGone : null}
        />
      </>}
      {dialog?.kind === 'rename' && selected && <RenameConversationDialog initialTitle={conversation?.title ?? ''} busy={renameConversation.isPending} error={renameConversation.error ? describeError(renameConversation.error).body : null} onCancel={() => setDialog(null)} onSave={(next) => renameConversation.mutate({ id: selected, title: next })} />}
      {dialog?.kind === 'delete' && selected && <DeleteConversationDialog title={title} blocked={active} busy={deleteConversation.isPending} error={deleteConversation.error ? describeError(deleteConversation.error).body : null} onCancel={() => setDialog(null)} onConfirm={() => deleteConversation.mutate(selected)} />}
    </section>
  </main></SeluIdentityProvider>
}

/** Where a conversation begins: by writing, or — when this Selu holds voice conversations itself — by talking. */
export function WelcomeState({ onCreate, onTalk }: { onCreate: () => void; onTalk?: () => void }) {
  return <div className="welcome-state"><div className="welcome-mark"><BrandMark animated /></div><span className="eyebrow">{t('yourSelu')}</span><h1>{t('welcomeTitle')}</h1><p>{t('welcomeBody')}</p><div className="welcome-actions">
    <button className="primary-button" onClick={onCreate}>{t('startConversation')}<Sparkles /></button>
    {onTalk && <button type="button" className="welcome-talk" onClick={onTalk}><AudioLines aria-hidden="true" />{t('startTalking')}</button>}
  </div></div>
}

