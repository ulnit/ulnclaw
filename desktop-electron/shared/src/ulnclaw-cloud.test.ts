import { describe, expect, it } from 'vitest'

import { isUlnclawCloudUrl } from './ulnclaw-cloud'

describe('isUlnclawCloudUrl', () => {
  it('recognises production and staging agent hosts, nothing else', () => {
    expect(isUlnclawCloudUrl('https://ares-3009.agents.nousresearch.com')).toBe(true)
    expect(isUlnclawCloudUrl('https://ares--app.agents.staging-nousresearch.com/')).toBe(true)
    expect(isUlnclawCloudUrl('https://agents.nousresearch.com.evil.example')).toBe(false)
    expect(isUlnclawCloudUrl('https://my-box.tailnet.ts.net')).toBe(false)
    expect(isUlnclawCloudUrl('not a url')).toBe(false)
    expect(isUlnclawCloudUrl(undefined)).toBe(false)
  })
})
