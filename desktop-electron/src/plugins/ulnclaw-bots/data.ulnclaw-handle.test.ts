/**
 * @ulnclaw belongs to the default bot only while its source has no real
 * (pre-reservation) `ulnclaw` profile. With one, the roster shows exactly one
 * @ulnclaw — the real profile — and the default answers to @default, so a
 * typed @ulnclaw reaches the same profile the backend's message_agent does.
 */

import { describe, expect, it, vi } from 'vitest'

import { botHandle, botMentionTag, claimDefaultHandles, mergeMultiSourceRoster, resolveRosterMentions } from './data'
import { previewKind } from './row-helpers'
import type { RosterRow } from './types'

vi.mock('@ulnclaw/plugin-sdk', async () => {
  const { atom } = await import('nanostores')

  return { atom, host: {}, queryClient: undefined, useQuery: vi.fn(), useValue: vi.fn() }
})

vi.mock('./shared', () => ({ getPluginCtx: () => null, ID: 'ulnclaw-bots' }))

function roster(names: string[]): RosterRow[] {
  const local = { profiles: names.map(name => ({ name })) }

  // What Electron's buildAgentRoster reports for a single local source: bare-name handles.
  const union = {
    agents: names.map(profile => ({
      connectionId: 'local',
      connectionKind: 'local' as const,
      connectionLabel: 'This device',
      handle: profile,
      profile,
      targetProfile: profile
    })),
    primaryConnectionId: 'local'
  }

  return mergeMultiSourceRoster(local, union, 'local').profiles as RosterRow[]
}

describe('the @ulnclaw handle', () => {
  it.each([
    [['default', 'researcher'], 'default'],
    [['default', 'ulnclaw', 'researcher'], 'ulnclaw']
  ])('roster %j shows one @ulnclaw and a typed @ulnclaw reaches %s', (names, owner) => {
    const rows = roster(names)
    const handles = rows.map(row => botHandle(row.name, row))

    expect(handles.filter(handle => handle === 'ulnclaw')).toHaveLength(1)
    expect(rows.map(row => botMentionTag(row)).filter(tag => tag === 'ulnclaw')).toHaveLength(1)
    expect(resolveRosterMentions('@ulnclaw ping', rows, { name: 'researcher' }).map(row => row.name)).toEqual([owner])
  })

  it('names the default @default once a real ulnclaw profile holds the handle', () => {
    const rows = roster(['default', 'ulnclaw', 'researcher'])
    const byName = Object.fromEntries(rows.map(row => [row.name, botHandle(row.name, row)]))

    expect(byName).toEqual({ default: 'default', ulnclaw: 'ulnclaw', researcher: 'researcher' })
    expect(resolveRosterMentions('@default ping', rows, { name: 'researcher' }).map(row => row.name)).toEqual(['default'])
  })

  it('keeps each source separate: a remote ulnclaw profile does not rename the local default', () => {
    const rows = claimDefaultHandles<Partial<RosterRow>>([
      { connectionId: 'local', name: 'default' },
      { connectionId: 'mini', name: 'default' },
      { connectionId: 'mini', name: 'ulnclaw' }
    ])

    expect(rows.map(row => botHandle(String(row.name), row))).toEqual(['ulnclaw', 'default', 'ulnclaw'])
  })

  it("never lets a source's stale 'ulnclaw' handle on its default answer @ulnclaw", () => {
    // An older backend labels its default @ulnclaw even beside a real ulnclaw profile.
    const rows = claimDefaultHandles<RosterRow>([
      { connectionId: 'mini', handle: 'ulnclaw', name: 'default', remoteSource: true },
      { connectionId: 'mini', handle: 'ulnclaw', name: 'ulnclaw', remoteSource: true },
      { connectionId: 'local', name: 'researcher' }
    ])

    expect(resolveRosterMentions('@ulnclaw ping', rows, { name: 'researcher' }).map(row => row.name)).toEqual(['ulnclaw'])
  })

  it('names a DM sender in a row preview by its roster handle', () => {
    const rows = claimDefaultHandles<RosterRow>(
      ['default', 'ulnclaw', 'researcher'].map(name => ({ connectionId: 'local', name }))
    )

    const sender = (name: string, list: RosterRow[]) =>
      previewKind(`Message from 🤖 ${name} (@x): hi`, list, 'local').fromBot

    expect([sender('default', rows), sender('ulnclaw', rows)]).toEqual(['default', 'ulnclaw'])
    // No real ulnclaw profile: the default is still @ulnclaw (#89484).
    expect(sender('default', claimDefaultHandles<RosterRow>([{ connectionId: 'local', name: 'default' }]))).toBe(
      'ulnclaw'
    )
  })
})
