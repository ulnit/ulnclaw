// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest'

import { createProfile, PROFILE_CREATE_TIMEOUT_MS } from './profiles'

describe('createProfile request timeout', () => {
  const originalDesktop = window.ulnclawDesktop

  afterEach(() => {
    window.ulnclawDesktop = originalDesktop
  })

  it('passes a timeout exceeding default-plugins preflight (120s) + skill seeding (60s)', async () => {
    const api = vi.fn(async () => ({ name: 'work', ok: true, path: '/tmp/work' }))
    window.ulnclawDesktop = { api } as unknown as Window['ulnclawDesktop']

    await createProfile({ name: 'work' })

    expect(PROFILE_CREATE_TIMEOUT_MS).toBeGreaterThanOrEqual(180_000)
    expect(api).toHaveBeenCalledWith(
      expect.objectContaining({
        path: '/api/profiles',
        method: 'POST',
        body: { name: 'work' },
        timeoutMs: PROFILE_CREATE_TIMEOUT_MS
      })
    )
  })
})
