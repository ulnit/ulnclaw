// The ulnclaw home the desktop main process runs against, resolved once at boot.
// Resolving it here also registers it with the file-preview read guard, so the
// home's (and every profile's) credential stores are refused before any IPC
// read can be served.

import { resolveDesktopulnclawHome } from './data-paths'
import { directoryExists } from './fs-probes'
import { setSensitiveulnclawHome } from './hardening'
import { readWindowsUserEnvVar } from './windows-user-env'

export function resolveMainulnclawHome(home: string): string {
  const ulnclawHome = resolveDesktopulnclawHome({
    home,
    directoryExists,
    readWindowsHome: (): string | null => readWindowsUserEnvVar('ULNCLAW_HOME')
  })

  setSensitiveulnclawHome(ulnclawHome)

  return ulnclawHome
}
