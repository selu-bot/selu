import { useSyncExternalStore } from 'react'

export const translations = {
  en: {
    backToConversations: 'Back to conversations', chat: 'Chat', closeNavigation: 'Close navigation',
    collapseNavigation: 'Collapse navigation', conversationOptions: 'Conversation options',
    conversations: 'Conversations', copied: 'Copied', copy: 'Copy', addPhotos: 'Add photos', selectedPhotos: 'Selected photos', removePhoto: 'Remove photo', photosNotAdded: 'Those photos couldn’t be added', photoAttachments: 'Photos', openPhoto: 'Open photo', fileAttachments: 'Files', openFile: 'Save file',
    addPhotosOrFiles: 'Add photos or PDFs', selectedFiles: 'Files for this message', removeFile: 'Remove file', filesNotAdded: 'That couldn’t be added', fileUploading: 'Uploading… {percent}%', fileReading: 'Reading…', fileUploadProgress: 'Uploading', pagesOne: '1 page', pagesMany: '{count} pages', dropFilesHere: 'Drop photos or PDFs here to add them to your message', dropPhotosHere: 'Drop photos here to add them to your message',
    darkMode: 'Dark mode', expandNavigation: 'Expand navigation', feedback: 'Feedback',
    goOn: 'Go on', goOnHint: 'Continue from where I stopped', jumpToLatest: 'Jump to latest', loadingOlderMessages: 'Loading earlier messages…', olderMessagesNotLoaded: 'Earlier messages couldn’t be loaded', lightMode: 'Light mode', live: 'Live',
    loading: 'Loading', mainNavigation: 'Main navigation', manage: 'Manage', memory: 'About you', 
    newConversation: 'New conversation', noConversations: 'A fresh start', nothingFound: 'Nothing found',
    openNavigation: 'Open navigation', people: 'People', placeholder: 'What can {name} handle for you?',
    privateByDesign: 'Private by design', providers: 'AI services', ready: 'Ready', searchConversations: 'Find a conversation',
    send: 'Send', startTalking: 'Start talking', spoken: 'Spoken', sendHint: 'Enter to send · Shift + Enter for a new line', settings: 'Settings', updates: 'System updates', somethingWentWrong: 'That didn’t work',
    startConversation: 'Start a conversation', startConversationHint: 'Start one whenever you’re ready.',
    theme: 'Theme', tryAgain: 'Please try again.', tryAnotherSearch: 'Try a different word or phrase.',
    waitForReply: 'Selu is still working…', steerPlaceholder: 'Add something or change course while {name} works…', sendMeanwhile: 'Send — {name} takes it in while working', commandAfterReply: 'Commands work again once the reply is there.', welcomeBody: 'Ask naturally. Selu can think, use your connected tools, and keep you in the loop without getting in your way.',
    welcomeTitle: 'What shall we take care of?', working: 'Working', 
    advanced: 'Advanced', allow: 'Allow', approvalDetails: 'What Selu will use', approvalNeeded: 'Your okay is needed',
    draftAnswers: 'In reply to', draftTo: 'To {name}', draftText: 'What I would send', draftYours: 'Your wording', draftEdit: 'Edit', draftSend: 'Send', draftKeep: 'Keep my draft',
    draftLeft: '{count} characters left', draftTooLong: '{count} characters too many', draftEmpty: 'Write something to send.',
    cache: 'Caches', credentials: 'Credentials', deny: 'Not now', language: 'Language', signOut: 'Sign out',
    you: 'You', yourSpace: 'Your space',
    replyAnswering: 'You’re answering', replyExplanation: 'You’re telling {name} what to do about this. Nothing goes to anyone else yet.', replyCancel: 'Don’t answer this after all', saidAbout: 'About: {title}', showAboutCard: 'Show this card',
    cancel: 'Cancel', deleteConversation: 'Delete conversation', deleteConversationBody: 'This removes the conversation and everything Selu produced in it. This cannot be undone.',
    deleteWhileWorking: 'Wait until Selu has finished before deleting this conversation.', loadMore: 'Show older conversations', loadingMore: 'Loading…',
    rename: 'Rename', renameConversation: 'Rename conversation', save: 'Save',
    titlePlaceholder: 'Give this conversation a name',
    dismiss: 'Dismiss', errorApprovalExpired: 'That request has already expired. Selu will ask again if it still needs your okay.',
    errorNotAvailable: 'This action isn’t available right now. Selu may need a restart or an update.',
    errorRunInProgress: 'Selu is still working on this conversation. Wait a moment and try again.',
    errorInvalidPhoto: 'That photo couldn’t be read. Choose a JPEG, PNG, GIF, or WebP image.',
    errorPhotoTooLarge: 'Keep each photo under 2 MB and the whole selection under 12 MB.',
    errorTooManyPhotos: 'You can send up to 10 photos at a time.',
    errorPhotoCommand: 'Photos can’t be sent with a command. Remove the photos or send a normal message.',
    errorFileTooLarge: 'This file is too large. A PDF can be up to 40 MB.',
    errorFileUnsupported: 'Only photos and PDFs can be added for now.',
    errorFileLocked: 'This PDF opens only with a password. Save a copy without the password and add that one.',
    errorFileUnreadable: 'This PDF couldn’t be read. It may be damaged. Try saving it again, then add it once more.',
    errorFileTooManyPages: 'This PDF has more than 2,000 pages. Split it and add the part you need.',
    errorFileNotFound: 'A file of this message is no longer there. Add it again and send once more.',
    errorTooManyFiles: 'You can send up to 5 files at a time.',
    errorFileCommand: 'Files can’t be sent with a command. Remove the files or send a normal message.',
    errorCardNotOpen: 'That one has already been dealt with.', errorCardGone: 'It is no longer there.',
    errorCardActionGone: 'That is no longer on offer here.', errorCardSnooze: 'Pick a time in the next 30 days.',
    errorServer: 'Selu ran into a problem on its side. Please try again in a moment.', errorSessionExpired: 'You were signed out. Please sign in again.',
    approvalDenied: 'Okay, Selu will skip that step.', approvalGranted: 'Thanks, Selu is continuing.', conversationDeleted: 'Conversation deleted',
    conversationRenamed: 'Conversation renamed', errorInvalidTitle: 'Please enter a name for the conversation.', errorOffline: 'Selu couldn’t be reached. Check your connection and try again.',
    messageNotSent: 'Your message wasn’t sent', notifications: 'Notifications',
    helpful: 'Helpful', notHelpful: 'Not helpful', feedbackNotSaved: 'Your feedback wasn’t saved',
    commands: 'Commands', commandsHint: 'Type / for commands',
    localModel: 'A model on your own machine',
    errorFeedbackUnavailable: 'This reply can’t be rated yet. Give Selu a moment and try again.',
    yourSelu: 'Your Selu', system: 'System',
    home: 'Home', today: 'Today', navWaitingOne: '{label}, 1 waiting', navWaitingMany: '{label}, {count} waiting', 
    now: 'Now',
    saveTopic: 'Save topic', savedTopic: 'Saved topic', nameTopic: 'Name this topic', nameTopicHint: 'Give it a name you will recognize later.',
    unsaveTopic: 'Remove from saved', topicSaved: 'Topic saved', topicRemoved: 'Removed from saved',
    openConversation: 'Open conversation',
    homeGreeting: 'What can I take care of, {name}?', homeGreetingFallback: 'What can I take care of?',
    homePlaceholder: 'Ask {name} anything…',
    homeComposerHint: 'Press Enter to send · Shift + Enter for a new line', needsAttention: 'In progress',
    welcomeBack: 'Welcome back', loginTitle: 'Sign in to Selu',
    loginBody: 'Continue where you left off.', firstRun: 'A fresh start', setupTitle: 'Make Selu yours',
    setupBody: 'Create the first account for this Selu.', displayName: 'Your name', username: 'Username', password: 'Password',
    showPassword: 'Show password', hidePassword: 'Hide password', signingIn: 'One moment…', signIn: 'Sign in', finishSetup: 'Finish setup',
    authPrivate: 'Your sign-in stays on this Selu.', loadingPage: 'Selu is getting this page ready.', pageNotFound: 'This page could not be found.', tryAgainAction: 'Try again',
    errorNothingToUndo: 'This can’t be taken back.', errorAlreadyUndone: 'This has already been taken back.',
    errorUndoUnderway: 'Selu is already taking this back. It will be done as soon as your phone can be reached.',
    errorUndoFailed: 'Selu couldn’t take this back. Try again in a moment.',
    errorAddressInvalid: 'That doesn’t look like a web address. It should start with https://.',
    errorAddressNotPublic: 'Selu can only keep an eye on addresses on the public internet, not on ones in your home network.',
    errorAddressUnreachable: 'Selu couldn’t open that address. Check it and try again.',
    errorAddressTooLarge: 'That page is too large to keep an eye on.',
    errorNotAFeed: 'There is no feed at that address. Selu can watch it as a page instead.',
    errorWatchKindUnknown: 'This can be a page or a feed.',
    errorTooManyWatched: 'You have reached the limit. Remove something you no longer need first.',
    errorCannotRemoveWatched: 'This comes with something you connected, so it can’t be removed here. You can stop it instead.',
    errorChoiceGone: 'That choice is no longer available. Pick one from the list.',
  },
  de: {
    backToConversations: 'Zurück zu Unterhaltungen', chat: 'Chat', closeNavigation: 'Navigation schließen',
    collapseNavigation: 'Navigation einklappen', conversationOptions: 'Optionen der Unterhaltung',
    conversations: 'Unterhaltungen', copied: 'Kopiert', copy: 'Kopieren', addPhotos: 'Fotos hinzufügen', selectedPhotos: 'Ausgewählte Fotos', removePhoto: 'Foto entfernen', photosNotAdded: 'Diese Fotos konnten nicht hinzugefügt werden', photoAttachments: 'Fotos', openPhoto: 'Foto öffnen', fileAttachments: 'Dateien', openFile: 'Datei sichern',
    addPhotosOrFiles: 'Fotos oder PDFs hinzufügen', selectedFiles: 'Dateien für diese Nachricht', removeFile: 'Datei entfernen', filesNotAdded: 'Das konnte nicht hinzugefügt werden', fileUploading: 'Wird hochgeladen … {percent} %', fileReading: 'Wird gelesen …', fileUploadProgress: 'Wird hochgeladen', pagesOne: '1 Seite', pagesMany: '{count} Seiten', dropFilesHere: 'Fotos oder PDFs hier ablegen, um sie deiner Nachricht hinzuzufügen', dropPhotosHere: 'Fotos hier ablegen, um sie deiner Nachricht hinzuzufügen',
    darkMode: 'Dunkler Modus', expandNavigation: 'Navigation ausklappen', feedback: 'Feedback',
    goOn: 'Mach weiter', goOnHint: 'Dort weitermachen, wo ich aufgehört habe', jumpToLatest: 'Zum neuesten Beitrag', loadingOlderMessages: 'Frühere Nachrichten werden geladen…', olderMessagesNotLoaded: 'Frühere Nachrichten konnten nicht geladen werden', lightMode: 'Heller Modus', live: 'Live',
    loading: 'Wird geladen', mainNavigation: 'Hauptnavigation', manage: 'Verwalten', memory: 'Über dich', 
    newConversation: 'Neue Unterhaltung', noConversations: 'Ein frischer Anfang', nothingFound: 'Nichts gefunden',
    openNavigation: 'Navigation öffnen', people: 'Personen', placeholder: 'Was kann {name} für dich erledigen?',
    privateByDesign: 'Von Grund auf privat', providers: 'KI-Dienste', ready: 'Bereit', searchConversations: 'Unterhaltung finden',
    send: 'Senden', startTalking: 'Lossprechen', spoken: 'Gesprochen', sendHint: 'Enter zum Senden · Umschalt + Enter für eine neue Zeile', settings: 'Einstellungen', updates: 'Systemaktualisierungen', somethingWentWrong: 'Das hat nicht geklappt',
    startConversation: 'Unterhaltung beginnen', startConversationHint: 'Beginne, sobald du bereit bist.',
    theme: 'Darstellung', tryAgain: 'Versuche es bitte noch einmal.', tryAnotherSearch: 'Versuche ein anderes Wort oder eine andere Formulierung.',
    waitForReply: 'Selu arbeitet noch…', steerPlaceholder: 'Etwas ergänzen oder umlenken, während {name} arbeitet…', sendMeanwhile: 'Senden – {name} nimmt es bei der Arbeit auf', commandAfterReply: 'Befehle gehen wieder, sobald die Antwort da ist.', welcomeBody: 'Frag einfach natürlich. Selu kann nachdenken, deine verbundenen Werkzeuge nutzen und dich auf dem Laufenden halten.',
    welcomeTitle: 'Worum kümmern wir uns?', working: 'Ich kümmere mich', 
    advanced: 'Erweitert', allow: 'Erlauben', approvalDetails: 'Was Selu verwenden wird', approvalNeeded: 'Deine Zustimmung ist nötig',
    draftAnswers: 'Antwort auf', draftTo: 'An {name}', draftText: 'Das würde ich senden', draftYours: 'Dein Text', draftEdit: 'Bearbeiten', draftSend: 'Senden', draftKeep: 'Bei meinem Entwurf bleiben',
    draftLeft: 'Noch {count} Zeichen', draftTooLong: '{count} Zeichen zu viel', draftEmpty: 'Schreib etwas zum Senden.',
    cache: 'Caches', credentials: 'Zugangsdaten', deny: 'Jetzt nicht', language: 'Sprache', signOut: 'Abmelden',
    you: 'Du', yourSpace: 'Dein Bereich',
    replyAnswering: 'Du antwortest auf', replyExplanation: 'Du sagst {name}, was damit geschehen soll. An andere geht noch nichts.', replyCancel: 'Doch nicht darauf antworten', saidAbout: 'Zu: {title}', showAboutCard: 'Diese Karte zeigen',
    cancel: 'Abbrechen', deleteConversation: 'Unterhaltung löschen', deleteConversationBody: 'Die Unterhaltung und alles, was Selu darin erstellt hat, werden entfernt. Das lässt sich nicht rückgängig machen.',
    deleteWhileWorking: 'Warte, bis Selu fertig ist, bevor du diese Unterhaltung löschst.', loadMore: 'Ältere Unterhaltungen anzeigen', loadingMore: 'Wird geladen…',
    rename: 'Umbenennen', renameConversation: 'Unterhaltung umbenennen', save: 'Speichern',
    titlePlaceholder: 'Gib dieser Unterhaltung einen Namen',
    dismiss: 'Schließen', errorApprovalExpired: 'Diese Anfrage ist bereits abgelaufen. Selu fragt erneut, falls deine Zustimmung noch nötig ist.',
    errorNotAvailable: 'Diese Aktion ist gerade nicht verfügbar. Selu braucht eventuell einen Neustart oder ein Update.',
    errorRunInProgress: 'Selu arbeitet noch an dieser Unterhaltung. Warte kurz und versuche es dann erneut.',
    errorInvalidPhoto: 'Dieses Foto konnte nicht gelesen werden. Wähle ein JPEG-, PNG-, GIF- oder WebP-Bild.',
    errorPhotoTooLarge: 'Jedes Foto darf höchstens 2 MB groß sein, die gesamte Auswahl höchstens 12 MB.',
    errorTooManyPhotos: 'Du kannst bis zu 10 Fotos auf einmal senden.',
    errorPhotoCommand: 'Fotos können nicht mit einem Befehl gesendet werden. Entferne die Fotos oder sende eine normale Nachricht.',
    errorFileTooLarge: 'Diese Datei ist zu groß. Ein PDF darf höchstens 40 MB groß sein.',
    errorFileUnsupported: 'Im Moment können nur Fotos und PDFs hinzugefügt werden.',
    errorFileLocked: 'Dieses PDF lässt sich nur mit einem Passwort öffnen. Sichere eine Kopie ohne Passwort und füge diese hinzu.',
    errorFileUnreadable: 'Dieses PDF konnte nicht gelesen werden. Vielleicht ist es beschädigt. Sichere es noch einmal und füge es dann erneut hinzu.',
    errorFileTooManyPages: 'Dieses PDF hat mehr als 2.000 Seiten. Teile es auf und füge den Teil hinzu, den du brauchst.',
    errorFileNotFound: 'Eine Datei dieser Nachricht ist nicht mehr da. Füge sie erneut hinzu und sende noch einmal.',
    errorTooManyFiles: 'Du kannst bis zu 5 Dateien auf einmal senden.',
    errorFileCommand: 'Dateien können nicht mit einem Befehl gesendet werden. Entferne die Dateien oder sende eine normale Nachricht.',
    errorCardNotOpen: 'Das ist schon erledigt.', errorCardGone: 'Das gibt es nicht mehr.',
    errorCardActionGone: 'Das wird hier nicht mehr angeboten.', errorCardSnooze: 'Wähle einen Zeitpunkt in den nächsten 30 Tagen.',
    errorServer: 'Bei Selu ist ein Problem aufgetreten. Versuche es bitte gleich noch einmal.', errorSessionExpired: 'Du wurdest abgemeldet. Bitte melde dich erneut an.',
    approvalDenied: 'Okay, Selu überspringt diesen Schritt.', approvalGranted: 'Danke, Selu macht weiter.', conversationDeleted: 'Unterhaltung gelöscht',
    conversationRenamed: 'Unterhaltung umbenannt', errorInvalidTitle: 'Bitte gib der Unterhaltung einen Namen.', errorOffline: 'Selu ist gerade nicht erreichbar. Prüfe deine Verbindung und versuche es erneut.',
    messageNotSent: 'Deine Nachricht wurde nicht gesendet', notifications: 'Benachrichtigungen',
    helpful: 'Hilfreich', notHelpful: 'Nicht hilfreich', feedbackNotSaved: 'Dein Feedback wurde nicht gespeichert',
    commands: 'Befehle', commandsHint: 'Tippe / für Befehle',
    errorFeedbackUnavailable: 'Diese Antwort kann noch nicht bewertet werden. Gib Selu einen Moment und versuche es erneut.',
    yourSelu: 'Dein Selu', system: 'System',
    home: 'Start', today: 'Heute', navWaitingOne: '{label}, 1 wartet', navWaitingMany: '{label}, {count} warten', 
    now: 'Jetzt',
    saveTopic: 'Thema speichern', savedTopic: 'Gespeichertes Thema', nameTopic: 'Thema benennen', nameTopicHint: 'Gib ihm einen Namen, den du später wiedererkennst.',
    unsaveTopic: 'Aus Gespeichert entfernen', topicSaved: 'Thema gespeichert', topicRemoved: 'Aus Gespeichert entfernt',
    openConversation: 'Unterhaltung öffnen',
    homeGreeting: 'Worum kann ich mich kümmern, {name}?', homeGreetingFallback: 'Worum kann ich mich kümmern?',
    homePlaceholder: 'Frag {name} einfach…',
    homeComposerHint: 'Enter zum Senden · Umschalt + Enter für eine neue Zeile', needsAttention: 'In Arbeit',
    welcomeBack: 'Willkommen zurück', loginTitle: 'Bei Selu anmelden',
    loginBody: 'Mach dort weiter, wo du aufgehört hast.', firstRun: 'Ein frischer Anfang', setupTitle: 'Mach Selu zu deinem',
    setupBody: 'Erstelle das erste Konto für dieses Selu.', displayName: 'Dein Name', username: 'Benutzername', password: 'Passwort',
    showPassword: 'Passwort anzeigen', hidePassword: 'Passwort ausblenden', signingIn: 'Einen Moment…', signIn: 'Anmelden', finishSetup: 'Einrichtung abschließen',
    authPrivate: 'Deine Anmeldung bleibt auf diesem Selu.', loadingPage: 'Selu bereitet diese Seite vor.', pageNotFound: 'Diese Seite wurde nicht gefunden.', tryAgainAction: 'Erneut versuchen',
    errorNothingToUndo: 'Das lässt sich nicht zurücknehmen.', errorAlreadyUndone: 'Das wurde schon zurückgenommen.',
    errorUndoUnderway: 'Selu nimmt das gerade schon zurück. Sobald dein Handy erreichbar ist, ist es erledigt.',
    errorUndoFailed: 'Selu konnte das nicht zurücknehmen. Versuch es gleich noch einmal.',
    errorAddressInvalid: 'Das sieht nicht nach einer Webadresse aus. Sie sollte mit https:// beginnen.',
    errorAddressNotPublic: 'Selu kann nur auf Adressen im öffentlichen Internet achten, nicht auf solche in deinem Heimnetz.',
    errorAddressUnreachable: 'Selu konnte die Adresse nicht öffnen. Prüfe sie und versuch es noch einmal.',
    errorAddressTooLarge: 'Diese Seite ist zu groß, um darauf zu achten.',
    errorNotAFeed: 'Unter dieser Adresse gibt es keinen Feed. Selu kann stattdessen auf die Seite achten.',
    errorWatchKindUnknown: 'Das kann eine Seite oder ein Feed sein.',
    errorTooManyWatched: 'Mehr geht gerade nicht. Entferne zuerst etwas, das du nicht mehr brauchst.',
    errorCannotRemoveWatched: 'Das gehört zu etwas, das du verbunden hast, und lässt sich hier nicht entfernen. Du kannst es stattdessen stoppen.',
    errorChoiceGone: 'Diese Auswahl gibt es nicht mehr. Wähle etwas aus der Liste.',
    localModel: 'Ein Modell auf deinem eigenen Rechner',
  },
} as const

