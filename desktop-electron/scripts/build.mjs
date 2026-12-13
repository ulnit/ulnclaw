// Standalone fork: package.json, the frozen lock and both compilers live here.
import { execFileSync } from 'node:child_process'
import { cpSync } from 'node:fs'
import { join, resolve } from 'node:path'
import { createRequire } from 'node:module'
import { parseArgs } from 'node:util'
import { isMain, repoRoot, withProduct } from '../upstream-scripts/build/frontend-common.mjs'
import { copyNativeInputs, nativeInputsComplete } from './prepared-native-deps.mjs'

export async function buildSourceDesktop({ source = repoRoot, icons, run = execFileSync } = {}) {
  source = resolve(source)
  const step = (file, args = []) => run(process.execPath, [file, ...args], { cwd: source, stdio: 'inherit' })
  const script = name => join(source, 'scripts', name)
  step(script('assert-root-install.mjs'))
  step(script('write-build-stamp.mjs'))
  if (icons && resolve(icons) !== source) cpSync(join(icons, 'assets'), join(source, 'assets'), { recursive: true })
  const nativeDeps = join(source, 'build/native-deps')
  if (!nativeInputsComplete({ source, nativeDeps })) step(script('stage-native-deps.mjs'))
  const require = createRequire(join(source, 'package.json'))
  const vite = require.resolve('vite/package.json')
  await withProduct(join(source, 'dist'), async out => {
    step(resolve(vite, '../bin/vite.js'), ['build', '--outDir', out])
    step(script('bundle-electron-main.mjs'), ['--source', source, '--out', out])
    copyNativeInputs({ source, nativeDeps, out: join(out, 'node_modules') })
  }, { source })
}

if (isMain(import.meta.url)) {
  const { values } = parseArgs({ options: { icons: { type: 'string' } } })
  await buildSourceDesktop(values)
}
