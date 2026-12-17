import { useEffect, useMemo, useRef, useState } from 'react'
import { Menu, Sparkles } from 'lucide-react'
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

const messages = defineTranslations({
  answerInTelegram: 'This conversation takes place in Telegram. Write there, and your Selu answers there.',
  answerInImessage: 'This conversation takes place in iMessage. Write there, and your Selu answers there.',
  answerInMessenger: 'This conversation takes place in a messenger. Write there, and your Selu answers there.',
  connectionGone: 'This conversation was held over a connection that is no longer there. You can still read it.',
}, {
  answerInTelegram: 'Diese Unterhaltung findet in Telegram statt. Schreib dort, dann antwortet dein Selu dort.',
  answerInImessage: 'Diese Unterhaltung findet in iMessage statt. Schreib dort, dann antwortet dein Selu dort.',
  answerInMessenger: 'Diese Unterhaltung findet in einem Messenger statt. Schreib dort, dann antwortet dein Selu dort.',
  connectionGone: 'Diese Unterhaltung lief über eine Verbindung, die es nicht mehr gibt. Du kannst sie weiterhin lesen.',
})

/**
 * The line that stands in for the composer when a conversation takes place
 * in a messenger; null when it can be written into here. A conversation
 * from a server that does not say where it takes place is written into as before.
 */
export function answerElsewhereLine(
  channelKind: string | null | undefined,
  copy: { answerInTelegram: string; answerInImessage: string; answerInMessenger: string; connectionGone: string },
): string | null {
  if (!channelKind || channelKind === 'web') return null
  if (channelKind === 'closed') return copy.connectionGone
  if (channelKind === 'telegram') return copy.answerInTelegram
  if (channelKind === 'imessage') return copy.answerInImessage
  return copy.answerInMessenger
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
      {!selected ? <WelcomeState onCreate={() => createConversation.mutate()} /> : <>
        <ConversationThreadView
          thread={thread}
          language={language}
          timezone={session.data?.timezone ?? 'UTC'}
          supportsPhotoUploads={session.data?.supports_photo_uploads === true}
          commands={commands.data?.commands ?? []}
          answerElsewhere={answerElsewhereLine(conversation?.channel_kind, copy)}
        />
      </>}
      {dialog?.kind === 'rename' && selected && <RenameConversationDialog initialTitle={conversation?.title ?? ''} busy={renameConversation.isPending} error={renameConversation.error ? describeError(renameConversation.error).body : null} onCancel={() => setDialog(null)} onSave={(next) => renameConversation.mutate({ id: selected, title: next })} />}
      {dialog?.kind === 'delete' && selected && <DeleteConversationDialog title={title} blocked={active} busy={deleteConversation.isPending} error={deleteConversation.error ? describeError(deleteConversation.error).body : null} onCancel={() => setDialog(null)} onConfirm={() => deleteConversation.mutate(selected)} />}
    </section>
  </main></SeluIdentityProvider>
}

function WelcomeState({ onCreate }: { onCreate: () => void }) {
  return <div className="welcome-state"><div className="welcome-mark"><BrandMark animated /></div><span className="eyebrow">{t('yourSelu')}</span><h1>{t('welcomeTitle')}</h1><p>{t('welcomeBody')}</p><button className="primary-button" onClick={onCreate}>{t('startConversation')}<Sparkles /></button></div>
}

