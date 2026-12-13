// Local consumer of a prepared fork frontend. Do not inherit the MSIX
// lifecycle hooks: they stage/rebuild release inputs and require a workspace.
'use strict'
const path = require('node:path')
const base = require('./electron-builder.config.cjs')
const frontend = path.resolve(process.env.ULNCLAW_DESKTOP_BUILD_ROOT || __dirname)
const engine = path.resolve(process.env.ULNCLAW_ENGINE_EXE || path.join(__dirname, 'resources/binaries/ulnclaw.exe'))
module.exports = {
  extends: null,
  electronVersion: base.electronVersion,
  appId: base.appId,
  productName: base.productName,
  protocols: base.protocols,
  extraMetadata: base.extraMetadata,
  artifactName: base.artifactName,
  icon: 'assets/icon.ico',
  directories: { output: path.resolve(process.env.ULNCLAW_NSIS_OUTPUT || path.join(__dirname, 'release')) },
  ...(process.env.ULNCLAW_ELECTRON_DIST ? { electronDist: path.resolve(process.env.ULNCLAW_ELECTRON_DIST) } : {}),
  // The builder skips nested node_modules during its ordinary dist walk.
  // Start each native file set at the prepared package, not its parent.
  files: [
    'package.json',
    { from: path.join(frontend, 'dist'), to: 'dist', filter: ['**/*', '!node_modules/**'] },
    ...['node-pty', 'get-windows'].map(name => ({
      from: path.join(frontend, 'dist/node_modules', name),
      to: `dist/node_modules/${name}`,
      filter: ['**/*'],
    })),
  ],
  asar: base.asar,
  // Returning false also disables the production node_modules collector in
  // the pinned builder. The frontend owns dist/node_modules and native helpers.
  beforeBuild: async () => false,
  extraResources: [
    { from: engine, to: 'binaries/ulnclaw.exe' },
    { from: path.join(frontend, 'build/install-stamp.json'), to: 'install-stamp.json' },
    { from: 'assets/icon.ico', to: 'icon.ico' },
    ...base.win.extraResources.filter(resource => resource.to.endsWith('.ps1')),
  ],
  async afterPack({ appOutDir }) {
    const { createHash } = require('node:crypto')
    const { readFile } = require('node:fs/promises')
    const digest = async file => createHash('sha256').update(await readFile(file)).digest('hex')
    const packaged = await digest(path.join(appOutDir, 'resources/binaries/ulnclaw.exe'))
    if (packaged !== await digest(engine)) throw Error('Packaged engine hash mismatch')
    console.log('Packaged engine SHA256:', packaged)
  },
  win: { target: [{ target: 'nsis', arch: ['x64'] }], executableName: base.win.executableName, sign: false },
  nsis: { oneClick: false, perMachine: false, allowToChangeInstallationDirectory: true, runAfterFinish: false, deleteAppDataOnUninstall: false },
  publish: null,
}
