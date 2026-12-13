/**
 * Which persisted keys are machine-level UI preferences (#145213).
 *
 * Only these leave localStorage for the machine's shared store, so native
 * Desktop and every browser that opens this machine's Webapp show the same
 * choices. Scoped families keep their scope inside the key name (a
 * `….profile.<name>` or per-connection suffix): only the location changes.
 *
 * Deliberately NOT here (they stay in this browser/window):
 * - credentials, grants and connection config: gateway registry, custom model
 *   endpoints, plugin decisions and preview-script grants, embed permissions;
 * - per-window or per-device runtime state: layout tree, open tiles and tabs,
 *   last route/session, scroll, zoom, pet and popout geometry, keep-awake;
 * - drafts, queues, journals and caches: composer queue, in-flight turns,
 *   pending/prepared submissions, previews, pricing, backend skin cache, the
 *   "provider configured" onboarding cache (each backend answers that itself);
 * - one-off notices: butterbar, update and real-profile prompts.
 */

const SHARED_KEYS: ReadonlySet<string> = new Set([
  // Appearance.
  'ulnclaw-desktop-theme-v2',
  'ulnclaw-desktop-mode-v1',
  'ulnclaw-desktop-profile-themes-v1',
  'ulnclaw-desktop-profile-modes-v1',
  'ulnclaw-desktop-user-themes-v1',
  'ulnclaw.desktop.backdrop.v1',
  'ulnclaw.desktop.chat-text-scale.v1',
  'ulnclaw.desktop.interfaceMode.v1',
  'ulnclaw.desktop.portalAccent.v1',
  'ulnclaw.desktop.portalArtwork.v1',
  'ulnclaw.desktop.portalDensity.v1',
  'ulnclaw.desktop.portalReadingWidth.v1',
  'ulnclaw.desktop.portalSidebarStyle.v1',
  'ulnclaw.desktop.textDirection',
  'ulnclaw.desktop.translucency.v2',
  'ulnclaw.desktop.user-bubble-transparency.v1',
  // Sessions sidebar and profile rail.
  'ulnclaw.desktop.agentShell.v1',
  'ulnclaw.desktop.agentsGroupedByWorkspace',
  'ulnclaw.desktop.profileColors',
  'ulnclaw.desktop.profileOrder',
  'ulnclaw.desktop.profileRailVisible',
  'ulnclaw.desktop.sessionListDensity',
  'ulnclaw.desktop.sessionOrder',
  'ulnclaw.desktop.sessionOrder.manual',
  'ulnclaw.desktop.showAllProfiles',
  'ulnclaw.desktop.sidebarAgentsGrouped.allProfiles',
  'ulnclaw.desktop.sidebarCardRows',
  'ulnclaw.desktop.sidebarGrouping',
  'ulnclaw.desktop.sidebarGrouping.allProfiles',
  'ulnclaw.desktop.sidebarHideMessaging',
  'ulnclaw.desktop.sidebarRowMeta',
  'ulnclaw.desktop.sidebarShowAllSessions',
  'ulnclaw.desktop.sidebarShowArchived',
  'ulnclaw.desktop.sidebarSortKey',
  // Status bar.
  'ulnclaw.desktop.statusbarHidden.v2',
  'ulnclaw.desktop.statusbarOrder.v1',
  'ulnclaw.desktop.statusbarVisible.v2',
  // Transcript and tools.
  'ulnclaw.desktop.hideThreadTimeline',
  'ulnclaw.desktop.reasoning.collapsedByDefault',
  'ulnclaw.desktop.toolView.hideCodeDiffs',
  'ulnclaw.desktop.toolView.technical',
  // Shell, panes and behaviour.
  'ulnclaw.desktop.alwaysExternalLinks.v1',
  'ulnclaw.desktop.capabilities.catalogCardView',
  'ulnclaw.desktop.composerPopout.enabled',
  'ulnclaw.desktop.composerPopout.gesturesEnabled',
  'ulnclaw.desktop.files.showIgnored',
  'ulnclaw.desktop.keybinds',
  'ulnclaw.desktop.layoutPresets.v2',
  'ulnclaw.desktop.panesFlipped',
  'ulnclaw.desktop.tabStripDefault',
  'ulnclaw.desktop.titlebarAppActions',
  // Guidance: what the user already skipped, saw or dismissed does not come
  // back in every new browser or origin (#145600).
  'ulnclaw-onboarding-skipped-v1',
  'ulnclaw.desktop.guidance.v1',
  'ulnclaw.desktop.tips.last.v1',
  'ulnclaw.desktop.tips.next.v1',
  'ulnclaw.desktop.tips.retired.v1',
  'ulnclaw.desktop.tips.rotation.v1',
  'ulnclaw.desktop.tips.shownAt.v1',
  'ulnclaw.desktop.tours.v1',
  // Sound and media.
  'ulnclaw.desktop.autoSpeakReplies',
  'ulnclaw.desktop.completionSoundVariantId',
  'ulnclaw.desktop.hapticsMuted',
  'ulnclaw.desktop.videoPlaybackSpeed',
  // Model picker.
  'ulnclaw.desktop.collapsed-providers',
  'ulnclaw.desktop.favorite-models',
  // visible-models is a diff against known-models: they only make sense together.
  'ulnclaw.desktop.known-models',
  'ulnclaw.desktop.model-presets',
  'ulnclaw.desktop.visible-models'
])

/** Families whose scope rides in the key suffix (gateway aliases/order/collapsed). */
const SHARED_PREFIXES: readonly string[] = ['ulnclaw.desktop.sidebar.gatewayGroups.v1.']

export function isSharedPreferenceKey(key: string): boolean {
  return SHARED_KEYS.has(key) || SHARED_PREFIXES.some(prefix => key.startsWith(prefix))
}
