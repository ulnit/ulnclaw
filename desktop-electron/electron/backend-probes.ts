/** Bounded backend probes. A file on disk is not proof of a usable runtime. */

import { spawn } from 'node:child_process'

import { buildDesktopBackendEnv } from './backend-env'
import { windowsShellCommand } from './windows-child-options'

/** Default probe budget. 5s false-negativeed healthy Windows cold starts (#61764). */
const DEFAULT_PROBE_TIMEOUT_MS = 15_000

/**
 * Resolve the backend probe timeout (ms).
 * Honours ULNCLAW_PROBE_TIMEOUT_MS when it parses as a positive integer.
 */
function resolveProbeTimeoutMs(env: NodeJS.ProcessEnv = process.env): number {
  const raw = env.ULNCLAW_PROBE_TIMEOUT_MS

  if (raw == null || raw === '') {
    return DEFAULT_PROBE_TIMEOUT_MS
  }

  const n = Number.parseInt(String(raw), 10)

  if (!Number.isFinite(n) || n <= 0) {
    return DEFAULT_PROBE_TIMEOUT_MS
  }

  // Clamp absurd values (ms) so a typo can't hang startup forever.
  return Math.min(n, 120_000)
}

const PROBE_TIMEOUT_MS = resolveProbeTimeoutMs()

function isTimeoutError(err: unknown): boolean {
  if (!err || typeof err !== 'object') {
    return false
  }

  const e = err as { code?: string; killed?: boolean; signal?: string }

  if (e.killed === true) {
    return true
  }

  if (e.code === 'ETIMEDOUT') {
    return true
  }

  // Node marks timed-out execFileSync with SIGTERM on some platforms.
  if (e.signal === 'SIGTERM') {
    return true
  }

  return false
}

/**
 * Run without blocking the event loop; on timeout only, retry once before failing.
 * Non-timeout failures (ENOENT, non-zero exit) fail immediately.
 */
async function execProbe(
  command: string,
  args: string[],
  options: {
    cwd?: string
    env?: NodeJS.ProcessEnv
    stdio: 'ignore'
    timeout: number
    shell?: boolean
    windowsHide?: boolean
  }
): Promise<void> {
  const run = () =>
    new Promise<void>((resolve, reject) => {
      const child = spawn(command, args, options)
      child.once('error', reject)
      child.once('close', (code, signal) => {
        // A timed-out probe may handle SIGTERM and exit zero; it is still a timeout.
        if (code === 0 && !child.killed) {
          resolve()
        } else {
          reject(
            Object.assign(new Error(`Runtime probe failed: ${command} (${signal || code})`), {
              code,
              signal,
              killed: child.killed
            })
          )
        }
      })
    })

  try {
    await run()
  } catch (err) {
    if (!isTimeoutError(err)) {
      throw err
    }

    // One cold-cache / AV miss should not force ulnclaw-setup --update (#61764).
    await run()
  }
}

/** Probe the checkout at cwd with the same dependency activation as launch. */
async function canImportUlnclawCli(
  pythonPath: string | null | undefined,
  opts: { env?: NodeJS.ProcessEnv; cwd?: string } = {}
): Promise<boolean> {
  if (!pythonPath) {
    return false
  }

  try {
    const env: NodeJS.ProcessEnv = { ...process.env, ...opts.env }

    // Bootstrap selects the committed generation before any dependency import.
    await execProbe(
      pythonPath,
      ['-c', 'import ulnclaw_bootstrap; import ulnclaw_yaml; import dotenv; import ulnclaw_cli.config'],
      {
        cwd: opts.cwd,
        env: { ...env, ...buildDesktopBackendEnv({ currentEnv: env }) },
        stdio: 'ignore',
        timeout: PROBE_TIMEOUT_MS,
        windowsHide: true
      }
    )

    return true
  } catch {
    return false
  }
}

/**
 * Return true iff `<ulnclawCommand> --version` exits 0.
 *
 * Used to gate the "existing `ulnclaw` on PATH" rung. Without this, a
 * stale ulnclaw.cmd shim left behind by an uninstalled pip install (or
 * a half-built venv whose `ulnclaw` entry-point points at a deleted
 * Python) survives findOnPath() and gets selected as the backend.
 *
 * We intentionally avoid invoking the command with the dashboard args
 * here -- `--version` is the cheapest "is this binary alive" smoke
 * test that every ulnclaw_cli entry-point has supported since 0.1.
 *
 * @param {string} ulnclawCommand - Resolved absolute path to a ulnclaw
 *   executable (or an interpreter+script wrapper).
 * @param {boolean} [opts.shell] - Whether to run through a shell. For
 *   .cmd/.bat shims on Windows spawn needs shell:true to find
 *   the cmd interpreter; mirrors the same flag isCommandScript() drives
 *   in resolveUlnclawBackend.
 * @returns {boolean}
 */
/**
 * An explicit desktop backend command is a deployment contract, not a PATH
 * discovery candidate. In particular, the Nix desktop wrapper points this at
 * its immutable, matching ulnclaw package; it must never fall through to the
 * mutable install-script bootstrap path if a best-effort probe is slow.
 */
function shouldTrustUlnclawOverride(ulnclawOverride?: string) {
  return typeof ulnclawOverride === 'string' && ulnclawOverride.trim().length > 0
}

async function verifyUlnclawCli(ulnclawCommand: string | null | undefined, opts?: { shell?: boolean }) {
  if (!ulnclawCommand) {
    return false
  }

  try {
    await execProbe(windowsShellCommand(ulnclawCommand, Boolean(opts?.shell)), ['--version'], {
      stdio: 'ignore',
      timeout: PROBE_TIMEOUT_MS,
      shell: Boolean(opts?.shell),
      windowsHide: true
    })

    return true
  } catch {
    return false
  }
}

export {
  canImportUlnclawCli,
  DEFAULT_PROBE_TIMEOUT_MS,
  execProbe,
  isTimeoutError,
  PROBE_TIMEOUT_MS,
  resolveProbeTimeoutMs,
  shouldTrustUlnclawOverride,
  verifyUlnclawCli
}
