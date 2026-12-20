import { afterEach, describe, expect, it, vi } from 'vitest'

describe('repair entry lifecycle', () => {
  afterEach(() => vi.unstubAllGlobals())

  it('forgets the current bootstrap before another entry is opened in the same tab', async () => {
    const first = 'a'.repeat(64), second = 'b'.repeat(64), values = new Map<string, string>()
    const location = { hash: `#/repair/${first}`, pathname: '/fc/', search: '' }
    vi.stubGlobal('window', { location, history: { replaceState: vi.fn() } })
    vi.stubGlobal('sessionStorage', {
      getItem: (key: string) => values.get(key) ?? null,
      removeItem: (key: string) => { values.delete(key) },
    })
    const { forgetRepair, repairBootstrap } = await import('../src/api/repair-client')
    expect(repairBootstrap()).toEqual({ capability: first })
    location.hash = `#/repair/${second}`
    forgetRepair()
    expect(repairBootstrap()).toEqual({ capability: second })
  })
})
