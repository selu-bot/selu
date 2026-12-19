import { defineTranslations } from '../../i18n'
import type { VoiceEnding, VoiceState } from './session'

/** The words of a voice conversation. The same terms the iPhone app uses, wherever the two say the same thing. */
export const voiceCopy = defineTranslations({
  talkingWith: 'Talking with {name}',
  microphone: 'Allow the microphone',
  microphoneHint: 'Your browser is asking whether {name} may hear you.',
  connecting: 'Getting ready…',
  listening: 'I’m listening',
  thinking: '{name} is working',
  speaking: '{name} is speaking',
  reconnecting: 'Reconnecting…',
  reconnectingHint: 'Nothing you said is lost. It goes on as soon as the connection is back.',
  hint: 'Just talk — you can speak while {name} is speaking, too.',
  hintTurns: 'Just talk. This browser can’t listen while {name} is speaking, so wait until it has finished.',
  hintMuted: '{name} can’t hear you right now.',
  muted: 'Microphone off',
  mute: 'Mute',
  unmute: 'Unmute',
  stop: 'Stop the answer',
  end: 'End',
  soundBlocked: 'Your browser is holding the sound back.',
  soundOn: 'Turn sound on',
  privacy: 'While you talk, what the microphone hears goes to your Selu and the voice service set up there. Nothing is recorded in this browser.',
  youAreSaying: 'You, speaking',
  seluIsSaying: '{name}, speaking',
  questionTitle: 'Your confirmation is needed',
  questionSpoken: 'Say yes or no — or choose here.',
  questionTap: 'This one needs your answer here. A spoken yes isn’t enough.',
  questionMuted: 'Choose your answer — or switch the microphone back on and say it.',
  yes: 'Yes, go ahead',
  no: 'No',
  answerNotTaken: 'Your answer didn’t get through',
  endedTitle: 'Voice ended',
  problemTitle: 'Voice needs a moment',
  again: 'Start talking',
  close: 'Close',
  endedSilence: 'It was quiet for a while, so the conversation ended.',
  endedReplaced: 'This conversation is now being held somewhere else — in another window or on your phone.',
  endedVoiceUnavailable: 'Your Selu’s own voice can’t be reached right now. You can write instead.',
  endedConnection: 'The connection was interrupted. Try again when you’re ready.',
  endedStopped: 'The conversation stopped unexpectedly. Try again in a moment.',
  endedMicrophoneDenied: 'Microphone access is off. Allow it for this page in your browser, then try again.',
  endedNoMicrophone: 'No microphone was found. Connect one, then try again.',
  endedAudio: 'The microphone or speakers aren’t available right now. Try again in a moment.',
  endedInsecure: 'Your browser only lets a page use the microphone over a secure address. Open Selu with an address that starts with https://, or on the computer it runs on.',
  endedUnsupported: 'This browser can’t hold a voice conversation. A current Chrome, Edge, Firefox or Safari can.',
  endedConversationGone: 'This chat is no longer available. Start a new chat to keep talking.',
  endedSignedOut: 'You’re signed out. Sign in again to keep talking.',
}, {
  talkingWith: 'Gespräch mit {name}',
  microphone: 'Mikrofon erlauben',
  microphoneHint: 'Dein Browser fragt, ob {name} dich hören darf.',
  connecting: 'Wird vorbereitet …',
  listening: 'Ich höre zu',
  thinking: '{name} kümmert sich darum',
  speaking: '{name} antwortet',
  reconnecting: 'Verbindung wird wiederhergestellt …',
  reconnectingHint: 'Nichts von dem, was du gesagt hast, geht verloren. Es geht weiter, sobald die Verbindung wieder da ist.',
  hint: 'Sprich einfach – auch während {name} spricht.',
  hintTurns: 'Sprich einfach. Dieser Browser kann nicht zuhören, während {name} spricht – warte also, bis es fertig ist.',
  hintMuted: '{name} hört dich gerade nicht.',
  muted: 'Mikrofon aus',
  mute: 'Mikrofon aus',
  unmute: 'Mikrofon an',
  stop: 'Antwort stoppen',
  end: 'Beenden',
  soundBlocked: 'Dein Browser hält den Ton zurück.',
  soundOn: 'Ton einschalten',
  privacy: 'Während du sprichst, geht das, was das Mikrofon hört, an dein Selu und den dort eingerichteten Sprachdienst. In diesem Browser wird nichts aufgezeichnet.',
  youAreSaying: 'Du sprichst',
  seluIsSaying: '{name} spricht',
  questionTitle: 'Deine Bestätigung ist nötig',
  questionSpoken: 'Sag Ja oder Nein – oder wähle hier.',
  questionTap: 'Das musst du hier beantworten. Ein gesprochenes Ja reicht nicht.',
  questionMuted: 'Wähle deine Antwort – oder schalte das Mikrofon wieder ein und sag sie.',
  yes: 'Ja, mach das',
  no: 'Nein',
  answerNotTaken: 'Deine Antwort ist nicht angekommen',
  endedTitle: 'Sprachgespräch beendet',
  problemTitle: 'Das Sprachgespräch braucht einen Moment',
  again: 'Lossprechen',
  close: 'Schließen',
  endedSilence: 'Es war eine Weile still, deshalb wurde das Gespräch beendet.',
  endedReplaced: 'Dieses Gespräch wird jetzt woanders geführt – in einem anderen Fenster oder auf deinem Handy.',
  endedVoiceUnavailable: 'Die eigene Stimme deines Selu ist gerade nicht erreichbar. Du kannst stattdessen schreiben.',
  endedConnection: 'Die Verbindung wurde unterbrochen. Versuch es noch einmal, wenn du bereit bist.',
  endedStopped: 'Das Gespräch wurde unerwartet beendet. Versuch es gleich noch einmal.',
  endedMicrophoneDenied: 'Der Mikrofonzugriff ist ausgeschaltet. Erlaube ihn für diese Seite in deinem Browser und versuche es noch einmal.',
  endedNoMicrophone: 'Es wurde kein Mikrofon gefunden. Schließe eines an und versuche es noch einmal.',
  endedAudio: 'Mikrofon oder Lautsprecher sind gerade nicht verfügbar. Versuch es gleich noch einmal.',
  endedInsecure: 'Dein Browser erlaubt einer Seite das Mikrofon nur über eine sichere Adresse. Öffne Selu über eine Adresse, die mit https:// beginnt, oder direkt auf dem Computer, auf dem es läuft.',
  endedUnsupported: 'Dieser Browser kann kein Sprachgespräch führen. Ein aktueller Chrome, Edge, Firefox oder Safari kann es.',
  endedConversationGone: 'Dieser Chat ist nicht mehr verfügbar. Starte einen neuen Chat, um weiterzusprechen.',
  endedSignedOut: 'Du bist abgemeldet. Melde dich wieder an, um weiterzusprechen.',
})

