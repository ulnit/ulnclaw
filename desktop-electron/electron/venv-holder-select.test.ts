import assert from 'node:assert/strict'

import { test } from 'vitest'

import { hasWindowsPathPrefix, isExternalVenvHolder, isUlnclawOwnedVenvDaemon } from './venv-holder-select'

const SCRIPTS = 'C:\\ulnclaw\\venv\\Scripts'

test('matches the hindsight daemon shim (exe under venv Scripts + hindsight cmdline)', () => {
  assert.equal(
    isUlnclawOwnedVenvDaemon(
      'C:\\ulnclaw\\venv\\Scripts\\pythonw.exe',
      'C:\\ulnclaw\\venv\\Scripts\\pythonw.exe -m hindsight_api.main --daemon --idle-timeout 300 --port 9177',
      SCRIPTS
    ),
    true
  )
})

test('Windows path prefix match is ordinal case-insensitive', () => {
  assert.equal(
    isUlnclawOwnedVenvDaemon(
      'c:\\ulnclaw\\venv\\scripts\\python.exe',
      'python.exe -m hindsight_api.main --daemon',
      'C:\\ulnclaw\\venv\\Scripts'
    ),
    true
  )
})

test('excludes external venv holders that are not the hindsight daemon', () => {
  // a user terminal running the ulnclaw CLI from the venv — must NOT be killed
  assert.equal(isUlnclawOwnedVenvDaemon('C:\\ulnclaw\\venv\\Scripts\\ulnclaw.exe', 'ulnclaw chat -q "hi"', SCRIPTS), false)
  // an unrelated python script using the venv interpreter
  assert.equal(
    isUlnclawOwnedVenvDaemon('C:\\ulnclaw\\venv\\Scripts\\python.exe', 'python C:\\tools\\import.py', SCRIPTS),
    false
  )
})

test('excludes exes outside the venv even when the cmdline mentions hindsight', () => {
  assert.equal(
    isUlnclawOwnedVenvDaemon('C:\\Other\\pythonw.exe', 'pythonw -m hindsight_api.main --daemon', SCRIPTS),
    false
  )
})

test('prefix boundary: sibling dirs (ScriptsX) do not match', () => {
  assert.equal(hasWindowsPathPrefix('C:\\ulnclaw\\venv\\ScriptsX\\python.exe', SCRIPTS), false)
  assert.equal(hasWindowsPathPrefix('C:\\ulnclaw\\venv\\Scripts\\python.exe', SCRIPTS), true)
})

test('null/undefined fields never match', () => {
  assert.equal(isUlnclawOwnedVenvDaemon(null, 'x', SCRIPTS), false)
  assert.equal(isUlnclawOwnedVenvDaemon('C:\\ulnclaw\\venv\\Scripts\\pythonw.exe', null, SCRIPTS), false)
  assert.equal(isUlnclawOwnedVenvDaemon(undefined, undefined, SCRIPTS), false)
})

// --- isExternalVenvHolder (#62311) ------------------------------------------

test('matches the autostart gateway shim (ulnclaw.exe under venv Scripts)', () => {
  assert.equal(
    isExternalVenvHolder(
      'C:\\ulnclaw\\venv\\Scripts\\ulnclaw.exe',
      '"C:\\ulnclaw\\venv\\Scripts\\ulnclaw.exe" gateway run --external-supervisor',
      SCRIPTS
    ),
    true
  )
})

test('matches the dashboard scheduled task (python -m ulnclaw_cli / -m ulnclaw)', () => {
  assert.equal(
    isExternalVenvHolder(
      'C:\\ulnclaw\\venv\\Scripts\\python.exe',
      '"C:\\ulnclaw\\venv\\Scripts\\python.exe" -m ulnclaw_cli.main dashboard',
      SCRIPTS
    ),
    true
  )
  assert.equal(
    isExternalVenvHolder('C:\\ulnclaw\\venv\\Scripts\\pythonw.exe', 'pythonw.exe -m ulnclaw serve', SCRIPTS),
    true
  )
})

test('never matches an unrelated process that merely borrows the venv interpreter', () => {
  // a user's own script running on the venv python — NOT ulnclaw, must NOT be killed
  assert.equal(
    isExternalVenvHolder('C:\\ulnclaw\\venv\\Scripts\\python.exe', 'python C:\\tools\\import.py', SCRIPTS),
    false
  )
  // hindsight daemon is selected by isUlnclawOwnedVenvDaemon, not here
  assert.equal(
    isExternalVenvHolder('C:\\ulnclaw\\venv\\Scripts\\pythonw.exe', 'pythonw -m hindsight_api.main --daemon', SCRIPTS),
    false
  )
})

test('never matches a process outside the venv, even with ulnclaw in the cmdline', () => {
  // an editor / shell whose command line mentions the install root (#62445 regression guard)
  assert.equal(
    isExternalVenvHolder('C:\\Windows\\System32\\cmd.exe', 'cmd /c cd C:\\ulnclaw\\venv\\Scripts && dir', SCRIPTS),
    false
  )
  assert.equal(isExternalVenvHolder('C:\\Other\\ulnclaw.exe', 'ulnclaw gateway run', SCRIPTS), false)
})

test('sibling-dir and boundary safety for the external selector', () => {
  assert.equal(isExternalVenvHolder('C:\\ulnclaw\\venv\\ScriptsX\\ulnclaw.exe', 'ulnclaw gateway run', SCRIPTS), false)
  assert.equal(isExternalVenvHolder(null, 'ulnclaw gateway run', SCRIPTS), false)
  assert.equal(isExternalVenvHolder('C:\\ulnclaw\\venv\\Scripts\\ulnclaw.exe', null, SCRIPTS), false)
})
