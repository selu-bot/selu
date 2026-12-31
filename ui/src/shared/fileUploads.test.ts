import { afterEach, describe, expect, it } from 'vitest'
import { setLanguage } from '../i18n'
import { FileSelectionError, checkFiles, fileDetails, fileIds, fileLimits, fileStatus, filesUnderWay, isPdf, optimisticFiles, sortChosen, type SelectedFile } from './fileUploads'

const ready: SelectedFile = { id: 'a', filename: 'Contract.pdf', size_bytes: 1_500_000, progress: null, artifact_id: 'file-1', page_count: 12, conversation_id: 'c1' }
const underWay: SelectedFile = { id: 'b', filename: 'Scan.pdf', size_bytes: 9_000_000, progress: 0.42, conversation_id: 'c1' }

afterEach(() => setLanguage('en'))

describe('files for a message', () => {
  it('sorts what was chosen into photos, PDFs and what is not taken', () => {
    const chosen = [
      { name: 'a.jpg', type: 'image/jpeg' },
      { name: 'b.pdf', type: 'application/pdf' },
      { name: 'C.PDF', type: '' },
      { name: 'd.docx', type: 'application/vnd.openxmlformats-officedocument.wordprocessingml.document' },
      { name: 'e.pdf', type: 'text/plain' },
    ]
    const sorted = sortChosen(chosen)
    expect(sorted.photos.map((file) => file.name)).toEqual(['a.jpg'])
    expect(sorted.pdfs.map((file) => file.name)).toEqual(['b.pdf', 'C.PDF'])
    expect(sorted.others.map((file) => file.name)).toEqual(['d.docx', 'e.pdf'])
    expect(isPdf({ name: 'report', type: 'application/pdf' })).toBe(true)
  })

  it('says no to too many files and to one that is too large before anything is sent', () => {
    const limits = fileLimits({ max_file_bytes: 100, max_files_per_message: 2 })
    expect(() => checkFiles([{ size: 100 }], 1, limits)).not.toThrow()
    expect(() => checkFiles([{ size: 1 }, { size: 1 }], 1, limits)).toThrow(FileSelectionError)
    try { checkFiles([{ size: 101 }], 0, limits) } catch (error) { expect((error as FileSelectionError).code).toBe('conversation.file_too_large') }
    try { checkFiles([{ size: 1 }], 2, limits) } catch (error) { expect((error as FileSelectionError).code).toBe('conversation.too_many_files') }
  })

  it('uses 40 MB and five files where the server names no limit', () => {
    expect(fileLimits(undefined)).toEqual({ maxBytes: 40 * 1024 * 1024, maxFiles: 5 })
    expect(fileLimits({ max_file_bytes: 0 })).toEqual({ maxBytes: 40 * 1024 * 1024, maxFiles: 5 })
  })

  it('names only files that have reached the server, and waits for one on its way', () => {
    expect(fileIds([ready, underWay])).toEqual(['file-1'])
    expect(filesUnderWay([ready])).toBe(false)
    expect(filesUnderWay([ready, underWay])).toBe(true)
    expect(optimisticFiles([ready, underWay])).toEqual([{ artifact_id: 'file-1', filename: 'Contract.pdf', mime_type: 'application/pdf', size_bytes: 1_500_000, page_count: 12 }])
  })

  it('tells pages and size, or how far the file is, in both languages', () => {
    expect(fileDetails(ready)).toBe('12 pages · 1.4 MB')
    expect(fileDetails({ size_bytes: 2048, page_count: 1 })).toBe('1 page · 2 KB')
    expect(fileDetails({ size_bytes: 2048 })).toBe('2 KB')
    expect(fileStatus(underWay)).toBe('Uploading… 42%')
    expect(fileStatus({ ...underWay, progress: 1 })).toBe('Reading…')
    expect(fileStatus(ready)).toBe('12 pages · 1.4 MB')
    setLanguage('de')
    expect(fileDetails(ready)).toBe('12 Seiten · 1.4 MB')
    expect(fileDetails({ size_bytes: 2048, page_count: 1 })).toBe('1 Seite · 2 KB')
    expect(fileStatus(underWay)).toBe('Wird hochgeladen … 42 %')
  })
})
