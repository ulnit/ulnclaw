import { contextBridge, ipcRenderer, webFrame, webUtils } from 'electron'

import { unwrapCloudSignInIpc } from '../shared/src/cloud-signin-ipc'

import type { DesktopDefaultProfileChange, DesktopProfileRoute } from './desktop-profile'
import type { GatewayServiceBridge, GatewayServiceStatus } from './gateway-service-types'
import type { HudModifierApi, HudModifierStatus } from './hud-modifier-types'
import { customWindowControlsEnabled } from './window-controls'

// Which translucency the OS can back. Asked synchronously because the renderer
// needs it before its first paint, and answered by main because deciding it
// needs `os.release()` — a sandboxed preload may only require electron, events,
// timers and url, so importing node:os here throws before contextBridge runs
// and takes the ENTIRE bridge down with it (window.ulnclawDesktop undefined =>
// "Desktop IPC bridge is unavailable"). No reply means no glass, which degrades
// to an ordinary opaque window rather than a page thinned over nothing.
const translucencySupport = ipcRenderer.sendSync('ulnclaw:translucency:support')
const hudWindowing = ipcRenderer.sendSync('ulnclaw:hud:windowing')
const hudNativeDrag = hudWindowing?.nativeDrag === true

const launchFlags: { localModels?: boolean; assumeFreshInstall?: boolean; launchId?: string } | undefined =
  ipcRenderer.sendSync('ulnclaw:feature-flags')

// Local, sanitized skin payload for the first renderer theme paint. This does
// not wait on `gateway.ready`, so an unreachable remote primary cannot force
// the built-in palette over the skin configured on this machine.
const localSkin = ipcRenderer.sendSync('ulnclaw:skin:local')

// This machine's UI preferences store (#145213), read before the first paint so
// a preference set in another window or in this machine's Webapp paints at once.
const uiPreferencesSnapshot = ipcRenderer.sendSync('ulnclaw:ui-preferences:snapshot')

