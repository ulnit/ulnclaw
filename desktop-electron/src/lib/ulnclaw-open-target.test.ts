import { describe, expect, it } from 'vitest'

import {
  normalizeUlnclawOpenString,
  pathFromOpenDeepLink,
  pathFromUlnclawDeepLink,
  resolveUlnclawOpenPath
} from './ulnclaw-open-target'

describe('normalizeUlnclawOpenString', () => {
  it('accepts hash-router paths and strips a leading hash', () => {
    expect(normalizeUlnclawOpenString('/index-network/intent/1')).toBe('/index-network/intent/1')
    expect(normalizeUlnclawOpenString('#/index-network/intent/1')).toBe('/index-network/intent/1')
  })

  it('maps plugin-scoped ulnclaw:// deep links to the same path', () => {
    expect(normalizeUlnclawOpenString('ulnclaw://index-network/intent/1')).toBe('/index-network/intent/1')
    expect(normalizeUlnclawOpenString('ulnclaw://index-network/intent/1?focus=true')).toBe(
      '/index-network/intent/1?focus=true'
    )
  })

  it('maps ulnclaw://open/… deep links by stripping the open host', () => {
    expect(normalizeUlnclawOpenString('ulnclaw://open/index-network/intent/1')).toBe('/index-network/intent/1')
    expect(normalizeUlnclawOpenString('ulnclaw://open/settings/plugins')).toBe('/settings/plugins')
  })

  it('rejects reserved ulnclaw kinds and unsafe paths', () => {
    expect(normalizeUlnclawOpenString('ulnclaw://blueprint/morning-brief')).toBeNull()
    expect(normalizeUlnclawOpenString('ulnclaw://plugin/install')).toBeNull()
    expect(normalizeUlnclawOpenString('https://example.com/x')).toBeNull()
    expect(normalizeUlnclawOpenString('/../etc/passwd')).toBeNull()
    expect(normalizeUlnclawOpenString('index-network')).toBeNull()
  })
})

describe('resolveUlnclawOpenPath', () => {
  it('merges structured path + params', () => {
    expect(resolveUlnclawOpenPath({ path: '/index-network/intent/1', params: { focus: 'true' } })).toBe(
      '/index-network/intent/1?focus=true'
    )
  })

  it('resolves href the same as a bare string', () => {
    expect(resolveUlnclawOpenPath({ href: 'ulnclaw://index-network/intent/1' })).toBe('/index-network/intent/1')
  })
})

describe('pathFromUlnclawDeepLink', () => {
  it('builds the navigate path from a plugin-scoped deep-link payload', () => {
    expect(pathFromUlnclawDeepLink('index-network', 'intent/1')).toBe('/index-network/intent/1')
  })

  it('builds the navigate path from ulnclaw://open/… payloads', () => {
    expect(pathFromOpenDeepLink('index-network/intent/1')).toBe('/index-network/intent/1')
    expect(pathFromUlnclawDeepLink('open', 'agent/42')).toBe('/agent/42')
  })

  it('ignores reserved kinds', () => {
    expect(pathFromUlnclawDeepLink('blueprint', 'morning-brief')).toBeNull()
    expect(pathFromUlnclawDeepLink('plugin', 'install')).toBeNull()
  })
})
