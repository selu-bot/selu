import { useEffect, useRef, useState } from 'react'

/** Something dragged over the page carries files (and is not text or a link being moved). */
export function carriesFiles(transfer: Pick<DataTransfer, 'types'> | null | undefined) {
  return Boolean(transfer && Array.from(transfer.types ?? []).includes('Files'))
}

/**
 * Files dropped anywhere on the page go to `onFiles` while `enabled`.
 * The whole page takes them: a file dropped beside the composer would
 * otherwise open in the browser and take the person out of Selu. Says
 * whether files are being held over the page right now.
 */
export function useFileDrop(onFiles: (files: File[]) => void, enabled: boolean) {
  const [dragging, setDragging] = useState(false)
  const handler = useRef(onFiles)
  handler.current = onFiles
  useEffect(() => {
    if (!enabled) { setDragging(false); return }
    // Enter and leave fire for every element on the way: count them.
    let depth = 0
    const enter = (event: DragEvent) => { if (carriesFiles(event.dataTransfer)) { depth += 1; setDragging(true) } }
    const leave = (event: DragEvent) => { if (carriesFiles(event.dataTransfer)) { depth = Math.max(0, depth - 1); if (depth === 0) setDragging(false) } }
    const over = (event: DragEvent) => { if (carriesFiles(event.dataTransfer)) { event.preventDefault(); if (event.dataTransfer) event.dataTransfer.dropEffect = 'copy' } }
    const drop = (event: DragEvent) => {
      if (!carriesFiles(event.dataTransfer)) return
      event.preventDefault()
      depth = 0
      setDragging(false)
      const files = Array.from(event.dataTransfer?.files ?? [])
      if (files.length) handler.current(files)
    }
    window.addEventListener('dragenter', enter)
    window.addEventListener('dragleave', leave)
    window.addEventListener('dragover', over)
    window.addEventListener('drop', drop)
    return () => {
      window.removeEventListener('dragenter', enter)
      window.removeEventListener('dragleave', leave)
      window.removeEventListener('dragover', over)
      window.removeEventListener('drop', drop)
    }
  }, [enabled])
  return dragging
}
