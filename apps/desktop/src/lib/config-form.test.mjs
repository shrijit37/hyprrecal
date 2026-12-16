import { describe, expect, test } from 'bun:test'

import {
  buildConfig,
  jsonOr,
  lineList,
  num,
  strList,
  validate,
} from './config-form.ts'

const base = {
  capture: {
    capture_focused_window: true,
    idle_debounce_secs: 1,
    interval_secs: 1,
    screenshot_command: 'base.capture.screenshot_command',
    timeout_ms: 1,
  },
  chat: {
    max_context_chars: 1,
    top_k: 1,
  },
  daemon: {
    instance: 'base.daemon.instance',
    log_level: 'base.daemon.log_level',
    shutdown_timeout_ms: 1,
  },
  database: {
    connect_timeout_ms: 1,
    pool_size: 1,
    schema: 'base.database.schema',
    uri: 'base.database.uri',
    uri_env: 'base.database.uri_env',
  },
  diff: {
    algorithm: 'base.diff.algorithm',
    idle_changed_ratio: 1,
    min_component_pixels: 1,
    pixel_threshold: 1,
    region_padding: 1,
  },
  embeddings: {
    api_key_env: 'base.embeddings.api_key_env',
    dimensions: 'base.embeddings.dimensions',
    endpoint: 'base.embeddings.endpoint',
    max_retries: 1,
    model: 'base.embeddings.model',
    timeout_ms: 1,
  },
  gui_settings: {
    accent: 'base.gui_settings.accent',
    dashboard_refresh_secs: 1,
    default_workspace_filter: 'base.gui_settings.default_workspace_filter',
    language: 'base.gui_settings.language',
    notifications: true,
    theme: 'base.gui_settings.theme',
    timeline_days: 1,
  },
  llm: {
    api_key_env: 'base.llm.api_key_env',
    endpoint: 'base.llm.endpoint',
    max_retries: 1,
    max_tokens: 1,
    model: 'base.llm.model',
    temperature: 1,
    timeout_ms: 1,
  },
  mcp: {
    servers: [],
    timeout_ms: 1,
  },
  ocr: {
    api_key_env: 'base.ocr.api_key_env',
    endpoint: 'base.ocr.endpoint',
    language: 'base.ocr.language',
    enabled: true,
    max_retries: 1,
    model: 'base.ocr.model',
    timeout_ms: 1,
  },
  privacy: {
    allow_rules: [],
    extra_skip_rules: [],
    max_cropped_bytes: 1,
    max_cropped_regions: 1,
    retention_days: 1,
    retention_mode: 'base.privacy.retention_mode',
    require_focus: true,
  },
  project_tracking: {
    inference_interval_secs: 1,
    predefined_rules: [],
    threshold: 0.5,
  },
  summaries: {
    daily_cron: 'base.summaries.daily_cron',
    hourly_cron: 'base.summaries.hourly_cron',
    timezone_offset_minutes: 330,
  },
  vector_store: {
    adapter: 'base.vector_store.adapter',
    api_key_env: 'base.vector_store.api_key_env',
    collection: 'base.vector_store.collection',
    endpoint: 'base.vector_store.endpoint',
    max_retries: 1,
    timeout_ms: 1,
  },
}


describe('coercion helpers', () => {
  test('num keeps the fallback for absent, null and empty values', () => {
    expect(num(undefined, 42)).toBe(42)
    expect(num(null, 42)).toBe(42)
    expect(num('', 42)).toBe(42)
    expect(num('   ', 42)).toBe(42)
  })

  test('num converts real numbers and falls back on junk', () => {
    expect(num('0', 42)).toBe(0)
    expect(num(7, 42)).toBe(7)
    expect(num('nope', 42)).toBe(42)
    expect(num(NaN, 42)).toBe(42)
  })

  test('regex skip patterns survive commas; comma lists still split', () => {
    const patterns = 'a{1,3}\n(foo,bar)\n  title, with comma  '
    expect(lineList(patterns)).toEqual(['a{1,3}', '(foo,bar)', 'title, with comma'])
    expect(strList('one,two\nthree')).toEqual(['one', 'two', 'three'])
  })

  test('jsonOr falls back on blank or invalid JSON', () => {
    expect(jsonOr('', [1])).toEqual([1])
    expect(jsonOr('{bad', [1])).toEqual([1])
    expect(jsonOr('[2]', [1])).toEqual([2])
  })
})

describe('buildConfig', () => {
  test('blank and absent values keep the loaded config', () => {
    const next = buildConfig(base, {})
    expect(next.daemon.instance).toBe(base.daemon.instance)
    expect(next.summaries.timezone_offset_minutes).toBe(330)
    expect(next.llm.temperature).toBe(1)
    expect(next.project_tracking.threshold).toBe(0.5)
  })

  test('unchecked switches are omitted from FormData and persist false', () => {
    const next = buildConfig(base, {})
    expect(next.capture.capture_focused_window).toBe(false)
    expect(next.privacy.require_focus).toBe(false)
    expect(next.ocr.enabled).toBe(false)
    expect(next.gui_settings.notifications).toBe(false)
  })

  test('clamps numeric fields and reads checkbox values', () => {
    const next = buildConfig(base, {
      'capture.interval_secs': '0',
      'diff.pixel_threshold': '999',
      'project_tracking.threshold': '2',
      'ocr.enabled': 'on',
      'privacy.require_focus': 'true',
      'chat.enabled': false,
    })
    expect(next.capture.interval_secs).toBe(1)
    expect(next.diff.pixel_threshold).toBe(255)
    expect(next.project_tracking.threshold).toBe(1)
    expect(next.ocr.enabled).toBe(true)
    expect(next.privacy.require_focus).toBe(true)
    expect(next.chat.enabled).toBe(false)
  })

  test('keeps commas inside privacy regex rules but splits tool lists', () => {
    const next = buildConfig(base, {
      'privacy.skip_title_patterns': 'secret{1,4}\n(vault,pass)',
      'privacy.skip_class_patterns': 'Bitwarden, KeePass',
      'chat.allowed_tools': 'query_note, read_note',
    })
    expect(next.privacy.skip_title_patterns).toEqual(['secret{1,4}', '(vault,pass)'])
    expect(next.privacy.skip_class_patterns).toEqual(['Bitwarden, KeePass'])
    expect(next.chat.allowed_tools).toEqual(['query_note', 'read_note'])
  })

  test('invalid JSON in a structured field falls back to the loaded value', () => {
    const next = buildConfig(base, { 'mcp.servers': '{not json' })
    expect(next.mcp.servers).toEqual(base.mcp.servers)
  })
})

describe('validate', () => {
  test('accepts a valid set of values', () => {
    expect(
      validate({
        'diff.idle_changed_ratio': '0.2',
        'project_tracking.threshold': '0.8',
        'mcp.servers': '[]',
      }),
    ).toBeUndefined()
  })

  test('reports invalid JSON and out-of-range numbers', () => {
    const errors = validate({
      'diff.idle_changed_ratio': '-1',
      'project_tracking.threshold': '1.5',
      'privacy.allow_rules': 'nope',
    })
    expect(errors?.['diff.idle_changed_ratio']).toMatch(/>= 0/)
    expect(errors?.['project_tracking.threshold']).toMatch(/between 0 and 1/)
    expect(errors?.['privacy.allow_rules']).toMatch(/valid JSON/)
  })
})
