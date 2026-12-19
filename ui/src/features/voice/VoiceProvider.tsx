import { createContext, useContext, useEffect, useMemo, useRef, useState, useSyncExternalStore, type ReactNode } from 'react'
import { useQuery, useQueryClient, type QueryClient } from '@tanstack/react-query'
import { ApiError, api, apiRequest, type Snapshot } from '../../api'
import { getBasePath } from '../../shared/paths'
import { BrowserVoiceAudio } from './audio'
import { VoiceController, type VoiceSocket } from './controller'
import { idleVoice, voiceSocketUrl, type SettledLine, type VoiceEnding, type VoiceState } from './session'

/** What `GET /api/v1/instance` says about voice. A Selu from before live voice says nothing. */
export type InstanceVoice = { mode?: string; kind?: string; voice?: string; reason?: string }
export type Instance = { voice?: InstanceVoice | null }
export const INSTANCE_KEY = ['instance'] as const

/** Whether this Selu holds voice conversations itself. Only then does the web app offer to talk. */
export function offersLiveVoice(instance: Instance | null | undefined): boolean {
  return instance?.voice?.mode === 'live'
}

/** A finished line is a stored message: put it into the conversation unless it is already there. */
export function settleLine(snapshot: Snapshot | undefined, line: SettledLine, now: string): Snapshot | undefined {
  if (!snapshot || snapshot.messages.some((message) => message.id === line.messageId)) return snapshot
  return { ...snapshot, messages: [...snapshot.messages, { id: line.messageId, role: line.role, content: line.text, created_at: now, compacted: false, spoken: true }] }
}

/** The page's own connection to a voice conversation of its Selu. The browser sends the sign-in cookie by itself. */
export function openVoiceSocket(target: string): VoiceSocket {
  const raw = new WebSocket(voiceSocketUrl(window.location, getBasePath(), target))
  raw.binaryType = 'arraybuffer'
  const socket: VoiceSocket = {
    send: (data) => { if (raw.readyState === WebSocket.OPEN) raw.send(data) },
    close: () => raw.close(),
    get bufferedAmount() { return raw.bufferedAmount },
    onmessage: null,
    onclose: null,
  }
  raw.onmessage = (event: MessageEvent<string | ArrayBuffer>) => socket.onmessage?.(event.data)
  raw.onclose = () => socket.onclose?.()
  return socket
}

/** Ask the Selu why a voice conversation could not be opened: the browser itself does not say. */
export async function whyNoVoice(target: string): Promise<VoiceEnding | null> {
  try {
    const mode = await apiRequest<{ mode: string }>('/api/v1/voice')
    if (mode.mode === 'on_device') return 'voice_unavailable'
    if (target !== 'new' && target !== 'main') await api.snapshot(target)
    return null
  } catch (error) {
    if (error instanceof ApiError && error.status === 401) return 'signed_out'
    if (error instanceof ApiError && error.code === 'conversation.not_found') return 'conversation_gone'
    return null
  }
}

function browserController(cache: QueryClient): VoiceController {
  return new VoiceController({
    audio: new BrowserVoiceAudio(),
    connect: openVoiceSocket,
    whyNot: whyNoVoice,
    decide: (approvalId, approved) => api.decideApproval(approvalId, approved),
    onSettled: (conversationId, line) => {
      cache.setQueryData<Snapshot>(['conversation', conversationId], (old) => settleLine(old, line, new Date().toISOString()))
      // A conversation begun by voice enters the list with its first line.
      void cache.invalidateQueries({ queryKey: ['conversations'] })
    },
    onEnded: (state) => {
      if (state.conversationId) void cache.invalidateQueries({ queryKey: ['conversation', state.conversationId] })
      void cache.invalidateQueries({ queryKey: ['conversations'] })
      if (state.ending === 'voice_unavailable') void cache.invalidateQueries({ queryKey: INSTANCE_KEY })
    },
  })
}

type VoiceContextValue = {
  controller: VoiceController
  /** A place on the screen shows the conversation; returns how to say it no longer does. */
  shown: () => () => void
  /** A conversation begun by voice in which nothing was said: it is in no list and can be left. */
  abandoned: string | null
  forgetAbandoned: () => void
}

const VoiceContext = createContext<VoiceContextValue | null>(null)

/** How long a conversation may be without a place on the screen (one page handing over to the next) before it is ended. */
const UNSEEN_MS = 800

/** Holds the one voice conversation a browser tab can have, above the pages, so that it survives moving from "new" to the conversation it made. */
export function VoiceProvider({ children, controller: given }: { children: ReactNode; controller?: VoiceController }) {
  const cache = useQueryClient()
  const [controller] = useState(() => given ?? browserController(cache))
  const [abandoned, setAbandoned] = useState<string | null>(null)
  const places = useRef(0)
  const check = useRef<number | null>(null)

  useEffect(() => {
    const offline = () => controller.wentOffline()
    const online = () => controller.cameOnline()
    window.addEventListener('offline', offline)
    window.addEventListener('online', online)
    // What was said in a new conversation decides whether it is kept.
    let before = controller.getState()
    const unsubscribe = controller.subscribe(() => {
      const now = controller.getState()
      const over = before.phase !== 'idle' && before.phase !== 'ended' && (now.phase === 'idle' || now.phase === 'ended')
      if (over && before.target === 'new' && before.conversationId && before.settled === 0) setAbandoned(before.conversationId)
      before = now
    })
    return () => {
      window.removeEventListener('offline', offline)
      window.removeEventListener('online', online)
      unsubscribe()
      controller.end()
    }
  }, [controller])

  const value = useMemo<VoiceContextValue>(() => ({
    controller,
    shown: () => {
      places.current += 1
      return () => {
        places.current -= 1
        if (check.current !== null) window.clearTimeout(check.current)
        // Nobody can see or end a conversation that has no place on the screen: it must not go on unseen.
        check.current = window.setTimeout(() => { if (places.current === 0) controller.end() }, UNSEEN_MS)
      }
    },
    abandoned,
    forgetAbandoned: () => setAbandoned(null),
  }), [abandoned, controller])

  return <VoiceContext.Provider value={value}>{children}</VoiceContext.Provider>
}

const noVoice = { state: idleVoice, controller: null, abandoned: null, forgetAbandoned: () => undefined, shown: () => () => undefined }
const subscribeNothing = () => () => undefined
const getIdle = () => idleVoice

/** The voice conversation of this tab, and whether this Selu offers one at all. */
export function useVoice() {
  const context = useContext(VoiceContext)
  const state: VoiceState = useSyncExternalStore(context?.controller.subscribe ?? subscribeNothing, context?.controller.getState ?? getIdle, getIdle)
  const instance = useQuery({ queryKey: INSTANCE_KEY, queryFn: () => apiRequest<Instance>('/api/v1/instance'), staleTime: 60_000, enabled: context !== null })
  if (!context) return { ...noVoice, offered: false }
  return { state, controller: context.controller, abandoned: context.abandoned, forgetAbandoned: context.forgetAbandoned, shown: context.shown, offered: offersLiveVoice(instance.data) }
}