export type TranslationKey = keyof typeof translations.en
export type Language = keyof typeof translations
const storage = typeof localStorage === 'undefined' ? null : localStorage
const browserLanguage = typeof navigator === 'undefined' ? 'en' : navigator.language
let language: Language = storage?.getItem('selu.language') === 'de' || (!storage?.getItem('selu.language') && browserLanguage.toLowerCase().startsWith('de')) ? 'de' : 'en'
if (typeof document !== 'undefined') document.documentElement.lang = language
export const t = (key: TranslationKey) => translations[language][key]
export const getLanguage = () => language

const languageListeners = new Set<() => void>()
const subscribeLanguage = (listener: () => void) => {
  languageListeners.add(listener)
  return () => languageListeners.delete(listener)
}

export const useLanguage = () => useSyncExternalStore(subscribeLanguage, getLanguage, getLanguage)

export type TranslationBundle<T extends Record<string, string>> = {
  en: T
  de: { [K in keyof T]: string }
}

export function defineTranslations<const T extends Record<string, string>>(
  en: T,
  de: { [K in keyof T]: string },
): TranslationBundle<T> {
  return { en, de }
}

export function useTranslations<T extends Record<string, string>>(bundle: TranslationBundle<T>): { [K in keyof T]: string } {
  return bundle[useLanguage()]
}

export const setLanguage = (next: Language) => {
  if (language === next) return
  language = next
  storage?.setItem('selu.language', next)
  if (typeof document !== 'undefined') document.documentElement.lang = next
  languageListeners.forEach((listener) => listener())
}
