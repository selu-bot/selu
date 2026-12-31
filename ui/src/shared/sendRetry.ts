import { createClientId } from './clientId'
import type { SelectedFile } from './fileUploads'
import type { SelectedPhoto } from './photoUploads'

export type RetryableSend = {
  text: string
  messageId: string
  photos: SelectedPhoto[]
  /** PDFs the message names: they are in the conversation already. */
  files?: SelectedFile[]
}

export function failedSendQueryKey(conversationId: string) {
  return ['failed-send', conversationId] as const
}

export function messageIdForSend(retryMessageId: string | null, createId: () => string = createClientId) {
  return retryMessageId ?? createId()
}
