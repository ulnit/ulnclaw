import { vi } from 'vitest'

import type { ulnclawApiRequest } from '@/global'

/** Install a fake `window.ulnclawDesktop.api`, the preload bridge every REST helper sends through. */
export function installRestBridge(answer: (request: ulnclawApiRequest) => object) {
  const api = vi.fn(async (request: ulnclawApiRequest) => answer(request))

  Object.defineProperty(window, 'ulnclawDesktop', { configurable: true, value: { api }, writable: true })

  return api
}
