import { t } from '../i18n'
import { PHOTO_ACCEPT } from './photoUploads'

/**
 * Files a message can carry beside photos: PDFs. A photo travels inside the
 * message; a file is too large for that, so it is sent to the conversation
 * first and the message names it.
 */
export const PDF_TYPE = 'application/pdf'
export const FILE_ACCEPT = `${PHOTO_ACCEPT},${PDF_TYPE},.pdf`
/** What holds when the server does not say (it always does when it takes files). */
export const DEFAULT_MAX_FILE_BYTES = 40 * 1024 * 1024
export const DEFAULT_MAX_FILES = 5

export type FileLimits = { maxBytes: number; maxFiles: number }

/** A file on the composer: on its way to the server, or there and ready to be sent. */
export type SelectedFile = {
  /** Its name on this page only. */
  id: string
  filename: string
  size_bytes: number
  /**
   * How much of it has reached the server, 0 to 1, while it is on its way.
   * `null` once it is there: the message can name it.
   */
  progress: number | null
  /** The server's name for it, once it is there. */
  artifact_id?: string
  page_count?: number
  /** The conversation it was put into: a file belongs to one conversation. */
  conversation_id?: string
  /** The file itself, where it is only sent once there is a conversation (a message that starts one). */
  file?: File
}

export class FileSelectionError extends Error {
  constructor(public readonly code: 'conversation.file_unsupported' | 'conversation.file_too_large' | 'conversation.too_many_files') {
    super(code)
  }
}

export function fileLimits(session: { max_file_bytes?: number; max_files_per_message?: number } | undefined): FileLimits {
  return {
    maxBytes: session?.max_file_bytes && session.max_file_bytes > 0 ? session.max_file_bytes : DEFAULT_MAX_FILE_BYTES,
    maxFiles: session?.max_files_per_message && session.max_files_per_message > 0 ? session.max_files_per_message : DEFAULT_MAX_FILES,
  }
}

/** A PDF by what the browser says it is, or by its name where the browser says nothing. */
export function isPdf(file: { name: string; type: string }) {
  return file.type === PDF_TYPE || (file.type === '' && file.name.toLowerCase().endsWith('.pdf'))
}

/**
 * What was chosen, dropped or pasted, by what happens with it: photos go
 * into the message, PDFs to the conversation, and anything else is not
 * taken.
 */
export function sortChosen<F extends { name: string; type: string }>(files: F[]): { photos: F[]; pdfs: F[]; others: F[] } {
  const sorted = { photos: [] as F[], pdfs: [] as F[], others: [] as F[] }
  for (const file of files) {
    if (isPdf(file)) sorted.pdfs.push(file)
    else if (file.type.startsWith('image/')) sorted.photos.push(file)
    else sorted.others.push(file)
  }
  return sorted
}

/** Says no before anything is sent: too many files for one message, or one that is too large. */
export function checkFiles(pdfs: { size: number }[], already: number, limits: FileLimits) {
  if (already + pdfs.length > limits.maxFiles) throw new FileSelectionError('conversation.too_many_files')
  if (pdfs.some((file) => file.size > limits.maxBytes)) throw new FileSelectionError('conversation.file_too_large')
}

/** The ids a message names: only files that have reached the server. */
export function fileIds(files: SelectedFile[]): string[] {
  return files.flatMap((file) => file.artifact_id && file.progress === null ? [file.artifact_id] : [])
}

/** A file is still on its way: the message waits for it. */
export function filesUnderWay(files: SelectedFile[]) {
  return files.some((file) => file.progress !== null)
}

/** How a sent message shows the files it carries, before the server has answered. */
export function optimisticFiles(files: SelectedFile[]) {
  return files.flatMap((file) => file.artifact_id
    ? [{ artifact_id: file.artifact_id, filename: file.filename, mime_type: PDF_TYPE, size_bytes: file.size_bytes, ...(file.page_count ? { page_count: file.page_count } : {}) }]
    : [])
}

export function pageCount(pages: number | null | undefined) {
  if (!pages || pages < 1) return ''
  return pages === 1 ? t('pagesOne') : t('pagesMany').replace('{count}', pages.toLocaleString())
}

export function fileSize(bytes: number | undefined) {
  if (!bytes || bytes < 0) return ''
  if (bytes < 1024) return `${bytes} B`
  if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`
}

/** "12 pages · 1.4 MB": what stands beside a file's name. */
export function fileDetails(file: { size_bytes?: number; page_count?: number | null }) {
  return [pageCount(file.page_count), fileSize(file.size_bytes)].filter(Boolean).join(' · ')
}

/** What a file on the composer says about itself: how far it is, or what it is. */
export function fileStatus(file: SelectedFile) {
  if (file.progress === null) return fileDetails(file)
  // All of it is there; the server is reading it (a long PDF takes a moment).
  if (file.progress >= 1) return t('fileReading')
  return t('fileUploading').replace('{percent}', String(Math.round(file.progress * 100)))
}
