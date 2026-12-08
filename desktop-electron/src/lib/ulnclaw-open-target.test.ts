import { describe, expect, it } from 'vitest'

import {
  normalizeulnclawOpenString,
  pathFromOpenDeepLink,
  pathFromulnclawDeepLink,
  resolveulnclawOpenPath
} from './ulnclaw-open-target'

describe('normalizeulnclawOpenString', () => {
  it('accepts hash-router paths and strips a leading hash', () => {
    expect(normalizeulnclawOpenString('/index-network/intent/1')).toBe('/index-network/intent/1')
    expect(normalizeulnclawOpenString('#/index-network/intent/1')).toBe('/index-network/intent/1')
  })

  it('maps plugin-scoped ulnclaw:// deep links to the same path', () => {
    expect(normalizeulnclawOpenString('ulnclaw://index-network/intent/1')).toBe('/index-network/intent/1')
    expect(normalizeulnclawOpenString('ulnclaw://index-network/intent/1?focus=true')).toBe(
      '/index-network/intent/1?focus=true'
    )
  })

  it('maps ulnclaw://open/… deep links by stripping the open host', () => {
    expect(normalizeulnclawOpenString('ulnclaw://open/index-network/intent/1')).toBe('/index-network/intent/1')
    expect(normalizeulnclawOpenString('ulnclaw://open/settings/plugins')).toBe('/settings/plugins')
  })

  it('rejects reserved ulnclaw kinds and unsafe paths', () => {
    expect(normalizeulnclawOpenString('ulnclaw://blueprint/morning-brief')).toBeNull()
    expect(normalizeulnclawOpenString('ulnclaw://plugin/install')).toBeNull()
    expect(normalizeulnclawOpenString('https://example.com/x')).toBeNull()
    expect(normalizeulnclawOpenString('/../etc/passwd')).toBeNull()
    expect(normalizeulnclawOpenString('index-network')).toBeNull()
  })
})

describe('resolveulnclawOpenPath', () => {
  it('merges structured path + params', () => {
    expect(resolveulnclawOpenPath({ path: '/index-network/intent/1', params: { focus: 'true' } })).toBe(
      '/index-network/intent/1?focus=true'
    )
  })

  it('resolves href the same as a bare string', () => {
    expect(resolveulnclawOpenPath({ href: 'ulnclaw://index-network/intent/1' })).toBe('/index-network/intent/1')
  })
})

describe('pathFromulnclawDeepLink', () => {
  it('builds the navigate path from a plugin-scoped deep-link payload', () => {
    expect(pathFromulnclawDeepLink('index-network', 'intent/1')).toBe('/index-network/intent/1')
  })

  it('builds the navigate path from ulnclaw://open/… payloads', () => {
    expect(pathFromOpenDeepLink('index-network/intent/1')).toBe('/index-network/intent/1')
    expect(pathFromulnclawDeepLink('open', 'agent/42')).toBe('/agent/42')
  })

  it('ignores reserved kinds', () => {
    expect(pathFromulnclawDeepLink('blueprint', 'morning-brief')).toBeNull()
    expect(pathFromulnclawDeepLink('plugin', 'install')).toBeNull()
  })
})
