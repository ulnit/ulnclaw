import { describe, expect, it } from 'vitest'

import { commandLineIsUlnclawRuntime } from './ulnclaw-process'

// HX003: process identity comes from a whole argv TOKEN, never an argv substring.
describe('commandLineIsUlnclawRuntime (HX003 token matching)', () => {
  it('matches a real ulnclaw gateway command line', () => {
    expect(commandLineIsUlnclawRuntime('ulnclaw\0gateway\0run')).toBe(true)
    expect(commandLineIsUlnclawRuntime('ulnclaw gateway run')).toBe(true)
    expect(commandLineIsUlnclawRuntime('ulnclaw --profile work gateway run')).toBe(true)
  })

  it('matches a ulnclaw launched by an interpreter (basename of a path token)', () => {
    expect(commandLineIsUlnclawRuntime('/venv/bin/python\0/venv/bin/ulnclaw\0gateway\0run')).toBe(true)
    expect(commandLineIsUlnclawRuntime('C:\\ulnclaw\\ulnclaw.exe gateway run')).toBe(true)
  })

  // The bug this replaces: a bare `.includes('ulnclaw')` matched any of these.
  it('does NOT match an unrelated process whose path merely contains "ulnclaw"', () => {
    expect(commandLineIsUlnclawRuntime('vim /home/user/ulnclaw-notes.txt')).toBe(false)
    expect(commandLineIsUlnclawRuntime('/opt/ulnclawbrew/bin/tool --run')).toBe(false)
    expect(commandLineIsUlnclawRuntime('node /srv/ulnclaw-dashboard/server.js')).toBe(false)
    expect(commandLineIsUlnclawRuntime('cat ~/.ulnclaw/config.yaml')).toBe(false)
  })

  // G2 (#150283): the real unmanaged-gateway launch is `python -m ulnclaw_cli.main … gateway
  // run`, which the executable-basename-only matcher REJECTED — so findRunningGatewayProfiles
  // missed a live gateway at first launch / profile repair. Mirror the canonical Python matcher
  // (gateway.status.looks_like_gateway_command_line): recognize the module entry point, by argv
  // TOKENS not a substring, carrying the gateway subcommand.
  it('matches a module-launched gateway (python -m ulnclaw_cli.main … gateway run)', () => {
    expect(commandLineIsUlnclawRuntime('python\0-m\0ulnclaw_cli.main\0-p\0x\0gateway\0run')).toBe(true)
    expect(commandLineIsUlnclawRuntime('python -m ulnclaw_cli.main -p x gateway run')).toBe(true)
    expect(commandLineIsUlnclawRuntime('/venv/bin/python /venv/lib/ulnclaw_cli/main.py gateway run')).toBe(true)
    expect(commandLineIsUlnclawRuntime('python -m ulnclaw_cli.main --profile work gateway run')).toBe(true)
  })

  it('does NOT match a module entry without the gateway subcommand, nor an unrelated ulnclaw-tool path', () => {
    // A ulnclaw_cli.main invocation that is not a gateway (e.g. `chat`) is not a running gateway.
    expect(commandLineIsUlnclawRuntime('python -m ulnclaw_cli.main chat')).toBe(false)
    // HX003: no substring; an unrelated tool whose path contains "ulnclaw" is never a runtime.
    expect(commandLineIsUlnclawRuntime('/opt/ulnclaw-tool/foo gateway run')).toBe(false)
    // `-p gateway` is a profile value, not a subcommand.
    expect(commandLineIsUlnclawRuntime('python -m ulnclaw_cli.main -p gateway chat')).toBe(false)
  })
})