export type VoiceCopy = { [K in keyof typeof voiceCopy.en]: string }

/** The sentence about why a conversation is over. The person's own ending has none. */
export function endingSentence(ending: VoiceEnding | null, copy: VoiceCopy): string | null {
  switch (ending) {
    case 'silence': return copy.endedSilence
    case 'replaced': return copy.endedReplaced
    case 'voice_unavailable': return copy.endedVoiceUnavailable
    case 'connection': return copy.endedConnection
    case 'stopped': return copy.endedStopped
    case 'microphone_denied': return copy.endedMicrophoneDenied
    case 'no_microphone': return copy.endedNoMicrophone
    case 'audio': return copy.endedAudio
    case 'insecure': return copy.endedInsecure
    case 'unsupported': return copy.endedUnsupported
    case 'conversation_gone': return copy.endedConversationGone
    case 'signed_out': return copy.endedSignedOut
    default: return null
  }
}

/** Endings after which starting again right here makes sense. */
export function canStartAgain(ending: VoiceEnding | null): boolean {
  return ending === 'silence' || ending === 'replaced' || ending === 'connection' || ending === 'stopped'
    || ending === 'microphone_denied' || ending === 'no_microphone' || ending === 'audio'
}

/** The two lines of the voice bar: what is going on, and what the person can do. */
export function statusOf(state: VoiceState, copy: VoiceCopy, name: string): { title: string; hint: string } {
  const named = (value: string) => value.replace('{name}', name)
  const talkHint = state.muted ? named(copy.hintMuted) : named(state.takesTurns ? copy.hintTurns : copy.hint)
  switch (state.phase) {
    case 'microphone': return { title: copy.microphone, hint: named(copy.microphoneHint) }
    case 'connecting': return { title: copy.connecting, hint: copy.privacy }
    case 'reconnecting': return { title: copy.reconnecting, hint: copy.reconnectingHint }
    case 'thinking': return { title: named(copy.thinking), hint: talkHint }
    // The Selu's own words for what it works on, shown as they are.
    case 'working': return { title: state.label || named(copy.thinking), hint: talkHint }
    case 'speaking': return { title: named(copy.speaking), hint: talkHint }
    case 'ended': return {
      title: state.ending === 'silence' || state.ending === 'replaced' ? copy.endedTitle : copy.problemTitle,
      hint: endingSentence(state.ending, copy) ?? '',
    }
    default: return { title: state.muted ? copy.muted : copy.listening, hint: talkHint }
  }
}
