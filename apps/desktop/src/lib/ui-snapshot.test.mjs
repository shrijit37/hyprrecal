import { describe, expect, test } from 'bun:test'

import { asRawSnapshot } from './ui-snapshot.ts'

describe('asRawSnapshot', () => {
  test('maps all fields from UiSnapshot to RawSnapshot', () => {
    const input = {
      generatedAt: '2026-01-01T00:00:00Z',
      source: 'daemon-socket',
      pid: 1234,
      config: { capture: { interval_secs: 90 } },
      events: [{ event_type: 'capture', seq: 1 }],
      notice: null,
      dashboard: { generated_at: '2026-01-01T00:00:00Z', today: { date: '2026-01-01' } },
    }

    const output = asRawSnapshot(input)

    expect(output.generatedAt).toBe('2026-01-01T00:00:00Z')
    expect(output.source).toBe('daemon-socket')
    expect(output.pid).toBe(1234)
    expect(output.config).toEqual({ capture: { interval_secs: 90 } })
    expect(output.events).toEqual([{ event_type: 'capture', seq: 1 }])
    expect(output.notice).toBeNull()
  })

  test('handles null pid and notice', () => {
    const input = {
      generatedAt: '2026-01-01T00:00:00Z',
      source: 'log-file',
      pid: null,
      config: {},
      events: [],
      notice: 'No data',
      dashboard: { generated_at: '2026-01-01T00:00:00Z', today: { date: '2026-01-01' } },
    }

    const output = asRawSnapshot(input)

    expect(output.pid).toBeNull()
    expect(output.notice).toBe('No data')
    expect(output.events).toEqual([])
  })
})
