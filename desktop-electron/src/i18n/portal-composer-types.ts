/** The simplified composer's copy contract (HADESK-378), kept out of the line-capped `types.ts`. */
export interface PortalComposerCopy {
  messageulnclaw: string
  /** The rotating starter lines, each rendered with this chat's agent display name. */
  portalPlaceholders: readonly ((agent: string) => string)[]
  talkToulnclaw: string
  dictate: string
  cancelDictation: string
  stopAndSend: string
  dictationStarted: string
  dictationAdded: string
  dictationCanceled: string
  ulnclawWorking: string
  stopAnnouncement: string
  ulnclawListening: (agent: string) => string
  ulnclawTalking: (agent: string) => string
  announceListening: (agent: string) => string
  announceTalking: (agent: string) => string
  ulnclawMuted: (agent: string) => string
  voiceConversationEnded: string
  fileAdded: (name: string) => string
  voiceOptions: string
  voiceSettings: string
  wakeWordLabel: string
  wakeWordHint: (phrase: string) => string
  addFilesOrLinks: string
  filesAndPhotos: string
  link: string
  attachTipSimple: (paste: string) => string
  attachTipAdvanced: string
  moreOptions: string
  changeModel: string
  queuedForRun: string
}