contextBridge.exposeInMainWorld('ulnclawDesktop', {
  glassSupported: translucencySupport?.glass === true,
  translucencySupported: translucencySupport?.translucency === true,
  // Launch-flag fact: the app was started with --local, so the renderer may
  // show the local-models surfaces. Static for the window's lifetime.
  localModelsEnabled: launchFlags?.localModels === true,
  // Dev-only launch fact: an unpackaged app started with --fresh-install, so
  // onboarding treats this launch as a fresh install. Always false when packaged.
  assumeFreshInstall: launchFlags?.assumeFreshInstall === true,
  // This app launch's id: the same in every window until the app quits.
  launchId: typeof launchFlags?.launchId === 'string' ? launchFlags.launchId : undefined,
  localSkin: localSkin && typeof localSkin === 'object' ? localSkin : null,
  uiPreferences: {
    snapshot: uiPreferencesSnapshot && typeof uiPreferencesSnapshot === 'object' ? uiPreferencesSnapshot : null,
    read: () => ipcRenderer.invoke('ulnclaw:ui-preferences:read'),
    write: payload => ipcRenderer.invoke('ulnclaw:ui-preferences:write', payload),
    onChanged: callback => {
      const listener = (_event, snapshot) => callback(snapshot)
      ipcRenderer.on('ulnclaw:ui-preferences:changed', listener)

      return () => ipcRenderer.removeListener('ulnclaw:ui-preferences:changed', listener)
    }
  },
  getConnection: (profile, opts) => ipcRenderer.invoke('ulnclaw:connection', profile, opts).then(unwrapCloudSignInIpc),
  // Loopback origin that hosts YouTube's player for the file:// renderer.
  getEmbedHostOrigin: () => ipcRenderer.invoke('ulnclaw:embed-host:origin'),
  // Registry-scoped backend resolution: { connectionId, profile } → descriptor.
  getConnectionFor: payload => ipcRenderer.invoke('ulnclaw:connection:for', payload).then(unwrapCloudSignInIpc),
  getProfileRoutes: (profiles, connectionId) =>
    ipcRenderer.invoke('ulnclaw:plugin-profile-routes', profiles, connectionId),
  revalidateConnection: (opts?: { connectionId?: null | string; force?: boolean; primary?: boolean }) =>
    ipcRenderer.invoke('ulnclaw:connection:revalidate', opts),
  getGatewayWsUrl: (profile, options) =>
    ipcRenderer
      .invoke('ulnclaw:gateway:ws-url', profile, options?.wake ? { wake: true } : undefined)
      .then(unwrapCloudSignInIpc),
  // Registry-scoped fresh WS URL: { connectionId, profile } → result shape of
  // getGatewayWsUrl, minted against that connection's backend.
  getGatewayWsUrlFor: payload => ipcRenderer.invoke('ulnclaw:gateway:ws-url-for', payload).then(unwrapCloudSignInIpc),
  // { connectionId, profile, pluginId, path } → one-use local plugin socket URL, null, or { refused: 'permission' }.
  getPluginWsUrl: payload => ipcRenderer.invoke('ulnclaw:plugin:ws-url', payload),
  // Union agent roster across every registered connection.
  getAgentRoster: () => ipcRenderer.invoke('ulnclaw:agents:roster'),
  openSessionWindow: (sessionId, opts) => ipcRenderer.invoke('ulnclaw:window:openSession', sessionId, opts),
  openSessionInTerminal: (sessionId, opts) => ipcRenderer.invoke('ulnclaw:window:openInTerminal', sessionId, opts),
  openWindow: (options?: DesktopProfileRoute) => ipcRenderer.invoke('ulnclaw:window:openInstance', options),
  openBrowserWindow: tabId => ipcRenderer.invoke('ulnclaw:window:openBrowser', tabId),
  windowRelay: {
    send: payload => ipcRenderer.send('ulnclaw:window:relay', payload),
    onMessage: callback => {
      const listener = (_event, payload) => callback(payload)
      ipcRenderer.on('ulnclaw:window:relay', listener)

      return () => ipcRenderer.removeListener('ulnclaw:window:relay', listener)
    }
  },
  onBrowserPopoutClosed: callback => {
    const listener = (_event, tabId) => callback(tabId)
    ipcRenderer.on('ulnclaw:browser-popout:closed', listener)

    return () => ipcRenderer.removeListener('ulnclaw:browser-popout:closed', listener)
  },
  claimAmbientCue: key => ipcRenderer.invoke('ulnclaw:ambient:claim', key),
  windowControls: {
    custom: customWindowControlsEnabled(),
    minimize: () => ipcRenderer.send('ulnclaw:window-control', 'minimize'),
    toggleMaximize: () => ipcRenderer.send('ulnclaw:window-control', 'toggle-maximize'),
    close: () => ipcRenderer.send('ulnclaw:window-control', 'close')
  },
  wakeIndicator: {
    getState: () => ipcRenderer.invoke('ulnclaw:wake-indicator:get'),
    setState: state => ipcRenderer.send('ulnclaw:wake-indicator:set', state),
    onState: callback => {
      const listener = (_event, state) => callback(state)
      ipcRenderer.on('ulnclaw:wake-indicator:state', listener)

      return () => ipcRenderer.removeListener('ulnclaw:wake-indicator:state', listener)
    }
  },
  chatOnboarding: {
    size: mode => ipcRenderer.send('ulnclaw:window:size', mode)
  },
  petOverlay: {
    // Main renderer → main process: window lifecycle + drag. `request` is
    // `{ bounds, screen }`; resolves with the screen bounds it actually used.
    open: request => ipcRenderer.invoke('ulnclaw:pet-overlay:open', request),
    close: () => ipcRenderer.invoke('ulnclaw:pet-overlay:close'),
    setBounds: bounds => ipcRenderer.send('ulnclaw:pet-overlay:set-bounds', bounds),
    setIgnoreMouse: ignore => ipcRenderer.send('ulnclaw:pet-overlay:ignore-mouse', ignore),
    // Flip the overlay focusable (and focus it) while the composer needs keys.
    setFocusable: focusable => ipcRenderer.send('ulnclaw:pet-overlay:set-focusable', focusable),
    // Main renderer → overlay (forwarded by main): push the latest pet state.
    pushState: payload => ipcRenderer.send('ulnclaw:pet-overlay:state', payload),
    // Overlay → main renderer (forwarded by main): pop back in / composer submit.
    control: payload => ipcRenderer.send('ulnclaw:pet-overlay:control', payload),
    // Overlay subscribes to state pushes.
    onState: callback => {
      const listener = (_event, payload) => callback(payload)
      ipcRenderer.on('ulnclaw:pet-overlay:state', listener)

      return () => ipcRenderer.removeListener('ulnclaw:pet-overlay:state', listener)
    },
    // Main renderer subscribes to overlay control messages.
    onControl: callback => {
      const listener = (_event, payload) => callback(payload)
      ipcRenderer.on('ulnclaw:pet-overlay:control', listener)

      return () => ipcRenderer.removeListener('ulnclaw:pet-overlay:control', listener)
    }
  },
  // HUD mode: the chrome-free floating chat. A full app renderer (own gateway)
  // sized as a floating bar, so it mounts the real composer. Main owns the
  // window; `onChanged` keeps every window's toggle truthful.
  hud: {
    nativeDrag: hudNativeDrag,
    windowing: {
      clientPlacement: hudWindowing?.clientPlacement !== false,
      controlDrag: hudWindowing?.controlDrag === true,
      nativeDrag: hudNativeDrag,
      solid: hudWindowing?.solid === true,
      workspaceTransfer: hudWindowing?.workspaceTransfer === true
    },
    open: request => ipcRenderer.invoke('ulnclaw:hud:open', request),
    close: () => ipcRenderer.invoke('ulnclaw:hud:close'),
    setIgnoreMouse: ignore => ipcRenderer.send('ulnclaw:hud:ignore-mouse', ignore),
    beginMove: () => ipcRenderer.send('ulnclaw:hud:begin-move'),
    endMove: () => ipcRenderer.send('ulnclaw:hud:end-move'),
    moveBy: delta => ipcRenderer.send('ulnclaw:hud:move-by', delta),
    setWorkspaceTransfer: transferring => ipcRenderer.send('ulnclaw:hud:workspace-transfer', transferring),
    setBounds: bounds => ipcRenderer.send('ulnclaw:hud:set-bounds', bounds),
    resetLayout: () => ipcRenderer.invoke('ulnclaw:hud:reset-layout'),
    // Whether the band covers the window below the bar. Main pairs it with the
    // user's translucency setting to decide the native frost (macOS vibrancy /
    // Windows 11 DWM backdrop) — see hudFrostFor.
    setFrost: showing => ipcRenderer.invoke('ulnclaw:hud:frost', showing),
    // The HUD tells main which session it is on; main hands that back to the
    // app window when the HUD closes, so the app can re-home onto it.
    setSession: sessionId => ipcRenderer.send('ulnclaw:hud:session', sessionId),
    onGoto: callback => {
      const listener = (_event, sessionId) => callback(sessionId)
      ipcRenderer.on('ulnclaw:hud:goto', listener)

      return () => ipcRenderer.removeListener('ulnclaw:hud:goto', listener)
    },
    onChanged: callback => {
      const listener = (_event, state) => callback(state)
      ipcRenderer.on('ulnclaw:hud:changed', listener)

      return () => ipcRenderer.removeListener('ulnclaw:hud:changed', listener)
    },
    // Linux only, and silent elsewhere: where the cursor is, in page
    // coordinates, or null when it has left the window. Stands in for the
    // mousemove that `setIgnoreMouseEvents(true, { forward: true })` delivers on
    // macOS and Windows but not here.
    onCursor: callback => {
      const listener = (_event, point) => callback(point)
      ipcRenderer.on('ulnclaw:hud:cursor', listener)

      return () => ipcRenderer.removeListener('ulnclaw:hud:cursor', listener)
    },
    // Main's game-overlay watch: whether a fullscreen app (a game) is under
    // the HUD, so the renderer can step back to the low-opacity overlay
    // treatment while one owns the screen.
    onGameOverlay: callback => {
      const listener = (_event, state) => callback(state)
      ipcRenderer.on('ulnclaw:hud:game-overlay', listener)

      return () => ipcRenderer.removeListener('ulnclaw:hud:game-overlay', listener)
    }
  },
  hudModifier: {
    getSettings: () => ipcRenderer.invoke('ulnclaw:hud-modifier:settings:get'),
    setEnabled: enabled => ipcRenderer.invoke('ulnclaw:hud-modifier:settings:set', enabled),
    openPermissionSettings: () => ipcRenderer.invoke('ulnclaw:hud-modifier:permission'),
    onStatus: callback => {
      const listener = (_event: Electron.IpcRendererEvent, status: HudModifierStatus) => callback(status)
      ipcRenderer.on('ulnclaw:hud-modifier:status', listener)

      return () => ipcRenderer.removeListener('ulnclaw:hud-modifier:status', listener)
    }
  } satisfies HudModifierApi,
  // macOS native screenshot gesture; captures require a main-issued request.
  screenshot:
    process.platform === 'darwin'
      ? {
          getSettings: () => ipcRenderer.invoke('ulnclaw:screenshot:settings:get'),
          setEnabled: enabled => ipcRenderer.invoke('ulnclaw:screenshot:settings:set', enabled),
          openPermissionSettings: kind => ipcRenderer.invoke('ulnclaw:screenshot:permission', kind),
          capture: requestId => ipcRenderer.invoke('ulnclaw:screenshot:capture', requestId),
          onStatus: callback => {
            const listener = (_event, status) => callback(status)
            ipcRenderer.on('ulnclaw:screenshot:status', listener)

            return () => ipcRenderer.removeListener('ulnclaw:screenshot:status', listener)
          },
          onRequest: callback => {
            const channel = 'ulnclaw:screenshot:request'
            const listener = (_event, requestId) => callback(requestId)

            if (ipcRenderer.listenerCount(channel) === 0) {
              ipcRenderer.send('ulnclaw:screenshot:subscribe', true)
            }

            ipcRenderer.on(channel, listener)

            return () => {
              ipcRenderer.removeListener(channel, listener)

              if (ipcRenderer.listenerCount(channel) === 0) {
                ipcRenderer.send('ulnclaw:screenshot:subscribe', false)
              }
            }
          }
        }
      : undefined,
  // Quick Entry: the global-hotkey mini composer window. Main owns the OS
  // shortcut + the persisted preference; the quick window only captures text
  // and hands it back, and the primary renderer submits it through the normal
  // prompt path.
  quickEntry: {
    getSettings: () => ipcRenderer.invoke('ulnclaw:quick-entry:settings:get'),
    setSettings: patch => ipcRenderer.invoke('ulnclaw:quick-entry:settings:set', patch),
    // Invoke returns the delivery result so the draft is not lost (#85590).
    submit: payload => ipcRenderer.invoke('ulnclaw:quick-entry:submit', payload),
    // Main cannot invoke the primary renderer, so it receives this ack (#85590).
    ackSubmit: (correlationId, result) => ipcRenderer.send('ulnclaw:quick-entry:ack', { correlationId, result }),
    dismiss: () => ipcRenderer.send('ulnclaw:quick-entry:dismiss'),
    // Primary renderer → main → quick window: gateway connection state + the
    // recent-session options the target picker offers. Main caches the latest
    // payload so a freshly spawned quick window starts from truth.
    pushState: payload => ipcRenderer.send('ulnclaw:quick-entry:state', payload),
    // Quick window subscribes to those pushes.
    onState: callback => {
      const listener = (_event, payload) => callback(payload)
      ipcRenderer.on('ulnclaw:quick-entry:state', listener)

      return () => ipcRenderer.removeListener('ulnclaw:quick-entry:state', listener)
    },
    // Main → primary renderer: a submit captured by the quick window.
    onSubmit: callback => {
      const listener = (_event, payload) => callback(payload)
      ipcRenderer.on('ulnclaw:quick-entry:submit', listener)

      return () => ipcRenderer.removeListener('ulnclaw:quick-entry:submit', listener)
    },
    // Main → quick window: you were just summoned (reset draft + refocus).
    onShown: callback => {
      const listener = () => callback()
      ipcRenderer.on('ulnclaw:quick-entry:shown', listener)

      return () => ipcRenderer.removeListener('ulnclaw:quick-entry:shown', listener)
    },
    // Main → quick window: the outcome of a submit whose relay already timed
    // out. Delivery is now KNOWN — reconcile the unknown state instead of
    // leaving the user to resend a prompt that may already be delivered.
    onLateResult: callback => {
      const listener = (_event, payload) => callback(payload)
      ipcRenderer.on('ulnclaw:quick-entry:late-result', listener)

      return () => ipcRenderer.removeListener('ulnclaw:quick-entry:late-result', listener)
    }
  },
  getBootProgress: () => ipcRenderer.invoke('ulnclaw:boot-progress:get'),
  getConnectionConfig: profile => ipcRenderer.invoke('ulnclaw:connection-config:get', profile),
  saveConnectionConfig: payload => ipcRenderer.invoke('ulnclaw:connection-config:save', payload),
  applyConnectionConfig: payload => ipcRenderer.invoke('ulnclaw:connection-config:apply', payload),
  testConnectionConfig: payload => ipcRenderer.invoke('ulnclaw:connection-config:test', payload),
  // Plugin SDK host.setProfileBackend / clearProfileBackend: main confirms
  // natively before a plugin's backend serves, or stops serving, a profile.
  setProfileBackend: payload => ipcRenderer.invoke('ulnclaw:profile-backend:set', payload),
  confirmSetProfileBackend: payload => ipcRenderer.invoke('ulnclaw:profile-backend:confirm-set', payload),
  clearProfileBackend: payload => ipcRenderer.invoke('ulnclaw:profile-backend:clear', payload),
  confirmClearProfileBackend: payload => ipcRenderer.invoke('ulnclaw:profile-backend:confirm-clear', payload),
  // Opt-in OS-keychain encryption for stored gateway secrets (default off —
  // see secret-storage-policy.ts). get never touches the OS keychain.
  getSecretStorageEncryption: () => ipcRenderer.invoke('ulnclaw:secret-storage:get'),
  setSecretStorageEncryption: (on: boolean) => ipcRenderer.invoke('ulnclaw:secret-storage:set', on),
  // v2 multi-connection registry: named agent sources (local / remote / cloud / ssh).
  connections: {
    list: () => ipcRenderer.invoke('ulnclaw:connections:list'),
    save: payload => ipcRenderer.invoke('ulnclaw:connections:save', payload),
    remove: id => ipcRenderer.invoke('ulnclaw:connections:remove', id),
    setPrimary: id => ipcRenderer.invoke('ulnclaw:connections:set-primary', id),
    setLaunchMode: mode => ipcRenderer.invoke('ulnclaw:connections:set-launch-mode', mode),
    setLastUsed: id => ipcRenderer.invoke('ulnclaw:connections:set-last-used', id),
    test: id => ipcRenderer.invoke('ulnclaw:connections:test', id),
    updateManaged: id => ipcRenderer.invoke('ulnclaw:connections:update-managed', id),
    // Fan out `ulnclaw update` to every eligible registered connection.
    // Optional excludeIds skips rows the caller updates through another path.
    updateAll: options => ipcRenderer.invoke('ulnclaw:connections:update-all', options),
    // Registry lifecycle push (main → renderer): a connection was removed or
    // materially edited, so secondaries scoped to it must be disposed (and,
    // for edits, re-dialed at the new target).
    onChanged: callback => {
      const listener = (_event, payload) => callback(payload)
      ipcRenderer.on('ulnclaw:connections:changed', listener)

      return () => ipcRenderer.removeListener('ulnclaw:connections:changed', listener)
    }
  },
  sshConfigHosts: () => ipcRenderer.invoke('ulnclaw:ssh-config:hosts'),
  sshResolveHost: host => ipcRenderer.invoke('ulnclaw:ssh-config:resolve', host),
  probeConnectionConfig: remoteUrl => ipcRenderer.invoke('ulnclaw:connection-config:probe', remoteUrl),
  // `options` lets a registry-editor draft sign in BEFORE it is saved: the
  // main process settles the draft's connection id up front so the login
  // window writes into the per-connection cookie jar the saved entry will
  // read (not the legacy shared jar an unsaved URL would fall back to).
  oauthLoginConnectionConfig: (remoteUrl, options) =>
    ipcRenderer.invoke('ulnclaw:connection-config:oauth-login', remoteUrl, options),
  oauthLogoutConnectionConfig: remoteUrl => ipcRenderer.invoke('ulnclaw:connection-config:oauth-logout', remoteUrl),
  // ulnclaw Cloud: one system-browser sign-in powers discovery + silent
  // per-agent sign-in (portal token exchange).
  cloud: {
    status: () => ipcRenderer.invoke('ulnclaw:cloud:status'),
    login: () => ipcRenderer.invoke('ulnclaw:cloud:login'),
    cancelLogin: () => ipcRenderer.invoke('ulnclaw:cloud:login-cancel'),
    loginUrl: () => ipcRenderer.invoke('ulnclaw:cloud:login-url'),
    logout: () => ipcRenderer.invoke('ulnclaw:cloud:logout'),
    discover: () => ipcRenderer.invoke('ulnclaw:cloud:discover'),
    agentSignIn: (dashboardUrl, agentId) => ipcRenderer.invoke('ulnclaw:cloud:agent-sign-in', dashboardUrl, agentId)
  },
  profile: {
    getDefault: () => ipcRenderer.invoke('ulnclaw:profile:default:get'),
    setDefault: (route: DesktopProfileRoute) => ipcRenderer.invoke('ulnclaw:profile:default:set', route),
    onDefaultChanged: (callback: (route: DesktopProfileRoute | null, change?: DesktopDefaultProfileChange) => void) => {
      const listener = (
        _event: Electron.IpcRendererEvent,
        route: DesktopProfileRoute | null,
        change?: DesktopDefaultProfileChange
      ) => callback(route, change)
      ipcRenderer.on('ulnclaw:profile:default:changed', listener)

      return () => ipcRenderer.removeListener('ulnclaw:profile:default:changed', listener)
    },
    get: () => ipcRenderer.invoke('ulnclaw:profile:get'),
    remember: name => ipcRenderer.invoke('ulnclaw:profile:remember', name),
    importConnections: (record: Record<string, string>) =>
      ipcRenderer.invoke('ulnclaw:profile:connections:import', record),
    rememberConnection: (connectionId: string, profile: string) =>
      ipcRenderer.invoke('ulnclaw:profile:connections:remember', connectionId, profile),
    set: name => ipcRenderer.invoke('ulnclaw:profile:set', name)
  },
  // Main answers with its envelope (apps/shared/src/cloud-signin-ipc.ts): the
  // remote body, a refused Cloud sign-in, or an expected 404 (which Electron
  // would otherwise log with a stack), each its own variant, never by shape.
  api: request => ipcRenderer.invoke('ulnclaw:api', request).then(unwrapCloudSignInIpc),
  notify: payload => ipcRenderer.invoke('ulnclaw:notify', payload),
  notifySupported: () => ipcRenderer.invoke('ulnclaw:notify:supported'),
  claimStartupLatency: () => ipcRenderer.invoke('ulnclaw:startup-latency:claim'),
  requestMicrophoneAccess: () => ipcRenderer.invoke('ulnclaw:requestMicrophoneAccess'),
  readWindowBelow: () => ipcRenderer.invoke('ulnclaw:window:readBelow'),
  readFileDataUrl: filePath => ipcRenderer.invoke('ulnclaw:readFileDataUrl', filePath),
  readFileDataUrlForAttach: filePath => ipcRenderer.invoke('ulnclaw:readFileDataUrlForAttach', filePath),
  dataUrlReadMax: {
    get: () => ipcRenderer.invoke('ulnclaw:data-url-read-max:get'),
    set: maxMb => ipcRenderer.invoke('ulnclaw:data-url-read-max:set', maxMb)
  },
  readFileText: filePath => ipcRenderer.invoke('ulnclaw:readFileText', filePath),
  readPluginSource: (filePath: string) => ipcRenderer.invoke('ulnclaw:readPluginSource', filePath),
  selectPaths: options => ipcRenderer.invoke('ulnclaw:selectPaths', options),
  selectSavePath: options => ipcRenderer.invoke('ulnclaw:selectSavePath', options),
  saveTextFileAs: request => ipcRenderer.invoke('ulnclaw:saveTextFileAs', request),
  writeClipboard: text => ipcRenderer.invoke('ulnclaw:writeClipboard', text),
  readClipboard: () => ipcRenderer.invoke('ulnclaw:readClipboard'),
  saveGatewayFile: payload => ipcRenderer.invoke('ulnclaw:saveGatewayFile', payload),
  saveImageFromUrl: url => ipcRenderer.invoke('ulnclaw:saveImageFromUrl', url),
  contextMenuEdit: command => ipcRenderer.invoke('ulnclaw:context-menu:edit', command),
  contextMenuCopyImage: () => ipcRenderer.invoke('ulnclaw:context-menu:copy-image'),
  contextMenuSpellcheck: action => ipcRenderer.invoke('ulnclaw:context-menu:spellcheck', action),
  contextMenuGuestAddWord: payload => ipcRenderer.invoke('ulnclaw:context-menu:guest-add-word', payload),
  spellcheckDictionary: (op, word) => ipcRenderer.invoke('ulnclaw:spellcheck:dictionary', { op, word }),
  onContextMenuSpellcheck: callback => {
    const listener = (_event, payload) => callback(payload)
    ipcRenderer.on('ulnclaw:context-menu-spellcheck', listener)

    return () => ipcRenderer.removeListener('ulnclaw:context-menu-spellcheck', listener)
  },
  saveImageBuffer: (data, ext, name) => ipcRenderer.invoke('ulnclaw:saveImageBuffer', { data, ext, name }),
  capturePreview: payload => ipcRenderer.invoke('ulnclaw:capturePreview', payload),
  savePastedText: text => ipcRenderer.invoke('ulnclaw:savePastedText', { text }),
  saveClipboardImage: () => ipcRenderer.invoke('ulnclaw:saveClipboardImage'),
  getPathForFile: file => {
    try {
      return webUtils.getPathForFile(file) || ''
    } catch {
      return ''
    }
  },
  normalizePreviewTarget: (target, baseDir) => ipcRenderer.invoke('ulnclaw:normalizePreviewTarget', target, baseDir),
  watchPreviewFile: url => ipcRenderer.invoke('ulnclaw:watchPreviewFile', url),
  watchDirectory: dir => ipcRenderer.invoke('ulnclaw:watchDirectory', dir),
  stopPreviewFileWatch: id => ipcRenderer.invoke('ulnclaw:stopPreviewFileWatch', id),
  setActiveWork: payload => ipcRenderer.send('ulnclaw:active-work', payload),
  scheduleStreamWorkWake: (token, delayMs) => ipcRenderer.send('ulnclaw:stream-work-wake', { token, delayMs }),
  onStreamWorkWake: callback => {
    const listener = (_event, token) => callback(token)
    ipcRenderer.on('ulnclaw:stream-work-ready', listener)

    return () => ipcRenderer.removeListener('ulnclaw:stream-work-ready', listener)
  },
  setTitleBarTheme: payload => ipcRenderer.send('ulnclaw:titlebar-theme', payload),
  setNativeTheme: mode => ipcRenderer.send('ulnclaw:native-theme', mode),
  setTranslucency: payload => ipcRenderer.send('ulnclaw:translucency', payload),
  setKeepAwake: mode => ipcRenderer.send('ulnclaw:keep-awake', mode),
  // Once per computer, after a timed sleep interrupted a turn with keep-awake off.
  onKeepAwakeOffer: callback => {
    const listener = () => callback()
    ipcRenderer.on('ulnclaw:keep-awake-offer', listener)

    return () => ipcRenderer.removeListener('ulnclaw:keep-awake-offer', listener)
  },
  minimizeToTray: {
    get: () => ipcRenderer.invoke('ulnclaw:minimize-to-tray:get'),
    set: on => ipcRenderer.invoke('ulnclaw:minimize-to-tray:set', on),
    onChanged: callback => {
      const listener = (_event, status) => callback(status)
      ipcRenderer.on('ulnclaw:minimize-to-tray:changed', listener)

      return () => ipcRenderer.removeListener('ulnclaw:minimize-to-tray:changed', listener)
    }
  },
  gatewayService: {
    get: () => ipcRenderer.invoke('ulnclaw:gateway-service:get'),
    set: enabled => ipcRenderer.invoke('ulnclaw:gateway-service:set', enabled),
    onChanged: callback => {
      const listener = (_event: unknown, status: GatewayServiceStatus) => callback(status)
      ipcRenderer.on('ulnclaw:gateway-service:changed', listener)

      return () => ipcRenderer.removeListener('ulnclaw:gateway-service:changed', listener)
    }
  } satisfies GatewayServiceBridge,
  setDisableF12: blocked => ipcRenderer.send('ulnclaw:devtools:disable-f12', blocked),
  setF12ShortcutActive: active => ipcRenderer.send('ulnclaw:f12ShortcutActive', Boolean(active)),
  onF12Shortcut: callback => {
    const listener = (_event, input) => callback(input)
    ipcRenderer.on('ulnclaw:f12-shortcut', listener)

    return () => ipcRenderer.removeListener('ulnclaw:f12-shortcut', listener)
  },
  setPreviewShortcutActive: active => ipcRenderer.send('ulnclaw:previewShortcutActive', Boolean(active)),
  setPreviewGuestHidden: (webContentsId, hidden) =>
    ipcRenderer.send('ulnclaw:preview-guest-hidden', { webContentsId, hidden: Boolean(hidden) }),
  beginPreviewGuestActivity: webContentsId => ipcRenderer.invoke('ulnclaw:preview-guest-activity:begin', webContentsId),
  endPreviewGuestActivity: token => ipcRenderer.invoke('ulnclaw:preview-guest-activity:end', token),
  executePreviewGuestScript: (token, code) => ipcRenderer.invoke('ulnclaw:preview-guest-activity:script', token, code),
  syncPreviewSignins: request => ipcRenderer.invoke('ulnclaw:preview-signins:sync', request),
  migratePreviewSigninsForProfile: (request: { oldProfile: string; newProfile: string }) =>
    ipcRenderer.invoke('ulnclaw:preview-signins:profile-renamed', request),
  dropPreviewSigninsForProfile: (request: { profile: string }) =>
    ipcRenderer.invoke('ulnclaw:preview-signins:profile-deleted', request),
  openExternal: url => ipcRenderer.invoke('ulnclaw:openExternal', url),
  freeTierChallenge: {
    // Load the account service's challenge page in a hidden window (revealed
    // only if the page asks for the human). Resolves with how it ended.
    run: request => ipcRenderer.invoke('ulnclaw:freeTierChallenge:run', request)
  },
  mcpOauth: {
    // One-shot loopback listener for MCP OAuth against remote backends: bind
    // on this machine, hand redirectUri to mcp.servers.oauth.start, then wait
    // for the provider redirect and relay code/state via oauth.callback.
    listen: () => ipcRenderer.invoke('ulnclaw:mcp-oauth:listen'),
    wait: (id, timeoutMs) => ipcRenderer.invoke('ulnclaw:mcp-oauth:wait', id, timeoutMs),
    cancel: id => ipcRenderer.invoke('ulnclaw:mcp-oauth:cancel', id)
  },
  openPreviewInBrowser: url => ipcRenderer.invoke('ulnclaw:openPreviewInBrowser', url),
  reachPreviewUrl: url => ipcRenderer.invoke('ulnclaw:preview:reach', url),
  setActiveConnectionRoute: route => ipcRenderer.send('ulnclaw:connection:active-route', route),
  fetchLinkTitle: url => ipcRenderer.invoke('ulnclaw:fetchLinkTitle', url),
  resolveFavicon: url => ipcRenderer.invoke('ulnclaw:resolveFavicon', url),
  sanitizeWorkspaceCwd: cwd => ipcRenderer.invoke('ulnclaw:workspace:sanitize', cwd),
  settings: {
    getDefaultProjectDir: () => ipcRenderer.invoke('ulnclaw:setting:defaultProjectDir:get'),
    setDefaultProjectDir: dir => ipcRenderer.invoke('ulnclaw:setting:defaultProjectDir:set', dir),
    pickDefaultProjectDir: () => ipcRenderer.invoke('ulnclaw:setting:defaultProjectDir:pick')
  },
  preparedSubmissions: {
    read: () => ipcRenderer.invoke('ulnclaw:prepared-submissions:read'),
    update: (key, entry) => ipcRenderer.invoke('ulnclaw:prepared-submissions:update', key, entry),
    compareAndSet: (key, expected, entry) =>
      ipcRenderer.invoke('ulnclaw:prepared-submissions:compare-and-set', key, expected, entry)
  },
  zoom: {
    // Current zoom of this window, as { level, percent }.
    get: () => ipcRenderer.invoke('ulnclaw:zoom:get'),
    // Synchronous zoom factor (1 = 100%). Coordinate math needs it in the
    // same tick as the event it converts, so no IPC round-trip here.
    factor: () => webFrame.getZoomFactor(),
    setPercent: percent => ipcRenderer.send('ulnclaw:zoom:set-percent', percent),
    // Fires on every zoom change, including the Ctrl/Cmd +/-/0 shortcuts,
    // so the settings UI can stay in sync with the keyboard.
    onChanged: callback => {
      const listener = (_event, payload) => callback(payload)
      ipcRenderer.on('ulnclaw:zoom:changed', listener)

      return () => ipcRenderer.removeListener('ulnclaw:zoom:changed', listener)
    }
  },
  revealLogs: () => ipcRenderer.invoke('ulnclaw:logs:reveal'),
  getRecentLogs: () => ipcRenderer.invoke('ulnclaw:logs:recent'),
  // Fire-and-forget: persists a renderer error-boundary catch (with component
  // stack) to desktop.log so crashes survive the window (#79428).
  reportRendererError: report => ipcRenderer.send('ulnclaw:logs:renderer-error', report),
  logLine: (line: string): void => ipcRenderer.send('ulnclaw:logs:renderer-line', line),
  readDir: dirPath => ipcRenderer.invoke('ulnclaw:fs:readDir', dirPath),
  gitRoot: startPath => ipcRenderer.invoke('ulnclaw:fs:gitRoot', startPath),
  revealPath: targetPath => ipcRenderer.invoke('ulnclaw:fs:reveal', targetPath),
  openDir: dirPath => ipcRenderer.invoke('ulnclaw:fs:openDir', dirPath),
  desktopPluginsRoot: () => ipcRenderer.invoke('ulnclaw:fs:desktopPluginsRoot'),
  reconcileDesktopPlugins: async () => (await ipcRenderer.invoke('ulnclaw:fs:reconcileDesktopPlugins')).published,
  reconcileDesktopPluginsReport: () => ipcRenderer.invoke('ulnclaw:fs:reconcileDesktopPlugins'),
  adoptDesktopHalf: payload => ipcRenderer.invoke('ulnclaw:fs:adoptDesktopHalf', payload),
  logsRoot: (profile?: string) => ipcRenderer.invoke('ulnclaw:fs:logsRoot', profile),
  renamePath: (targetPath, newName) => ipcRenderer.invoke('ulnclaw:fs:rename', targetPath, newName),
  writeTextFile: (filePath, content) => ipcRenderer.invoke('ulnclaw:fs:writeText', filePath, content),
  trashPath: targetPath => ipcRenderer.invoke('ulnclaw:fs:trash', targetPath),
  pluginFiles: {
    request: (pluginId, labels) => ipcRenderer.invoke('ulnclaw:pluginFiles:request', pluginId, labels),
    grants: pluginId => ipcRenderer.invoke('ulnclaw:pluginFiles:grants', pluginId),
    revoke: (pluginId, folderId) => ipcRenderer.invoke('ulnclaw:pluginFiles:revoke', pluginId, folderId),
    op: (pluginId, request) => ipcRenderer.invoke('ulnclaw:pluginFiles:op', pluginId, request),
    onChanged: callback => {
      const listener = (_event, change) => callback(change)
      ipcRenderer.on('ulnclaw:pluginFiles:changed', listener)

      return () => ipcRenderer.removeListener('ulnclaw:pluginFiles:changed', listener)
    }
  },
  git: {
    worktreeList: repoPath => ipcRenderer.invoke('ulnclaw:git:worktreeList', repoPath),
    worktreeAdd: (repoPath, options) => ipcRenderer.invoke('ulnclaw:git:worktreeAdd', repoPath, options),
    worktreeRemove: (repoPath, worktreePath, options) =>
      ipcRenderer.invoke('ulnclaw:git:worktreeRemove', repoPath, worktreePath, options),
    branchSwitch: (repoPath, branch) => ipcRenderer.invoke('ulnclaw:git:branchSwitch', repoPath, branch),
    branchList: repoPath => ipcRenderer.invoke('ulnclaw:git:branchList', repoPath),
    baseBranchList: repoPath => ipcRenderer.invoke('ulnclaw:git:baseBranchList', repoPath),
    repoStatus: repoPath => ipcRenderer.invoke('ulnclaw:git:repoStatus', repoPath),
    fileDiff: (repoPath, filePath) => ipcRenderer.invoke('ulnclaw:git:fileDiff', repoPath, filePath),
    scanRepos: (roots, options) => ipcRenderer.invoke('ulnclaw:git:scanRepos', roots, options),
    review: {
      list: (repoPath, scope, baseRef) => ipcRenderer.invoke('ulnclaw:git:review:list', repoPath, scope, baseRef),
      diff: (repoPath, filePath, scope, baseRef, staged) =>
        ipcRenderer.invoke('ulnclaw:git:review:diff', repoPath, filePath, scope, baseRef, staged),
      stage: (repoPath, filePath) => ipcRenderer.invoke('ulnclaw:git:review:stage', repoPath, filePath),
      unstage: (repoPath, filePath) => ipcRenderer.invoke('ulnclaw:git:review:unstage', repoPath, filePath),
      revert: (repoPath, filePath) => ipcRenderer.invoke('ulnclaw:git:review:revert', repoPath, filePath),
      revParse: (repoPath, ref) => ipcRenderer.invoke('ulnclaw:git:review:revParse', repoPath, ref),
      commit: (repoPath, message, push) => ipcRenderer.invoke('ulnclaw:git:review:commit', repoPath, message, push),
      commitContext: repoPath => ipcRenderer.invoke('ulnclaw:git:review:commitContext', repoPath),
      push: repoPath => ipcRenderer.invoke('ulnclaw:git:review:push', repoPath),
      shipInfo: repoPath => ipcRenderer.invoke('ulnclaw:git:review:shipInfo', repoPath),
      prList: (repoPath, branches, numbers) =>
        ipcRenderer.invoke('ulnclaw:git:review:prList', repoPath, branches, numbers),
      createPr: repoPath => ipcRenderer.invoke('ulnclaw:git:review:createPr', repoPath)
    }
  },
  terminal: {
    attach: id => ipcRenderer.invoke('ulnclaw:terminal:attach', id),
    cwd: id => ipcRenderer.invoke('ulnclaw:terminal:cwd', id),
    dispose: id => ipcRenderer.invoke('ulnclaw:terminal:dispose', id),
    resize: (id, size) => ipcRenderer.invoke('ulnclaw:terminal:resize', id, size),
    start: options => ipcRenderer.invoke('ulnclaw:terminal:start', options),
    write: (id, data) => ipcRenderer.invoke('ulnclaw:terminal:write', id, data),
    onData: (id, callback) => {
      const channel = `ulnclaw:terminal:${id}:data`
      const listener = (_event, payload) => callback(payload)
      ipcRenderer.on(channel, listener)

      return () => ipcRenderer.removeListener(channel, listener)
    },
    onExit: (id, callback) => {
      const channel = `ulnclaw:terminal:${id}:exit`
      const listener = (_event, payload) => callback(payload)
      ipcRenderer.on(channel, listener)

      return () => ipcRenderer.removeListener(channel, listener)
    }
  },
  userDevice: {
    state: () => ipcRenderer.invoke('ulnclaw:user-device:state'),
    setMode: (agent, mode) => ipcRenderer.invoke('ulnclaw:user-device:set-mode', agent, mode),
    forgetAgent: (agent, renamedTo) => ipcRenderer.invoke('ulnclaw:user-device:forget-agent', agent, renamedTo),
    authorize: (params, agent) => ipcRenderer.invoke('ulnclaw:user-device:authorize', params, agent),
    grant: (agent, sessionId, scope) => ipcRenderer.invoke('ulnclaw:user-device:grant', agent, sessionId, scope),
    exec: (params, agent) => ipcRenderer.invoke('ulnclaw:user-device:exec', params, agent),
    cancel: (params, agent) => ipcRenderer.invoke('ulnclaw:user-device:cancel', params, agent),
    release: (params, agent) => ipcRenderer.invoke('ulnclaw:user-device:release', params, agent),
    onChanged: callback => {
      const listener = (_event, payload) => callback(payload)
      ipcRenderer.on('ulnclaw:user-device:changed', listener)

      return () => ipcRenderer.removeListener('ulnclaw:user-device:changed', listener)
    }
  },
  onClosePreviewRequested: callback => {
    const listener = () => callback()
    ipcRenderer.on('ulnclaw:close-preview-requested', listener)

    return () => ipcRenderer.removeListener('ulnclaw:close-preview-requested', listener)
  },
  onPreviewNav: callback => {
    const listener = (_event, command) => callback(command)
    ipcRenderer.on('ulnclaw:preview-nav', listener)

    return () => ipcRenderer.removeListener('ulnclaw:preview-nav', listener)
  },
  onOpenFolderRequested: callback => {
    const listener = () => callback()
    ipcRenderer.on('ulnclaw:open-folder-requested', listener)

    return () => ipcRenderer.removeListener('ulnclaw:open-folder-requested', listener)
  },
  onOpenUpdatesRequested: callback => {
    const listener = () => callback()
    ipcRenderer.on('ulnclaw:open-updates', listener)

    return () => ipcRenderer.removeListener('ulnclaw:open-updates', listener)
  },
  onDeepLink: callback => {
    const listener = (_event, payload) => callback(payload)
    ipcRenderer.on('ulnclaw:deep-link', listener)

    return () => ipcRenderer.removeListener('ulnclaw:deep-link', listener)
  },
  signalDeepLinkReady: () => ipcRenderer.invoke('ulnclaw:deep-link-ready'),
  // A pop-out's Sign in to Nous: the main window runs it (electron/cloud-signin-window.ts).
  requestCloudSignIn: () => ipcRenderer.send('ulnclaw:cloud-signin:request'),
  takeCloudSignInRequest: () => ipcRenderer.invoke('ulnclaw:cloud-signin:take'),
  onCloudSignInRequested: callback => {
    const listener = () => callback()
    ipcRenderer.on('ulnclaw:cloud-signin:start', listener)

    return () => ipcRenderer.removeListener('ulnclaw:cloud-signin:start', listener)
  },
  // The main window's sign-in succeeded: every window hears it (a parked Cloud machine redials).
  cloudSignInDone: () => ipcRenderer.send('ulnclaw:cloud-signin:done'),
  onCloudSignedIn: callback => {
    const listener = () => callback()
    ipcRenderer.on('ulnclaw:cloud-signin:signed-in', listener)

    return () => ipcRenderer.removeListener('ulnclaw:cloud-signin:signed-in', listener)
  },
  probePluginRepo: payload => ipcRenderer.invoke('ulnclaw:plugin:probe', payload),
  installDesktopPlugin: payload => ipcRenderer.invoke('ulnclaw:plugin:installDesktop', payload),
  removeDesktopPlugin: payload => ipcRenderer.invoke('ulnclaw:plugin:removeDesktop', payload),
  onWindowStateChanged: callback => {
    const listener = (_event, payload) => callback(payload)
    ipcRenderer.on('ulnclaw:window-state-changed', listener)

    return () => ipcRenderer.removeListener('ulnclaw:window-state-changed', listener)
  },
  onFocusSession: callback => {
    const listener = (_event, sessionId) => callback(sessionId)
    ipcRenderer.on('ulnclaw:focus-session', listener)

    return () => ipcRenderer.removeListener('ulnclaw:focus-session', listener)
  },
  onNotificationAction: callback => {
    const listener = (_event, payload) => callback(payload)
    ipcRenderer.on('ulnclaw:notification-action', listener)

    return () => ipcRenderer.removeListener('ulnclaw:notification-action', listener)
  },
  onNotificationActivate: callback => {
    const listener = (_event, payload) => callback(payload)
    ipcRenderer.on('ulnclaw:notification-activate', listener)

    return () => ipcRenderer.removeListener('ulnclaw:notification-activate', listener)
  },
  onExternalOpenFailed: callback => {
    const listener = (_event, payload) => callback(payload)
    ipcRenderer.on('ulnclaw:external-open-failed', listener)

    return () => ipcRenderer.removeListener('ulnclaw:external-open-failed', listener)
  },
  onPreviewFileChanged: callback => {
    const listener = (_event, payload) => callback(payload)
    ipcRenderer.on('ulnclaw:preview-file-changed', listener)

    return () => ipcRenderer.removeListener('ulnclaw:preview-file-changed', listener)
  },
  onBackendExit: callback => {
    const listener = (_event, payload) => callback(payload)
    ipcRenderer.on('ulnclaw:backend-exit', listener)

    return () => ipcRenderer.removeListener('ulnclaw:backend-exit', listener)
  },
  // Soft gateway-mode apply finished tearing down the primary backend. Renderer
  // should wipe session lists + re-dial without a window reload. `detail.profile`
  // names the one profile whose route moved (a plugin's setProfileBackend).
  onConnectionApplied: callback => {
    const listener = (_event, detail) => callback(detail && typeof detail === 'object' ? detail : {})
    ipcRenderer.on('ulnclaw:connection:applied', listener)

    return () => ipcRenderer.removeListener('ulnclaw:connection:applied', listener)
  },
  onPowerResume: callback => {
    const listener = () => callback()
    ipcRenderer.on('ulnclaw:power-resume', listener)

    return () => ipcRenderer.removeListener('ulnclaw:power-resume', listener)
  },
  // AC ↔ battery transitions; renderers slow their backstop polls on battery.
  getOnBattery: () => ipcRenderer.invoke('ulnclaw:power-battery:get'),
  onBatteryChanged: callback => {
    const listener = (_event, onBattery) => callback(Boolean(onBattery))
    ipcRenderer.on('ulnclaw:power-battery', listener)

    return () => ipcRenderer.removeListener('ulnclaw:power-battery', listener)
  },
  // Whether the user is at this computer, by the OS idle clock where one is trustworthy.
  presence: {
    get: () => ipcRenderer.invoke('ulnclaw:presence:get'),
    onChange: callback => {
      const listener = (_event, snapshot) => callback(snapshot)
      ipcRenderer.on('ulnclaw:presence', listener)

      return () => ipcRenderer.removeListener('ulnclaw:presence', listener)
    }
  },
  onBootProgress: callback => {
    const listener = (_event, payload) => callback(payload)
    ipcRenderer.on('ulnclaw:boot-progress', listener)

    return () => ipcRenderer.removeListener('ulnclaw:boot-progress', listener)
  },
  // First-launch bootstrap progress -- emitted by the install.ps1 stage
  // runner in main.ts (apps/desktop/electron/bootstrap-runner.ts).
  // Renderer's install overlay subscribes to live events and queries the
  // current snapshot via getBootstrapState() to recover after a devtools
  // reload mid-bootstrap.
  getBootstrapState: () => ipcRenderer.invoke('ulnclaw:bootstrap:get'),
  probeLocalBackend: () => ipcRenderer.invoke('ulnclaw:local-backend:probe'),
  continueBootstrapLocal: () => ipcRenderer.invoke('ulnclaw:bootstrap:continue-local'),
  recycleBackend: profile => ipcRenderer.invoke('ulnclaw:backend:recycle', profile),
  resetBootstrap: () => ipcRenderer.invoke('ulnclaw:bootstrap:reset'),
  updateHold: {
    recheck: () => ipcRenderer.invoke('ulnclaw:update-hold:recheck'),
    quit: () => ipcRenderer.invoke('ulnclaw:update-hold:quit'),
    startAnyway: (request: { holdId: string; confirmed: true }) =>
      ipcRenderer.invoke('ulnclaw:update-hold:start-anyway', request)
  },
  repairBootstrap: () => ipcRenderer.invoke('ulnclaw:bootstrap:repair'),
  cancelBootstrap: () => ipcRenderer.invoke('ulnclaw:bootstrap:cancel'),
  onBootstrapEvent: callback => {
    const listener = (_event, payload) => callback(payload)
    ipcRenderer.on('ulnclaw:bootstrap:event', listener)

    return () => ipcRenderer.removeListener('ulnclaw:bootstrap:event', listener)
  },
  getVersion: (scope?: { connectionId?: string; profile?: string }) => ipcRenderer.invoke('ulnclaw:version', scope),
  relaunchApp: () => ipcRenderer.invoke('ulnclaw:app:relaunch'),
  getMachineProfile: () => ipcRenderer.invoke('ulnclaw:machine:profile'),
  getRemoteDisplayReason: () => ipcRenderer.invoke('ulnclaw:get-remote-display-reason'),
  uninstall: {
    summary: () => ipcRenderer.invoke('ulnclaw:uninstall:summary'),
    run: mode => ipcRenderer.invoke('ulnclaw:uninstall:run', { mode }),
    openAppsSettings: () => ipcRenderer.invoke('ulnclaw:uninstall:openAppsSettings')
  },
  updates: {
    check: opts => ipcRenderer.invoke('ulnclaw:updates:check', opts),
    apply: opts => ipcRenderer.invoke('ulnclaw:updates:apply', opts),
    setChannel: name => ipcRenderer.invoke('ulnclaw:updates:channel:set', name),
    getPrestage: () => ipcRenderer.invoke('ulnclaw:updates:prestage:get'),
    setPrestage: enabled => ipcRenderer.invoke('ulnclaw:updates:prestage:set', enabled),
    onStatus: callback => {
      const listener = (_event, payload) => callback(payload)
      ipcRenderer.on('ulnclaw:updates:status', listener)

      return () => ipcRenderer.removeListener('ulnclaw:updates:status', listener)
    },
    onProgress: callback => {
      const listener = (_event, payload) => callback(payload)
      ipcRenderer.on('ulnclaw:updates:progress', listener)

      return () => ipcRenderer.removeListener('ulnclaw:updates:progress', listener)
    },
    takePendingRun: () => ipcRenderer.invoke('ulnclaw:updates:metric:take'),
    ackPendingRun: sent => ipcRenderer.invoke('ulnclaw:updates:metric:ack', sent),
    onPendingRun: callback => {
      const listener = () => callback()
      ipcRenderer.on('ulnclaw:updates:metric:pending', listener)

      return () => ipcRenderer.removeListener('ulnclaw:updates:metric:pending', listener)
    }
  },
  desktopMetrics: {
    setEnabled: (on, profile) => ipcRenderer.invoke('ulnclaw:desktop-metrics:set-enabled', on, profile),
    takeRendererCrashes: () => ipcRenderer.invoke('ulnclaw:desktop-metrics:crash:take'),
    ackRendererCrashes: sent => ipcRenderer.invoke('ulnclaw:desktop-metrics:crash:ack', sent)
  },
  themes: {
    fetchMarketplace: id => ipcRenderer.invoke('ulnclaw:vscode-theme:fetch', id),
    searchMarketplace: query => ipcRenderer.invoke('ulnclaw:vscode-theme:search', query)
  },
  // Find-in-page (Ctrl/Cmd+F): delegates to Electron's
  // webContents.findInPage on the IPC sender's window so a Cmd+F pressed
  // in a secondary session window searches THAT window, not the primary.
  // `onFoundInPage` returns the unsubscribe fn; the renderer wires it via
  // `initFindInPageListener` in store/find-in-page.ts and tears it down
  // when the FindBar unmounts.
  findInPage: (query, options) => ipcRenderer.invoke('ulnclaw:find-in-page', query, options),
  stopFindInPage: () => ipcRenderer.invoke('ulnclaw:stop-find-in-page'),
  onFoundInPage: callback => {
    const listener = (_event, result) => callback(result)
    ipcRenderer.on('ulnclaw:found-in-page', listener)

    return () => ipcRenderer.removeListener('ulnclaw:found-in-page', listener)
  },
  // Main-process `before-input-event` forwards Ctrl/Cmd+F here so renderer
  // can open the FindBar even when the GTK compositor has already grabbed
  // the chord at the windowing layer (#81727).
  onOpenFindBarRequested: callback => {
    const listener = () => callback()
    ipcRenderer.on('ulnclaw:open-find-bar', listener)

    return () => ipcRenderer.removeListener('ulnclaw:open-find-bar', listener)
  }
})
