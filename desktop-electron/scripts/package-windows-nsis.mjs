// Package only; dist and its prepared native modules belong to the frontend build.
import fs from 'node:fs'
import path from 'node:path'
import { createRequire } from 'node:module'
import { fileURLToPath, pathToFileURL } from 'node:url'
import assert from 'node:assert/strict'

const root = fileURLToPath(new URL('../', import.meta.url))
const requireApp = createRequire(path.join(root, 'package.json'))
const tools = process.env.ULNCLAW_NSIS_TOOLS
  ? createRequire(path.resolve(process.env.ULNCLAW_NSIS_TOOLS, 'package.json')) : createRequire(import.meta.url)
const pkg = requireApp('./package.json')
const configFile = path.join(root, 'electron-builder.nsis.cjs')
const entry = tools.resolve('electron-builder')
const manifest = JSON.parse(fs.readFileSync(path.resolve(path.dirname(entry), '../package.json'), 'utf8'))
assert.equal(manifest.version, pkg.devDependencies['electron-builder'], 'builder version must match the fork pin')
const { build, Arch, Platform } = await import(pathToFileURL(entry).href)
const args = process.argv.slice(2)
if (args.length === 1 && args[0] === '--check-config') {
  const { getConfig, validateConfiguration } = await import(pathToFileURL(createRequire(entry).resolve('app-builder-lib/internal')).href)
  const config = await getConfig(root, configFile, null)
  await validateConfiguration(config, { isEnabled: false })
  assert.equal(config.publish, null)
  assert.equal(config.win.sign, false)
  assert.deepEqual(config.win.target, [{ target: 'nsis', arch: ['x64'] }])
  assert.equal(await config.beforeBuild(), false)
  console.log(`Validated ${configFile} with electron-builder ${manifest.version} (NSIS x64, publish never)`)
} else {
  if (args.length) throw Error('Usage: node scripts/package-windows-nsis.mjs [--check-config]')
  const config = requireApp(configFile)
  const dist = config.files[1].from
  for (const name of ['index.html', path.basename(pkg.main), 'electron-preload.js', 'preview-guest-preload.js', 'node_modules/node-pty/package.json']) {
    fs.accessSync(path.join(dist, name))
  }
  for (const resource of config.extraResources) fs.accessSync(path.resolve(root, resource.from))
  const outputs = await build({ projectDir: root, config: configFile, targets: Platform.WINDOWS.createTarget('nsis', Arch.x64), publish: 'never' })
  console.log(outputs.join('\n'))
}
