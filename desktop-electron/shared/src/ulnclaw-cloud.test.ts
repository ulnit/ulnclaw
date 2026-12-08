import { describe, expect, it } from 'vitest'

import { isulnclawCloudUrl } from './ulnclaw-cloud'

describe('isulnclawCloudUrl', () => {
  it('recognises production and staging agent hosts, nothing else', () => {
    expect(isulnclawCloudUrl('https://ares-3009.agents.nousresearch.com')).toBe(true)
    expect(isulnclawCloudUrl('https://ares--app.agents.staging-nousresearch.com/')).toBe(true)
    expect(isulnclawCloudUrl('https://agents.nousresearch.com.evil.example')).toBe(false)
    expect(isulnclawCloudUrl('https://my-box.tailnet.ts.net')).toBe(false)
    expect(isulnclawCloudUrl('not a url')).toBe(false)
    expect(isulnclawCloudUrl(undefined)).toBe(false)
  })
})
