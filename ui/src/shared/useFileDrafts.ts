import { useEffect, useRef, useState } from 'react'
import { api, UploadAborted } from '../api'
import { t } from '../i18n'
import { useNotices } from '../notices'
import { createClientId } from './clientId'
import { checkFiles, type FileLimits, type SelectedFile } from './fileUploads'

type Upload = (conversationId: string, file: File, onProgress: (fraction: number) => void) => { done: Promise<{ file: { artifact_id: string; filename: string; size_bytes: number; page_count?: number | null } }>; abort: () => void }

/**
 * The files on a composer. In a conversation a chosen file goes to the
 * server at once, so the person sees how far it is and hears right away
 * when it cannot be worked with; the message then only names it. Where
 * there is no conversation yet (`conversationId` is `null`), files wait
 * and are sent with `sendWaiting` once there is one.
 */
export function useFileDrafts(conversationId: string | null, limits: FileLimits, upload: Upload = api.uploadFile) {
  const notices = useNotices()
  const [files, setFiles] = useState<SelectedFile[]>([])
  const now = useRef(files)
  now.current = files
  const aborts = useRef(new Map<string, () => void>())
  const change = (id: string, next: Partial<SelectedFile>) => setFiles((current) => current.map((file) => file.id === id ? { ...file, ...next } : file))
  const drop = (id: string) => setFiles((current) => current.filter((file) => file.id !== id))

  // A file belongs to the conversation it was put into: leaving it gives up
  // what is still on its way and takes nothing along.
  useEffect(() => () => {
    aborts.current.forEach((abort) => abort())
    aborts.current.clear()
    setFiles((current) => current.filter((file) => !file.conversation_id))
  }, [conversationId])

  const send = async (to: string, entry: SelectedFile, file: File): Promise<SelectedFile> => {
    const request = upload(to, file, (fraction) => change(entry.id, { progress: fraction }))
    aborts.current.set(entry.id, request.abort)
    try {
      const { file: kept } = await request.done
      const ready: SelectedFile = { ...entry, progress: null, artifact_id: kept.artifact_id, filename: kept.filename, size_bytes: kept.size_bytes, page_count: kept.page_count ?? undefined, conversation_id: to }
      change(entry.id, ready)
      return ready
    } finally {
      aborts.current.delete(entry.id)
    }
  }

  /** Takes PDFs onto the composer. What cannot be taken is said, and nothing of it stays. */
  const add = (pdfs: File[]) => {
    if (!pdfs.length) return
    try {
      checkFiles(pdfs, now.current.length, limits)
    } catch (error) {
      notices.error(error, t('filesNotAdded'))
      return
    }
    const entries = pdfs.map((file): SelectedFile => ({
      id: createClientId(), filename: file.name || 'document.pdf', size_bytes: file.size,
      ...(conversationId ? { progress: 0, conversation_id: conversationId } : { progress: null, file }),
    }))
    setFiles((current) => [...current, ...entries])
    if (!conversationId) return
    entries.forEach((entry, index) => {
      send(conversationId, entry, pdfs[index]).catch((error: unknown) => {
        drop(entry.id)
        if (!(error instanceof UploadAborted)) notices.error(error, t('filesNotAdded'))
      })
    })
  }

  /** Takes a file off the composer; one that is at the server already is taken back there too. */
  const remove = (id: string) => {
    const file = now.current.find((candidate) => candidate.id === id)
    aborts.current.get(id)?.()
    drop(id)
    // Quiet when it cannot be taken back: the server lets go of it by itself.
    if (file?.artifact_id && file.conversation_id) void api.removeFile(file.conversation_id, file.artifact_id).catch(() => undefined)
  }

  /**
   * Sends the files that waited for a conversation, one after the other,
   * and gives them as the message names them. Fails with the first file
   * that cannot be taken.
   */
  const sendWaiting = async (to: string): Promise<SelectedFile[]> => {
    const ready: SelectedFile[] = []
    for (const entry of now.current) {
      if (entry.file) {
        change(entry.id, { progress: 0 })
        try {
          ready.push(await send(to, entry, entry.file))
        } catch (error) {
          // Back to waiting, all of them: the conversation they went to is given up.
          setFiles((current) => current.map((file) => file.file ? { ...file, progress: null, artifact_id: undefined, conversation_id: undefined } : file))
          throw error
        }
      } else if (entry.artifact_id) ready.push(entry)
    }
    return ready
  }

  return {
    files,
    add,
    remove,
    sendWaiting,
    /** The composer is empty again: the files went with a message. */
    clear: () => setFiles([]),
    /** A message did not get there: its files are on the composer again. */
    restore: (back: SelectedFile[]) => setFiles(back),
  }
}
